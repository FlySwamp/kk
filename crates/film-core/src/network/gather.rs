//! Asking several addons without letting a slow one hold the others back.

use std::time::Duration;

use futures::future::BoxFuture;
use futures::stream::FuturesUnordered;
use futures::{FutureExt, StreamExt};
use tokio::time::{Instant, sleep_until, timeout_at};

use crate::error::{Code, Error, Result};

/// Asks one after the other, best first, and returns the first success. The next one is asked as
/// soon as the current one fails, or has kept us waiting for `patience`.
pub async fn first_good<T>(
    candidates: impl IntoIterator<Item = BoxFuture<'_, Result<T>>>,
    patience: Duration,
) -> Option<Result<T>> {
    let mut waiting = candidates.into_iter().peekable();
    let mut asked = FuturesUnordered::new();
    asked.push(waiting.next()?);
    let mut first_error = None;
    let mut next_at = Instant::now() + patience;
    loop {
        tokio::select! {
            answer = asked.next() => match answer {
                Some(Ok(value)) => return Some(Ok(value)),
                Some(Err(error)) => {
                    // The best placed one explains the failure best.
                    first_error.get_or_insert(error);
                    next_at = Instant::now();
                }
                None => return first_error.map(Err),
            },
            () = sleep_until(next_at), if waiting.peek().is_some() => {}
        }
        if Instant::now() >= next_at
            && let Some(next) = waiting.next()
        {
            asked.push(next);
            next_at = Instant::now() + patience;
        }
    }
}

/// Waits for all of them, but not longer than `max`, nor than `grace` after the first success.
/// Results keep the order of the requests; the late ones become timeouts.
pub async fn gather<T>(
    requests: Vec<BoxFuture<'_, Result<T>>>,
    grace: Duration,
    max: Duration,
) -> Vec<Result<T>> {
    let mut results: Vec<Option<Result<T>>> = requests.iter().map(|_| None).collect();
    let mut pending: FuturesUnordered<_> = requests
        .into_iter()
        .enumerate()
        .map(|(n, request)| request.map(move |result| (n, result)))
        .collect();
    let mut deadline = Instant::now() + max;
    while let Ok(Some((n, result))) = timeout_at(deadline, pending.next()).await {
        if result.is_ok() {
            deadline = deadline.min(Instant::now() + grace);
        }
        results[n] = Some(result);
    }
    let late = || Error::new(Code::UpstreamTimeout, "no answer in time");
    results
        .into_iter()
        .map(|result| result.unwrap_or_else(|| Err(late())))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn after<'a>(ms: u64, result: Result<u32>) -> BoxFuture<'a, Result<u32>> {
        async move {
            tokio::time::sleep(Duration::from_millis(ms)).await;
            result
        }
        .boxed()
    }

    fn failed(name: &str) -> Result<u32> {
        Err(Error::invalid(name))
    }

    const PATIENCE: Duration = Duration::from_millis(1000);

    #[tokio::test(start_paused = true)]
    async fn the_best_one_wins_when_it_is_quick_enough() {
        let start = Instant::now();
        let won = first_good([after(900, Ok(1)), after(0, Ok(2))], PATIENCE).await;
        assert_eq!(won, Some(Ok(1)));
        assert_eq!(start.elapsed().as_millis(), 900);
    }

    #[tokio::test(start_paused = true)]
    async fn the_next_one_is_asked_after_a_failure_or_a_long_wait() {
        let start = Instant::now();
        let won = first_good([after(10, failed("a")), after(20, Ok(2))], PATIENCE).await;
        assert_eq!((won, start.elapsed().as_millis()), (Some(Ok(2)), 30));

        let start = Instant::now();
        let never = futures::future::pending().boxed();
        let won = first_good([never, after(20, Ok(2))], PATIENCE).await;
        assert_eq!((won, start.elapsed().as_millis()), (Some(Ok(2)), 1020));

        // The slow one still wins when the others fail.
        let won = first_good([after(3000, Ok(1)), after(5, failed("b"))], PATIENCE).await;
        assert_eq!(won, Some(Ok(1)));
    }

    #[tokio::test(start_paused = true)]
    async fn all_failures_give_the_first_error_and_nobody_gives_nothing() {
        let all = first_good([after(5, failed("a")), after(1, failed("b"))], PATIENCE).await;
        assert_eq!(all, Some(failed("a")));
        assert_eq!(first_good::<u32>([], PATIENCE).await, None);
    }

    #[tokio::test(start_paused = true)]
    async fn gathering_does_not_wait_for_the_late_ones() {
        let start = Instant::now();
        let requests = vec![
            futures::future::pending().boxed(),
            after(100, Ok(2)),
            after(300, failed("c")),
            after(900, Ok(4)),
        ];
        let results = gather(requests, Duration::from_millis(500), PATIENCE * 10).await;
        assert_eq!(start.elapsed().as_millis(), 600);
        let codes: Vec<_> = results
            .iter()
            .map(|r| r.as_ref().map_err(|e| e.code))
            .collect();
        assert_eq!(
            codes,
            [
                Err(Code::UpstreamTimeout),
                Ok(&2),
                Err(Code::InvalidRequest),
                Err(Code::UpstreamTimeout)
            ]
        );
        let silent = gather(
            vec![futures::future::pending::<Result<u32>>().boxed()],
            PATIENCE,
            PATIENCE,
        );
        assert_eq!(silent.await.len(), 1);
    }
}
