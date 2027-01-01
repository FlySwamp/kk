//! "Remind me": KK says when a match begins, while it is open.

use std::time::Duration;

use film_core::Core;
use film_core::sport::SportEvent;
use gpui_kit::*;
use serde::{Deserialize, Serialize};

use crate::engine::{engine, tell};
use crate::shell;

const CLIENT: &str = "kk";
const KEY: &str = "reminders";
/// How often the clock is looked at.
const EVERY: Duration = Duration::from_secs(20);
/// The window is there after this.
const SOON: Duration = Duration::from_secs(2);
/// Older than this when KK opens: too late to say it.
const LATE: i64 = 10 * 60 * 1000;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Reminder {
    pub id: String,
    pub name: String,
    pub starts_at: i64,
}

#[derive(Default)]
struct Reminders(Vec<Reminder>);
impl Global for Reminders {}

pub fn init(cx: &mut App) {
    let engine = engine(cx);
    let core = engine.core.clone();
    put(engine.wait(async move { kept(&core).await }), cx);
    cx.spawn(async move |cx| {
        cx.background_executor().timer(SOON).await;
        loop {
            cx.update(look);
            cx.background_executor().timer(EVERY).await;
        }
    })
    .detach();
}

/// What cannot be read is only a lost reminder.
pub async fn kept(core: &Core) -> Vec<Reminder> {
    let kept = core.client_state(CLIENT, KEY).await.ok();
    kept.and_then(|value| serde_json::from_value(value).ok())
        .unwrap_or_default()
}

/// Those of a backup take the place of the others.
pub fn put(all: Vec<Reminder>, cx: &mut App) {
    cx.set_global(Reminders(all));
}

/// Which ones to say now, and which ones stay.
fn due(all: &[Reminder], now: i64) -> (Vec<&Reminder>, Vec<Reminder>) {
    let (past, coming): (Vec<_>, Vec<_>) = all.iter().partition(|r| r.starts_at <= now);
    let said = past.into_iter().filter(|r| now - r.starts_at < LATE);
    (said.collect(), coming.into_iter().cloned().collect())
}

fn look(cx: &mut App) {
    let now = chrono::Utc::now().timestamp_millis();
    let all = &cx.global::<Reminders>().0;
    if all.iter().all(|r| r.starts_at > now) || !shell::is_open(cx) {
        return;
    }
    let (said, kept) = due(all, now);
    let said: Vec<String> = said
        .iter()
        .map(|r| format!("{} starts now", r.name))
        .collect();
    keep(kept, cx);
    for text in said {
        shell::say(cx, text);
    }
}

fn keep(all: Vec<Reminder>, cx: &mut App) {
    let value = serde_json::to_value(&all).unwrap_or_default();
    cx.set_global(Reminders(all));
    cx.refresh_windows();
    tell(cx, move |core| async move {
        core.set_client_state(CLIENT, KEY, &value).await
    });
}

pub fn is_set(id: &str, cx: &App) -> bool {
    cx.global::<Reminders>().0.iter().any(|r| r.id == id)
}

/// Sets it, or takes it back.
pub fn toggle(event: &SportEvent, name: String, cx: &mut App) {
    let Some(starts_at) = event.starts_at else {
        return;
    };
    let mut all = cx.global::<Reminders>().0.clone();
    let before = all.len();
    all.retain(|r| r.id != event.id);
    if all.len() == before {
        all.push(Reminder {
            id: event.id.clone(),
            name,
            starts_at,
        });
    }
    keep(all, cx);
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    #[test]
    fn a_reminder_is_said_once_and_an_old_one_never() {
        let at = |id: &str, starts_at| Reminder {
            id: id.into(),
            name: id.into(),
            starts_at,
        };
        let all = [at("old", 0), at("now", LATE * 3), at("later", LATE * 4)];
        let (said, kept) = due(&all, LATE * 3 + 5);
        assert_eq!(said, [&all[1]]);
        assert_eq!(kept, [all[2].clone()]);
    }
}
