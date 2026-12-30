//! What addons and services answered. An old answer is given at once while a new one is fetched.

use std::panic::AssertUnwindSafe;
use std::sync::Arc;
use std::time::Duration;

use futures::FutureExt;
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::error::{Error, Result};
use crate::events::Event;
use crate::{Core, lock, now_ms};

/// Change it when a cached type changes shape: older entries are then ignored.
const FORMAT: &str = "3";
const MAX_ENTRIES: i64 = 50_000;
const MAX_BYTES: i64 = 300_000_000;
const WRITE_WAIT: Duration = Duration::from_millis(50);

pub const HOUR: i64 = 60 * 60 * 1000;
pub const DAY: i64 = 24 * HOUR;

#[derive(Debug, Clone, Copy)]
pub struct Keep {
    /// Given without asking again.
    pub fresh: i64,
    /// Given while asking again, and when the service does not answer.
    pub stale: i64,
}

impl Core {
    /// `path` is the route whose content changes when a newer answer arrives. Empty when nothing on
    /// screen depends on it.
    pub async fn cached<T, F>(
        &self,
        key: &str,
        keep: Keep,
        path: &str,
        fetch: impl FnOnce(Core) -> F,
    ) -> Result<Arc<T>>
    where
        T: Serialize + DeserializeOwned + Send + Sync + 'static,
        F: Future<Output = Result<T>> + Send + 'static,
    {
        self.cached_by(key, move |_| keep, path, fetch).await
    }

    /// As [`Core::cached`], when what the answer says decides how long it stays fresh.
    pub async fn cached_by<T, F>(
        &self,
        key: &str,
        keep: impl Fn(&T) -> Keep + Send + 'static,
        path: &str,
        fetch: impl FnOnce(Core) -> F,
    ) -> Result<Arc<T>>
    where
        T: Serialize + DeserializeOwned + Send + Sync + 'static,
        F: Future<Output = Result<T>> + Send + 'static,
    {
        let key = cache_key(key);
        let Some((old, fresh_until)) = self.kept::<T>(&key).await else {
            let new = Arc::new(fetch(self.clone()).await?);
            self.keep(&key, keep(&new), &new).await;
            return Ok(new);
        };
        if fresh_until > now_ms() || !lock(&self.refreshing).insert(key.clone()) {
            return Ok(old);
        }
        let (core, refresh, path) = (self.clone(), fetch(self.clone()), path.to_owned());
        let before = old.clone();
        tokio::spawn(async move {
            // On failure the old answer stays: the reason is already noted on the addon.
            if let Ok(Ok(new)) = AssertUnwindSafe(refresh).catch_unwind().await {
                let new = Arc::new(new);
                core.keep(&key, keep(&new), &new).await;
                if !path.is_empty() && different(&new, &before) {
                    core.events.send(Event::ContentUpdated { path });
                }
            }
            lock(&core.refreshing).remove(&key);
        });
        Ok(old)
    }

    /// A cache that cannot be read is an empty cache.
    pub(crate) async fn kept<T>(&self, key: &str) -> Option<(Arc<T>, i64)>
    where
        T: DeserializeOwned + Send + Sync + 'static,
    {
        let now = now_ms();
        if let Some((value, fresh_until)) = lock(&self.memory.pages).get::<T>(key, now) {
            return Some((value, fresh_until));
        }
        let (sealed, fresh_until, keep_until): (Vec<u8>, i64, i64) = sqlx::query_as(
            "SELECT body_sealed, fresh_until, keep_until FROM cache
             WHERE key = ? AND keep_until > ?",
        )
        .bind(key)
        .bind(now)
        .fetch_optional(self.db.cache())
        .await
        .ok()??;
        let value: Arc<T> = Arc::new(self.vault.unseal_json(&context(key), &sealed).ok()?);
        let until = (fresh_until, keep_until);
        lock(&self.memory.pages).put(key.to_owned(), value.clone(), sealed.len(), until);
        Some((value, fresh_until))
    }

    /// Not being able to write the cache does not spoil the answer, and a busy disk does not hold it
    /// back: past `WRITE_WAIT`, the writing goes on behind.
    pub(crate) async fn keep<T>(&self, key: &str, keep: Keep, value: &Arc<T>)
    where
        T: Serialize + Send + Sync + 'static,
    {
        let now = now_ms();
        let (fresh_until, keep_until) = (now + keep.fresh, now + keep.fresh + keep.stale);
        let sealed = self.vault.seal_json(&context(key), value.as_ref());
        let size = sealed.as_ref().map_or(0, Vec::len);
        let copy = value.clone();
        lock(&self.memory.pages).put(key.to_owned(), copy, size, (fresh_until, keep_until));
        let (core, key) = (self.clone(), key.to_owned());
        let writing = tokio::spawn(async move {
            let write = async {
                sqlx::query("INSERT OR REPLACE INTO cache VALUES (?, ?, ?, ?, ?)")
                    .bind(key)
                    .bind(sealed?)
                    .bind(now)
                    .bind(fresh_until)
                    .bind(keep_until)
                    .execute(core.db.cache())
                    .await?;
                Ok::<_, Error>(())
            };
            if let Err(error) = write.await {
                tracing::warn!(%error, "answer not cached");
            }
        });
        let _ = tokio::time::timeout(WRITE_WAIT, writing).await;
    }

    /// Forgets what an addon answered. Keys are `<format>|<what>|<addon id>|...`.
    pub(crate) async fn forget_addon(&self, id: &str) {
        lock(&self.memory.pages).forget(&format!("|{id}|"));
        let forget = sqlx::query("DELETE FROM cache WHERE instr(key, ?) > 0")
            .bind(format!("|{id}|"))
            .execute(self.db.cache());
        if let Err(error) = forget.await {
            tracing::warn!(%error, "old answers not forgotten");
        }
    }

    /// The next reads come from the disk.
    pub fn clear_memory(&self) {
        lock(&self.memory.pages).forget("");
        self.events.settings.add();
        self.events.resyncs.add();
        self.events.doings.add();
        self.events.all.add();
    }

    /// Everything will be asked again.
    pub async fn clear_cache(&self) -> Result<()> {
        lock(&self.memory.pages).forget("");
        self.events.all.add();
        sqlx::query("DELETE FROM cache")
            .execute(self.db.cache())
            .await?;
        Ok(())
    }

    pub async fn clean_cache(&self) -> Result<()> {
        sqlx::query(
            "DELETE FROM cache WHERE keep_until < ? OR key IN
             (SELECT key FROM cache ORDER BY fetched_at DESC LIMIT -1 OFFSET ?)",
        )
        .bind(now_ms())
        .bind(MAX_ENTRIES)
        .execute(self.db.cache())
        .await?;
        sqlx::query(
            "DELETE FROM cache WHERE key IN (SELECT key FROM (
                SELECT key, sum(length(body_sealed)) OVER (ORDER BY fetched_at DESC, key) AS total
                FROM cache) WHERE total > ?)",
        )
        .bind(MAX_BYTES)
        .execute(self.db.cache())
        .await?;
        // Gives the place back to the disk.
        sqlx::query("PRAGMA incremental_vacuum")
            .execute(self.db.cache())
            .await?;
        Ok(())
    }
}

pub(crate) fn cache_key(key: &str) -> String {
    format!("{FORMAT}|{key}")
}

fn context(key: &str) -> String {
    format!("cache:{key}")
}

/// Only worked out when a newer answer arrived.
fn different<T: Serialize>(new: &T, old: &T) -> bool {
    let json = |value: &T| serde_json::to_vec(value).ok();
    json(new) != json(old)
}
