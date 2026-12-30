//! SQLite: one writer, parallel readers, daily backups, recovery of a damaged file.

use std::path::{Path, PathBuf};
use std::time::Duration;

use sqlx::migrate::Migrator;
use sqlx::sqlite::{
    SqliteAutoVacuum, SqliteConnectOptions, SqliteJournalMode, SqlitePool, SqlitePoolOptions,
    SqliteSynchronous,
};
use sqlx::{AssertSqlSafe, ConnectOptions, Connection};

use crate::error::{Code, Error, Result};

const FILE_NAME: &str = "film.db";
const CACHE_NAME: &str = "cache.db";
const CACHE_SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS cache (
    key TEXT PRIMARY KEY,
    body_sealed BLOB NOT NULL,
    fetched_at INTEGER NOT NULL,
    fresh_until INTEGER NOT NULL,
    keep_until INTEGER NOT NULL
) STRICT";
const BACKUP_DIR: &str = "backups";
const BACKUPS_KEPT: usize = 7;
const BEFORE: &str = "before-";
const COPIES_KEPT: usize = 3;
const DAY_MS: i64 = 24 * 60 * 60 * 1000;

#[derive(Debug, Clone)]
pub struct Db {
    writer: SqlitePool,
    reader: SqlitePool,
    cache: SqlitePool,
    dir: PathBuf,
}

impl Db {
    /// Opens the database of a data folder, creating it when missing.
    /// A damaged file is left untouched: see [`recover`].
    pub async fn open(dir: &Path) -> Result<Self> {
        std::fs::create_dir_all(dir.join(BACKUP_DIR)).map_err(|e| io_error(dir, &e))?;
        let path = dir.join(FILE_NAME);
        if !is_usable(dir).await? {
            let advice = match healthy_backups(dir, crate::now_ms()).await.first() {
                Some(backup) => format!(
                    "the last good backup is {}. Run `film-server recover` to use it, the damaged file will be kept",
                    backup.display()
                ),
                None => "there is no usable backup".to_owned(),
            };
            return Err(Error::new(
                Code::StorageCorrupt,
                format!(
                    "the database {} is damaged or missing; {advice}",
                    path.display()
                ),
            ));
        }

        let options = SqliteConnectOptions::new()
            .filename(&path)
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .synchronous(SqliteSynchronous::Full)
            .foreign_keys(true)
            .busy_timeout(Duration::from_secs(5))
            .disable_statement_logging();
        let writer = SqlitePoolOptions::new()
            .max_connections(1)
            .idle_timeout(None)
            .max_lifetime(None)
            .connect_with(options.clone())
            .await?;
        let reader = SqlitePoolOptions::new()
            .max_connections(8)
            .connect_with(options.read_only(true).create_if_missing(false))
            .await?;
        let db = Self {
            writer,
            reader,
            cache: open_cache(&dir.join(CACHE_NAME)).await?,
            dir: dir.to_owned(),
        };
        db.upgrade(sqlx::migrate!()).await?;
        Ok(db)
    }

    /// A new version may change the shape of the database: it is copied first.
    async fn upgrade(&self, migrations: Migrator) -> Result<()> {
        // No such table in a new database.
        let done: i64 = sqlx::query_scalar("SELECT count(*) FROM _sqlx_migrations")
            .fetch_one(&self.writer)
            .await
            .unwrap_or(0);
        if (1..migrations.iter().count() as i64).contains(&done) {
            self.backup_now(crate::now_ms()).await?;
        }
        migrations
            .run(&self.writer)
            .await
            .map_err(|e| Error::new(Code::StorageError, format!("database upgrade: {e}")))
    }

    /// The only connection that writes. A committed transaction survives a power cut.
    pub fn writer(&self) -> &SqlitePool {
        &self.writer
    }

    /// The data folder.
    pub(crate) fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn reader(&self) -> &SqlitePool {
        &self.reader
    }

    /// Answers of addons and services. Apart, because it can be lost without harm: it needs no
    /// backup, and never makes a write that matters wait.
    pub fn cache(&self) -> &SqlitePool {
        &self.cache
    }

    pub async fn close(&self) {
        self.cache.close().await;
        self.reader.close().await;
        self.writer.close().await;
    }

    /// Makes today's backup unless there is one from the last 24 hours. Keeps the last 7.
    pub async fn backup_if_due(&self, now_ms: i64) -> Result<Option<PathBuf>> {
        let last = backups(&self.dir, now_ms)
            .first()
            .and_then(|p| backup_time(p));
        if last.is_some_and(|t| (0..DAY_MS).contains(&(now_ms - t))) {
            return Ok(None);
        }
        let done = self.dir.join(BACKUP_DIR).join(format!("film-{now_ms}.db"));
        let done = self.copy_to(done).await?;
        for old in backups(&self.dir, now_ms).into_iter().skip(BACKUPS_KEPT) {
            let _ = std::fs::remove_file(old);
        }
        Ok(Some(done))
    }

    /// Makes a copy before something that replaces a lot. Keeps the last 3, apart from the daily ones.
    pub async fn backup_now(&self, now_ms: i64) -> Result<PathBuf> {
        let dir = self.dir.join(BACKUP_DIR);
        let done = self
            .copy_to(dir.join(format!("{BEFORE}{now_ms}.db")))
            .await?;
        let mut copies: Vec<PathBuf> = std::fs::read_dir(&dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| {
                let name = path.file_name().and_then(|name| name.to_str());
                name.is_some_and(|name| name.starts_with(BEFORE))
            })
            .collect();
        copies.sort_unstable();
        for old in copies.iter().rev().skip(COPIES_KEPT) {
            let _ = std::fs::remove_file(old);
        }
        Ok(done)
    }

    async fn copy_to(&self, done: PathBuf) -> Result<PathBuf> {
        // Held to the end: two backups at once would share the partial file.
        let mut writer = self.writer.acquire().await?;
        let dir = self.dir.join(BACKUP_DIR);
        let partial = dir.join("partial.tmp");
        let _ = std::fs::remove_file(&partial);
        let target = partial.to_string_lossy().replace('\'', "''");
        sqlx::query(AssertSqlSafe(format!("VACUUM INTO '{target}'")))
            .execute(&mut *writer)
            .await?;
        std::fs::File::options()
            .write(true)
            .open(&partial)
            .and_then(|file| file.sync_all())
            .and_then(|()| std::fs::rename(&partial, &done))
            .map_err(|e| io_error(&partial, &e))?;
        Ok(done)
    }
}

/// Replaces a damaged database with the last good backup. The damaged file is kept aside.
/// Returns the backup used and the new name of the damaged file.
pub async fn recover(dir: &Path, now_ms: i64) -> Result<(PathBuf, PathBuf)> {
    let path = dir.join(FILE_NAME);
    if is_usable(dir).await? {
        return Err(Error::invalid("the database is not damaged"));
    }
    let backup = healthy_backups(dir, now_ms)
        .await
        .into_iter()
        .next()
        .ok_or_else(|| Error::not_found("a usable backup"))?;
    // The copy is complete and on the disk before anything moves. If the power goes in between, the
    // database is missing, which the next start notices, and this can be done again.
    let restored = dir.join("restoring.tmp");
    std::fs::copy(&backup, &restored)
        .and_then(|_| {
            std::fs::File::options()
                .write(true)
                .open(&restored)?
                .sync_all()
        })
        .map_err(|e| io_error(&restored, &e))?;
    let aside = dir.join(format!("film.damaged-{now_ms}.db"));
    for suffix in ["", "-wal", "-shm"] {
        let from = with_suffix(&path, suffix);
        if from.exists() {
            std::fs::rename(&from, with_suffix(&aside, suffix)).map_err(|e| io_error(&from, &e))?;
        }
    }
    std::fs::rename(&restored, &path).map_err(|e| io_error(&path, &e))?;
    Ok((backup, aside))
}

/// Whether this data folder holds a database, even a damaged one.
pub(crate) fn exists(dir: &Path) -> bool {
    dir.join(FILE_NAME).exists() || !backups(dir, i64::MAX).is_empty()
}

/// A new folder is usable. One that has backups but no database lost it.
async fn is_usable(dir: &Path) -> Result<bool> {
    let path = dir.join(FILE_NAME);
    let empty = std::fs::metadata(&path).map_or(true, |file| file.len() == 0);
    if empty {
        return Ok(backups(dir, i64::MAX).is_empty());
    }
    is_healthy(&path).await
}

async fn open_cache(path: &Path) -> Result<SqlitePool> {
    if path.exists() && !is_healthy(path).await? {
        tracing::warn!("the cache is damaged, starting a new one");
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(with_suffix(path, suffix));
        }
    }
    let options = SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(true)
        .journal_mode(SqliteJournalMode::Wal)
        .synchronous(SqliteSynchronous::Off)
        .auto_vacuum(SqliteAutoVacuum::Incremental)
        .busy_timeout(Duration::from_secs(5))
        .disable_statement_logging();
    let pool = SqlitePoolOptions::new()
        .max_connections(8)
        .connect_with(options)
        .await?;
    sqlx::query(CACHE_SCHEMA).execute(&pool).await?;
    Ok(pool)
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    name.into()
}

/// `false` only when the content is damaged. A file that cannot be read for another reason (disk
/// full, permissions, lock) is an error: replacing it by a backup would lose data for nothing.
async fn is_healthy(path: &Path) -> Result<bool> {
    let check = async {
        let mut db = SqliteConnectOptions::new()
            .filename(path)
            .disable_statement_logging()
            .connect()
            .await?;
        let verdict = sqlx::query_scalar::<_, String>("PRAGMA quick_check(1)")
            .fetch_one(&mut db)
            .await;
        // Closed even after a failure: Windows does not remove or rename a file still open.
        let closed = db.close().await;
        let verdict = verdict?;
        closed?;
        Ok::<_, sqlx::Error>(verdict)
    };
    match check.await.map_err(Error::from) {
        Ok(verdict) => Ok(verdict == "ok"),
        Err(error) if error.code == Code::StorageCorrupt => Ok(false),
        Err(error) => Err(error),
    }
}

/// Newest first. After the clock went back, backups dated in the future count as the oldest.
fn backups(dir: &Path, now_ms: i64) -> Vec<PathBuf> {
    let mut found: Vec<(i64, PathBuf)> = std::fs::read_dir(dir.join(BACKUP_DIR))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| Some((backup_time(&entry.path())?, entry.path())))
        .collect();
    found.sort_by_key(|(time, _)| (*time > now_ms, std::cmp::Reverse(*time)));
    found.into_iter().map(|(_, path)| path).collect()
}

async fn healthy_backups(dir: &Path, now_ms: i64) -> Vec<PathBuf> {
    let mut healthy = Vec::new();
    for path in backups(dir, now_ms) {
        if is_healthy(&path).await.unwrap_or(false) {
            healthy.push(path);
        }
    }
    healthy
}

fn backup_time(path: &Path) -> Option<i64> {
    path.file_name()?
        .to_str()?
        .strip_prefix("film-")?
        .strip_suffix(".db")?
        .parse()
        .ok()
}

fn io_error(path: &Path, error: &std::io::Error) -> Error {
    let code = match error.kind() {
        std::io::ErrorKind::StorageFull => Code::StorageFull,
        _ => Code::StorageError,
    };
    Error::new(code, format!("{}: {error}", path.display()))
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader, Write};
    use std::process::{Command, Stdio};

    use super::*;

    async fn put(db: &Db, key: &str, value: &str) -> Result<()> {
        sqlx::query(
            "INSERT INTO client_state (client, key, value, updated_at) VALUES ('t', ?, ?, 0)",
        )
        .bind(key)
        .bind(value)
        .execute(db.writer())
        .await?;
        Ok(())
    }

    async fn keys(db: &Db) -> Vec<String> {
        sqlx::query_scalar("SELECT key FROM client_state ORDER BY key")
            .fetch_all(db.reader())
            .await
            .unwrap()
    }

    const CRASH_DIR: &str = "FILM_TEST_CRASH_DIR";

    /// Not a test by itself: the process that `killing_the_process_loses_nothing` kills.
    #[tokio::test]
    #[ignore = "helper process"]
    async fn crash_child() {
        let Ok(dir) = std::env::var(CRASH_DIR) else {
            return;
        };
        let db = Db::open(Path::new(&dir)).await.unwrap();
        let padding = "x".repeat(2000);
        let mut n = 0;
        loop {
            n += 1;
            let key = format!("{}-{n}", std::process::id());
            put(&db, &key, &padding).await.unwrap();
            println!("\ncommitted {key}");
            std::io::stdout().flush().unwrap();
        }
    }

    #[tokio::test]
    async fn killing_the_process_loses_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let mut committed = Vec::new();
        for round in 0..50 {
            let mut child = Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "storage::db::tests::crash_child",
                    "--ignored",
                    "--nocapture",
                ])
                .env(CRASH_DIR, dir.path())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .unwrap();
            let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
            let mut confirmed =
                move || lines.find_map(|l| l.ok()?.strip_prefix("committed ").map(str::to_owned));
            // Kill while it writes: at least one commit is confirmed, the next one is under way.
            committed.extend(confirmed());
            std::thread::sleep(Duration::from_micros(rand::random_range(0..20_000)));
            child.kill().unwrap();
            child.wait().unwrap();
            committed.extend(std::iter::from_fn(confirmed));

            let db = Db::open(dir.path()).await.unwrap();
            let kept: std::collections::HashSet<_> = keys(&db).await.into_iter().collect();
            let lost: Vec<_> = committed.iter().filter(|k| !kept.contains(*k)).collect();
            assert!(lost.is_empty(), "round {round}: lost {lost:?}");
            db.close().await;
        }
        assert!(committed.len() >= 50, "only {} commits", committed.len());
    }

    #[tokio::test]
    async fn a_new_version_keeps_everything_and_copies_it_first() {
        let copies = |dir: &Path| {
            let files = std::fs::read_dir(dir.join(BACKUP_DIR)).unwrap();
            let names = files.map(|file| file.unwrap().file_name().into_string().unwrap());
            names.filter(|name| name.starts_with(BEFORE)).count()
        };
        // As the version before left it.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE_NAME);
        let options = SqliteConnectOptions::new().filename(&path);
        let mut old = options.create_if_missing(true).connect().await.unwrap();
        let mut migrations = sqlx::migrate!();
        migrations.migrations.to_mut().pop();
        migrations.run(&mut old).await.unwrap();
        sqlx::query("INSERT INTO app_state VALUES ('a', x'01')")
            .execute(&mut old)
            .await
            .unwrap();
        old.close().await.unwrap();

        for _ in 0..2 {
            let db = Db::open(dir.path()).await.unwrap();
            let kept: i64 = sqlx::query_scalar("SELECT count(*) FROM app_state WHERE key = 'a'")
                .fetch_one(db.reader())
                .await
                .unwrap();
            assert_eq!((kept, copies(dir.path())), (1, 1), "copied once");
            db.close().await;
        }
        let new = tempfile::tempdir().unwrap();
        Db::open(new.path()).await.unwrap().close().await;
        assert_eq!(copies(new.path()), 0, "nothing to copy");
    }

    #[tokio::test]
    async fn keeps_seven_daily_backups() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(dir.path()).await.unwrap();
        for day in 1..=10 {
            assert!(db.backup_if_due(day * DAY_MS).await.unwrap().is_some());
            assert!(db.backup_if_due(day * DAY_MS + 1).await.unwrap().is_none());
        }
        let days = |now| -> Vec<i64> {
            backups(dir.path(), now)
                .iter()
                .map(|p| backup_time(p).unwrap() / DAY_MS)
                .collect()
        };
        assert_eq!(days(10 * DAY_MS), [10, 9, 8, 7, 6, 5, 4]);
        // The clock went back: the new backup is kept, and the daily rhythm goes on.
        assert!(db.backup_if_due(2 * DAY_MS).await.unwrap().is_some());
        assert!(db.backup_if_due(2 * DAY_MS + 1).await.unwrap().is_none());
        assert_eq!(days(2 * DAY_MS), [2, 10, 9, 8, 7, 6, 5]);
    }

    #[tokio::test]
    async fn a_damaged_database_is_reported_then_recovered_and_kept() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE_NAME);
        let db = Db::open(dir.path()).await.unwrap();
        for n in 0..200 {
            put(&db, &format!("{n:03}"), &"y".repeat(500))
                .await
                .unwrap();
        }
        db.backup_if_due(DAY_MS).await.unwrap();
        db.close().await;
        assert!(recover(dir.path(), 5).await.is_err(), "healthy: refused");

        let mut bytes = std::fs::read(&path).unwrap();
        let len = bytes.len();
        bytes[len / 3..len / 2].fill(0xAA);
        std::fs::write(&path, &bytes).unwrap();

        let error = Db::open(dir.path()).await.unwrap_err();
        assert_eq!(error.code, Code::StorageCorrupt);
        assert!(error.message.contains(&format!("film-{DAY_MS}.db")));
        assert_eq!(std::fs::read(&path).unwrap(), bytes, "left untouched");

        let (_, aside) = recover(dir.path(), 5).await.unwrap();
        assert_eq!(std::fs::read(aside).unwrap(), bytes, "damaged file kept");
        let db = Db::open(dir.path()).await.unwrap();
        assert_eq!(keys(&db).await.len(), 200);
    }

    #[tokio::test]
    async fn a_database_that_vanished_is_not_replaced_by_an_empty_one() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE_NAME);
        let db = Db::open(dir.path()).await.unwrap();
        put(&db, "a", "1").await.unwrap();
        db.backup_if_due(DAY_MS).await.unwrap();
        db.close().await;
        // What an interrupted recovery, or a careless hand, leaves behind.
        for leave in [None, Some("")] {
            std::fs::remove_file(&path).unwrap();
            if let Some(content) = leave {
                std::fs::write(&path, content).unwrap();
            }
            let error = Db::open(dir.path()).await.unwrap_err();
            assert_eq!(error.code, Code::StorageCorrupt);
            recover(dir.path(), 5).await.unwrap();
            let db = Db::open(dir.path()).await.unwrap();
            assert_eq!(keys(&db).await, ["a"]);
            db.close().await;
        }
    }

    #[tokio::test]
    async fn a_file_that_cannot_be_opened_is_not_called_damaged() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE_NAME);
        let db = Db::open(dir.path()).await.unwrap();
        put(&db, "a", "1").await.unwrap();
        db.backup_if_due(DAY_MS).await.unwrap();
        db.close().await;
        // SQLite needs this file next to the database, and a folder is in its place.
        std::fs::create_dir(with_suffix(&path, "-shm")).unwrap();
        std::fs::create_dir(with_suffix(&path, "-wal")).unwrap();
        let error = Db::open(dir.path()).await.unwrap_err();
        assert_ne!(error.code, Code::StorageCorrupt, "{error}");
        assert!(recover(dir.path(), 5).await.is_err(), "nothing to recover");
        std::fs::remove_dir(with_suffix(&path, "-shm")).unwrap();
        std::fs::remove_dir(with_suffix(&path, "-wal")).unwrap();
        let db = Db::open(dir.path()).await.unwrap();
        assert_eq!(keys(&db).await, ["a"]);
    }

    #[tokio::test]
    async fn a_damaged_cache_is_simply_replaced() {
        let dir = tempfile::tempdir().unwrap();
        Db::open(dir.path()).await.unwrap().close().await;
        std::fs::write(dir.path().join(CACHE_NAME), "not a database".repeat(1000)).unwrap();
        let db = Db::open(dir.path()).await.unwrap();
        sqlx::query("DELETE FROM cache")
            .execute(db.cache())
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn a_full_disk_is_a_clear_error_and_changes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(dir.path()).await.unwrap();
        put(&db, "before", "1").await.unwrap();
        // SQLite reports this limit exactly like a disk without space.
        sqlx::query("PRAGMA max_page_count = 1")
            .execute(db.writer())
            .await
            .unwrap();
        let error = put(&db, "big", &"z".repeat(1_000_000)).await.unwrap_err();
        assert_eq!(error.code, Code::StorageFull);
        db.close().await;
        let db = Db::open(dir.path()).await.unwrap();
        assert_eq!(keys(&db).await, ["before"]);
        put(&db, "after", "1").await.unwrap();
    }

    #[tokio::test]
    async fn reads_go_on_while_a_write_is_open() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(dir.path()).await.unwrap();
        put(&db, "a", "1").await.unwrap();
        let mut tx = db.writer().begin().await.unwrap();
        sqlx::query("DELETE FROM client_state")
            .execute(&mut *tx)
            .await
            .unwrap();
        assert_eq!(keys(&db).await, ["a"]);
        tx.commit().await.unwrap();
        assert!(keys(&db).await.is_empty());
    }
}
