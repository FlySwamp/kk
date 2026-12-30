//! What was read last, kept open and ready: reading it again costs a copy instead of the disk, the
//! decryption and the JSON. The disk stays the truth, and losing all of this changes nothing.

use std::any::Any;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::time::Instant;

use crate::catalog::addons::Installed;
use crate::catalog::home::HomePage;
use crate::catalog::suggest::Favourite;
use crate::lock;
use crate::services::accounts::Provider;
use crate::sport::SportDay;
use crate::storage::secret::Secret;
use crate::user::settings::Settings;

/// Of JSON. Open, the same content takes about twice as much.
const MAX_BYTES: usize = 24 * 1024 * 1024;

/// Counts the changes of something: what was made from it before is out of date.
#[derive(Debug, Clone, Default)]
pub struct Changes(Arc<AtomicU64>);

impl Changes {
    pub fn now(&self) -> u64 {
        self.0.load(Ordering::SeqCst)
    }

    pub fn add(&self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

/// Everything kept in memory only to be quick.
#[derive(Debug, Default)]
pub(crate) struct Memory {
    pub pages: Mutex<Pages>,
    pub settings: Memo<Settings>,
    pub addons: Memo<Vec<Installed>>,
    pub keys: Memo<HashMap<Provider, Secret>>,
    pub favourites: Memo<Vec<Favourite>>,
    pub home: Memo<HomePage>,
    /// The day of sport built last, and when: for the calls that waited for it.
    pub sport: Mutex<Option<(Instant, Arc<SportDay>)>>,
}

/// What does not get old by itself.
pub(crate) const FOR_EVER: Duration = Duration::from_secs(365 * 24 * 60 * 60);

/// One value, made again only when what it depends on has changed. Read the version first, then
/// the data: a change in between makes the value already old, never wrongly fresh.
#[derive(Debug)]
pub struct Memo<T>(Mutex<Option<Made<T>>>);

#[derive(Debug)]
struct Made<T> {
    version: (u64, u64),
    until: Instant,
    value: Arc<T>,
}

impl<T> Default for Memo<T> {
    fn default() -> Self {
        Self(Mutex::new(None))
    }
}

impl<T> Memo<T> {
    pub fn get(&self, version: (u64, u64)) -> Option<Arc<T>> {
        let slot = lock(&self.0);
        let made = slot.as_ref()?;
        (made.version == version && made.until > Instant::now()).then(|| made.value.clone())
    }

    pub fn keep(&self, version: (u64, u64), age: Duration, value: T) -> Arc<T> {
        let value = Arc::new(value);
        *lock(&self.0) = Some(Made {
            version,
            until: Instant::now() + age,
            value: value.clone(),
        });
        value
    }
}

/// The answers of addons and services read last, already open.
#[derive(Debug, Default)]
pub struct Pages {
    entries: HashMap<String, Page>,
    bytes: usize,
    clock: u64,
}

#[derive(Debug)]
struct Page {
    value: Arc<dyn Any + Send + Sync>,
    bytes: usize,
    fresh_until: i64,
    keep_until: i64,
    used: u64,
}

impl Pages {
    pub fn get<T: Any + Send + Sync>(&mut self, key: &str, now: i64) -> Option<(Arc<T>, i64)> {
        self.clock += 1;
        let page = self.entries.get_mut(key)?;
        if page.keep_until <= now {
            return None;
        }
        page.used = self.clock;
        let value = page.value.clone().downcast().ok()?;
        Some((value, page.fresh_until))
    }

    pub fn put(
        &mut self,
        key: String,
        value: Arc<dyn Any + Send + Sync>,
        bytes: usize,
        (fresh_until, keep_until): (i64, i64),
    ) {
        self.clock += 1;
        let page = Page {
            value,
            bytes,
            fresh_until,
            keep_until,
            used: self.clock,
        };
        self.bytes += bytes;
        if let Some(old) = self.entries.insert(key, page) {
            self.bytes -= old.bytes;
        }
        if self.bytes > MAX_BYTES {
            self.make_room();
        }
    }

    /// Down to three quarters, so that it does not happen at each new page.
    fn make_room(&mut self) {
        let mut ages: Vec<_> = self
            .entries
            .iter()
            .map(|(k, p)| (p.used, k.clone()))
            .collect();
        ages.sort_unstable();
        for (_, key) in ages {
            if self.bytes <= MAX_BYTES / 4 * 3 {
                break;
            }
            if let Some(old) = self.entries.remove(&key) {
                self.bytes -= old.bytes;
            }
        }
    }

    pub fn forget(&mut self, part_of_key: &str) {
        self.entries.retain(|key, _| !key.contains(part_of_key));
        self.bytes = self.entries.values().map(|page| page.bytes).sum();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_value_is_made_again_after_a_change_or_some_time() {
        let memo = Memo::default();
        let hour = Duration::from_secs(3600);
        assert!(memo.get((1, 0)).is_none());
        memo.keep((1, 0), hour, "a");
        assert_eq!(memo.get((1, 0)).as_deref(), Some(&"a"));
        assert!(memo.get((2, 0)).is_none() && memo.get((1, 1)).is_none());
        memo.keep((1, 0), Duration::ZERO, "a");
        assert!(memo.get((1, 0)).is_none());
    }

    #[test]
    fn the_pages_read_last_stay_and_the_memory_is_bounded() {
        let mut pages = Pages::default();
        let size = MAX_BYTES / 10;
        for n in 0..30 {
            pages.put(format!("page|{n}|"), Arc::new(n), size, (50, 100));
            assert!(
                pages.get::<i32>("page|0|", 0).is_some(),
                "used all the time"
            );
            assert!(pages.bytes <= MAX_BYTES);
        }
        assert!(pages.get::<i32>("page|1|", 0).is_none());
        assert_eq!(pages.get::<i32>("page|29|", 0), Some((Arc::new(29), 50)));
        assert!(pages.get::<i32>("page|29|", 100).is_none(), "too old");
        assert!(pages.get::<String>("page|29|", 0).is_none(), "another type");
        pages.put("page|29|".to_owned(), Arc::new(7), size, (50, 100));
        let total: usize = pages.entries.values().map(|page| page.bytes).sum();
        assert_eq!(pages.bytes, total);
        pages.forget("|29|");
        assert!(pages.get::<i32>("page|29|", 0).is_none());
    }
}
