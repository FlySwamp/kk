//! Everything the user did, in one JSON file, without any secret: no key, no token, no addon link,
//! no image address.

use std::collections::HashSet;
use std::hash::Hash;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use serde_json::value::RawValue;
use sha2::{Digest, Sha256};
use sqlx::FromRow;
use stremio_core::types::addon::Manifest;
use utoipa::ToSchema;

use crate::catalog::content::{Shape, Title};
use crate::error::{Code, Error, Result};
use crate::events::Event;
use crate::user::settings::Settings;
use crate::watching::lists::{Feedback, bare, title_context};
use crate::watching::progress::PlayerState;
use crate::{Core, now_ms};

const FORMAT: &str = "film-backup";
const VERSION: u32 = 1;
/// Larger numbers are no time and no count, and would overflow the ranks.
const MAX_NUMBER: i64 = 1 << 53;

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct Backup {
    /// Always `film-backup`.
    pub format: String,
    pub version: u32,
    pub created_at: i64,
    pub app_version: String,
    /// SHA-256 of `content`, to notice a damaged file.
    pub checksum: String,
    /// JSON, as text: a program that reads this file and writes it again does not change it.
    pub content: String,
}

/// What came back.
#[derive(Debug, Default, Serialize, ToSchema)]
pub struct Restored {
    pub viewings: u32,
    pub titles_decided: u32,
    pub settings: u32,
    pub addons: u32,
    /// Addons whose link must be given again.
    pub addons_without_link: u32,
}

/// Unknown fields are ignored and missing ones defaulted: an older app reads a newer file.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct Content {
    settings: Vec<Setting>,
    client_state: Vec<ClientState>,
    viewings: Vec<Viewing>,
    decisions: Vec<Decision>,
    announced: Vec<Announced>,
    home_rows: Vec<HomeRow>,
    titles: Vec<KnownTitle>,
    addons: Vec<SavedAddon>,
    /// Ids, in the order they were followed.
    followed_teams: Vec<String>,
    last_rank: i64,
}

#[derive(Debug, Serialize, Deserialize)]
struct Setting {
    id: String,
    value: Box<RawValue>,
}

#[derive(Debug, Serialize, Deserialize)]
struct ClientState {
    client: String,
    key: String,
    value: Box<RawValue>,
    #[serde(default)]
    updated_at: i64,
}

#[derive(Debug, Default, Serialize, Deserialize, FromRow)]
#[serde(default)]
struct Viewing {
    id: String,
    r#type: String,
    title_id: String,
    video_id: String,
    season: Option<u32>,
    episode: Option<u32>,
    rank: i64,
    started_at: i64,
    updated_at: i64,
    state: Option<PlayerState>,
    position_ms: i64,
    duration_ms: i64,
    credits_ms: Option<i64>,
    #[serde(default = "no_parts")]
    seen: String,
    #[serde(default = "no_parts")]
    base: String,
    base_finished: bool,
    base_n: u32,
    finished: bool,
    by_hand: bool,
    chain: u32,
}

#[derive(Debug, Default, Serialize, Deserialize, FromRow)]
#[serde(default)]
struct Decision {
    r#type: String,
    title_id: String,
    listed_at: Option<i64>,
    listed_rank: Option<i64>,
    feedback: Option<Feedback>,
    feedback_at: Option<i64>,
    dismissed_rank: Option<i64>,
    forgotten: bool,
    tracks: Option<String>,
}

#[derive(Debug, Default, Serialize, Deserialize, FromRow)]
#[serde(default)]
struct Announced {
    r#type: String,
    title_id: String,
    video_id: String,
    announced_at: i64,
}

#[derive(Debug, Default, Serialize, Deserialize, FromRow)]
#[serde(default)]
struct HomeRow {
    id: String,
    position: Option<u32>,
    hidden: bool,
    name: Option<String>,
}

/// Without images and description: the address of an image can hold a key.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct KnownTitle {
    r#type: String,
    id: String,
    name: String,
    release_info: Option<String>,
    released_at: Option<i64>,
    runtime_ms: Option<u64>,
    genres: Vec<String>,
    rating: Option<f32>,
    poster_shape: Option<Shape>,
}

/// Without its link and its manifest.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct SavedAddon {
    id: String,
    position: u32,
    enabled: bool,
    name: String,
    description: Option<String>,
    version: String,
    types: Vec<String>,
    added_at: i64,
}

fn no_parts() -> String {
    "[]".to_owned()
}

impl Backup {
    pub fn file_name(&self) -> String {
        let at = chrono::DateTime::from_timestamp_millis(self.created_at).unwrap_or_default();
        format!("film-backup-{}.json", at.date_naive())
    }

    /// What the file holds.
    pub fn counts(&self) -> Result<Restored> {
        let content = parse(&self.content)?;
        Ok(Restored {
            viewings: content.viewings.len() as u32,
            titles_decided: content.decisions.len() as u32,
            settings: content.settings.len() as u32,
            addons: content.addons.len() as u32,
            addons_without_link: 0,
        })
    }
}

/// The error of a file that cannot be restored.
pub fn damaged() -> Error {
    Error::new(
        Code::BackupDamaged,
        "The backup file is damaged. Nothing was changed.",
    )
}

impl Core {
    pub async fn export(&self) -> Result<Backup> {
        // One transaction: the file shows one moment.
        let mut tx = self.db.reader().begin().await?;
        let settings: Vec<(String, String)> =
            sqlx::query_as("SELECT id, value FROM settings WHERE profile_id = 1 ORDER BY id")
                .fetch_all(&mut *tx)
                .await?;
        let settings = settings
            .into_iter()
            // A value that is not JSON is ignored by the app too.
            .filter_map(|(id, value)| {
                let value = RawValue::from_string(value).ok()?;
                Some(Setting { id, value })
            })
            .collect();
        let client_state: Vec<(String, String, String, i64)> = sqlx::query_as(
            "SELECT client, key, value, updated_at FROM client_state
             WHERE profile_id = 1 ORDER BY client, key",
        )
        .fetch_all(&mut *tx)
        .await?;
        let client_state = client_state
            .into_iter()
            .map(|(client, key, value, updated_at)| {
                Ok(ClientState {
                    client,
                    key,
                    value: RawValue::from_string(value)?,
                    updated_at,
                })
            })
            .collect::<Result<_>>()?;
        let viewings = sqlx::query_as(
            "SELECT id, type, title_id, video_id, season, episode, rank, started_at, updated_at,
                state, position_ms, duration_ms, credits_ms, seen, base, base_finished, base_n,
                finished, by_hand, chain
             FROM viewings WHERE profile_id = 1 AND rank > 0 ORDER BY rank, id",
        )
        .fetch_all(&mut *tx)
        .await?;
        let decisions = sqlx::query_as(
            "SELECT type, title_id, listed_at, listed_rank, feedback, feedback_at, dismissed_rank,
                forgotten, tracks
             FROM decisions WHERE profile_id = 1 ORDER BY type, title_id",
        )
        .fetch_all(&mut *tx)
        .await?;
        let announced = sqlx::query_as(
            "SELECT type, title_id, video_id, announced_at FROM announced
             WHERE profile_id = 1 ORDER BY type, video_id",
        )
        .fetch_all(&mut *tx)
        .await?;
        let home_rows = sqlx::query_as(
            "SELECT id, position, hidden, name FROM home_rows WHERE profile_id = 1 ORDER BY id",
        )
        .fetch_all(&mut *tx)
        .await?;
        let sealed: Vec<(String, String, Vec<u8>)> =
            sqlx::query_as("SELECT type, id, title_sealed FROM titles ORDER BY type, id")
                .fetch_all(&mut *tx)
                .await?;
        let titles = sealed
            .into_iter()
            .filter_map(|(kind, id, blob)| {
                let context = title_context(&kind, &id);
                let title: Title = self.vault.unseal_json(&context, &blob).ok()?;
                Some(KnownTitle {
                    r#type: kind,
                    id,
                    name: title.name,
                    release_info: title.release_info,
                    released_at: title.released_at,
                    runtime_ms: title.runtime_ms,
                    genres: title.genres,
                    rating: title.rating,
                    poster_shape: Some(title.poster_shape),
                })
            })
            .collect();
        let addons = self.load(&mut tx).await?;
        let addons = addons
            .iter()
            .map(|addon| SavedAddon {
                id: addon.id.clone(),
                position: addon.position,
                enabled: addon.enabled,
                name: addon.manifest.name.clone(),
                description: addon.manifest.description.clone(),
                version: addon.manifest.version.to_string(),
                types: addon.manifest.types.clone(),
                added_at: addon.added_at,
            })
            .collect();
        let followed_teams = sqlx::query_scalar(
            "SELECT team_id FROM followed_teams WHERE profile_id = 1 ORDER BY position, team_id",
        )
        .fetch_all(&mut *tx)
        .await?;
        let last_rank = sqlx::query_scalar("SELECT last FROM ranks")
            .fetch_one(&mut *tx)
            .await?;
        tx.commit().await?;
        let content = serde_json::to_string(&Content {
            settings,
            client_state,
            viewings,
            decisions,
            announced,
            home_rows,
            titles,
            addons,
            followed_teams,
            last_rank,
        })?;
        Ok(Backup {
            format: FORMAT.to_owned(),
            version: VERSION,
            created_at: now_ms(),
            app_version: env!("CARGO_PKG_VERSION").to_owned(),
            checksum: checksum(&content),
            content,
        })
    }

    /// Replaces what the user did by what the file holds, all of it or nothing. Installed addons
    /// and their links stay. A copy of the database is made first.
    pub async fn import(&self, backup: Backup) -> Result<Restored> {
        if backup.format != FORMAT {
            return Err(damaged());
        }
        if backup.version > VERSION {
            return Err(Error::invalid(
                "this backup was made by a newer version of the app",
            ));
        }
        if backup.version != VERSION || backup.checksum != checksum(&backup.content) {
            return Err(damaged());
        }
        let content = parse(&backup.content)?;
        check(&content)?;
        let settings = accepted_settings(&content.settings);
        let addons = content
            .addons
            .into_iter()
            .map(|addon| Ok((manifest(&addon)?, addon)))
            .collect::<Result<Vec<_>>>()?;
        let now = now_ms();
        self.db.backup_now(now).await?;

        let mut restored = Restored {
            viewings: content.viewings.len() as u32,
            titles_decided: content.decisions.len() as u32,
            settings: settings.len() as u32,
            ..Restored::default()
        };
        let mut tx = self.db.writer().begin().await?;
        // The beats go with their viewings.
        for query in [
            "DELETE FROM settings",
            "DELETE FROM client_state",
            "DELETE FROM viewings",
            "DELETE FROM decisions",
            "DELETE FROM announced",
            "DELETE FROM home_rows",
            "DELETE FROM followed_teams",
        ] {
            sqlx::query(query).execute(&mut *tx).await?;
        }
        for (id, value) in settings {
            sqlx::query("INSERT INTO settings (id, value, updated_at) VALUES (?, ?, ?)")
                .bind(id)
                .bind(value)
                .bind(now)
                .execute(&mut *tx)
                .await?;
        }
        for row in &content.client_state {
            sqlx::query(
                "INSERT INTO client_state (client, key, value, updated_at) VALUES (?, ?, ?, ?)",
            )
            .bind(&row.client)
            .bind(&row.key)
            .bind(row.value.get())
            .bind(row.updated_at)
            .execute(&mut *tx)
            .await?;
        }
        for row in &content.viewings {
            sqlx::query(
                "INSERT INTO viewings (id, type, title_id, video_id, season, episode, rank,
                    started_at, updated_at, state, position_ms, duration_ms, credits_ms, seen, base,
                    base_finished, base_n, finished, by_hand, chain)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            )
            .bind(&row.id)
            .bind(&row.r#type)
            .bind(&row.title_id)
            .bind(&row.video_id)
            .bind(row.season)
            .bind(row.episode)
            .bind(row.rank)
            .bind(row.started_at)
            .bind(row.updated_at)
            .bind(row.state.unwrap_or(PlayerState::Paused))
            .bind(row.position_ms)
            .bind(row.duration_ms)
            .bind(row.credits_ms)
            .bind(&row.seen)
            .bind(&row.base)
            .bind(row.base_finished)
            .bind(row.base_n)
            .bind(row.finished)
            .bind(row.by_hand)
            .bind(row.chain)
            .execute(&mut *tx)
            .await?;
        }
        for row in &content.decisions {
            sqlx::query(
                "INSERT INTO decisions (type, title_id, listed_at, listed_rank, feedback,
                    feedback_at, dismissed_rank, forgotten, tracks)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
            )
            .bind(&row.r#type)
            .bind(&row.title_id)
            .bind(row.listed_at)
            .bind(row.listed_rank)
            .bind(row.feedback)
            .bind(row.feedback_at)
            .bind(row.dismissed_rank)
            .bind(row.forgotten)
            .bind(&row.tracks)
            .execute(&mut *tx)
            .await?;
        }
        for row in &content.announced {
            sqlx::query(
                "INSERT INTO announced (type, title_id, video_id, announced_at)
                 VALUES (?, ?, ?, ?)",
            )
            .bind(&row.r#type)
            .bind(&row.title_id)
            .bind(&row.video_id)
            .bind(row.announced_at)
            .execute(&mut *tx)
            .await?;
        }
        for row in &content.home_rows {
            sqlx::query("INSERT INTO home_rows (id, position, hidden, name) VALUES (?, ?, ?, ?)")
                .bind(&row.id)
                .bind(row.position)
                .bind(row.hidden)
                .bind(&row.name)
                .execute(&mut *tx)
                .await?;
        }
        for (position, id) in (1_u32..).zip(&content.followed_teams) {
            sqlx::query("INSERT INTO followed_teams (team_id, position) VALUES (?, ?)")
                .bind(id)
                .bind(position)
                .execute(&mut *tx)
                .await?;
        }
        for row in content.titles {
            let context = title_context(&row.r#type, &row.id);
            let mut title = bare(&row.r#type, &row.id);
            title.name = row.name;
            title.release_info = row.release_info;
            title.released_at = row.released_at;
            title.runtime_ms = row.runtime_ms;
            title.genres = row.genres;
            title.rating = row.rating;
            title.poster_shape = row.poster_shape.unwrap_or(Shape::Poster);
            // A title already known has its images: it stays.
            sqlx::query("INSERT OR IGNORE INTO titles VALUES (?, ?, ?, ?)")
                .bind(&row.r#type)
                .bind(&row.id)
                .bind(self.vault.seal_json(&context, &title)?)
                .bind(now)
                .execute(&mut *tx)
                .await?;
        }
        // Whatever the file says, what comes next must come after everything in it.
        let ranks = content.viewings.iter().map(|v| v.rank);
        let others = content.decisions.iter();
        let others = others
            .flat_map(|d| [d.listed_rank, d.dismissed_rank])
            .flatten();
        let last = ranks.chain(others).max().unwrap_or(0);
        sqlx::query("UPDATE ranks SET last = max(last, ?)")
            .bind(last.max(content.last_rank))
            .execute(&mut *tx)
            .await?;

        let mut installed = self.load(&mut tx).await?.len();
        for (manifest, addon) in addons {
            let known: Option<bool> =
                sqlx::query_scalar("SELECT link_sealed IS NULL FROM addons WHERE id = ?")
                    .bind(&addon.id)
                    .fetch_optional(&mut *tx)
                    .await?;
            let needs_link = match known {
                Some(needs_link) => needs_link,
                None if installed >= crate::catalog::addons::MAX_ADDONS => continue,
                None => {
                    let sealed = self.seal_manifest_of(&addon.id, &manifest)?;
                    sqlx::query(
                        "INSERT INTO addons (id, position, enabled, manifest_sealed, added_at,
                            refreshed_at) VALUES (?, ?, ?, ?, ?, 0)",
                    )
                    .bind(&addon.id)
                    .bind(installed as u32)
                    .bind(addon.enabled)
                    .bind(sealed)
                    .bind(addon.added_at)
                    .execute(&mut *tx)
                    .await?;
                    installed += 1;
                    true
                }
            };
            restored.addons += 1;
            restored.addons_without_link += u32::from(needs_link);
        }
        tx.commit().await?;

        self.start_over();
        self.events.send(Event::SettingsChanged);
        self.events.send(Event::AddonsChanged);
        self.events.send(Event::SportChanged);
        self.events.send(Event::Resync);
        Ok(restored)
    }
}

fn checksum(content: &str) -> String {
    let digest = Sha256::digest(content.as_bytes());
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn parse(content: &str) -> Result<Content> {
    serde_json::from_str(content).map_err(|_| damaged())
}

/// The settings this version accepts, as they are kept.
fn accepted_settings(rows: &[Setting]) -> Vec<(&str, String)> {
    let mut checked = Settings::default();
    rows.iter()
        .filter_map(|row| {
            let value: Value = serde_json::from_str(row.value.get()).ok()?;
            let value = checked.set(&row.id, &value).ok()?;
            Some((row.id.as_str(), value.to_string()))
        })
        .collect()
}

/// Enough to show it until its link is given again.
fn manifest(addon: &SavedAddon) -> Result<Manifest> {
    let manifest = serde_json::json!({
        "id": addon.id,
        "version": addon.version,
        "name": addon.name,
        "description": addon.description,
        "types": addon.types,
        "resources": [],
    });
    serde_json::from_value(manifest).map_err(|_| damaged())
}

/// Every value can be written and read back: nothing is changed for a file that fails here.
fn check(content: &Content) -> Result<()> {
    let number = |n: i64| (0..MAX_NUMBER).contains(&n);
    let maybe = |n: Option<i64>| n.is_none_or(number);
    let named = |names: &[&str]| names.iter().all(|name| !name.is_empty());
    let parts = |json: &str| {
        let list = serde_json::from_str::<Vec<(u64, u64)>>(json);
        list.is_ok_and(|list| list.iter().all(|(from, to)| from <= to))
    };
    let fine = number(content.last_rank)
        && unique(content.settings.iter().map(|s| &s.id))
        && unique(content.client_state.iter().map(|c| (&c.client, &c.key)))
        && content
            .client_state
            .iter()
            .all(|c| named(&[&c.client, &c.key]) && number(c.updated_at))
        && unique(content.viewings.iter().map(|v| &v.id))
        && content.viewings.iter().all(|v| {
            named(&[&v.id, &v.r#type, &v.title_id, &v.video_id])
                && v.rank > 0
                && [
                    v.rank,
                    v.started_at,
                    v.updated_at,
                    v.position_ms,
                    v.duration_ms,
                ]
                .into_iter()
                .all(number)
                && maybe(v.credits_ms)
                && parts(&v.seen)
                && parts(&v.base)
        })
        && unique(content.decisions.iter().map(|d| (&d.r#type, &d.title_id)))
        && content.decisions.iter().all(|d| {
            let tracks = d.tracks.as_deref();
            named(&[&d.r#type, &d.title_id])
                && [d.listed_at, d.listed_rank, d.feedback_at, d.dismissed_rank]
                    .into_iter()
                    .all(maybe)
                && tracks.is_none_or(|json| serde_json::from_str::<Value>(json).is_ok())
        })
        && unique(content.announced.iter().map(|a| (&a.r#type, &a.video_id)))
        && content
            .announced
            .iter()
            .all(|a| named(&[&a.r#type, &a.title_id, &a.video_id]) && number(a.announced_at))
        && unique(content.home_rows.iter().map(|r| &r.id))
        && content.home_rows.iter().all(|r| named(&[&r.id]))
        && unique(content.titles.iter().map(|t| (&t.r#type, &t.id)))
        && content.titles.iter().all(|t| named(&[&t.r#type, &t.id]))
        && unique(content.followed_teams.iter())
        && content.followed_teams.iter().all(|id| named(&[id]))
        && unique(content.addons.iter().map(|a| &a.id))
        && content
            .addons
            .iter()
            .all(|a| named(&[&a.id]) && number(a.added_at));
    if fine { Ok(()) } else { Err(damaged()) }
}

fn unique<T: Eq + Hash>(keys: impl Iterator<Item = T>) -> bool {
    let mut seen = HashSet::new();
    keys.into_iter().all(|key| seen.insert(key))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_setting_of_another_version_is_skipped() {
        let row = |id: &str, value: &str| Setting {
            id: id.to_owned(),
            value: RawValue::from_string(value.to_owned()).unwrap(),
        };
        let rows = [
            row("old.setting", "1"),
            row("playback.tries", "\"many\""),
            row("playback.hdr", "false"),
        ];
        let accepted = accepted_settings(&rows);
        assert_eq!(accepted, [("playback.hdr", "false".to_owned())]);
    }

    #[tokio::test]
    async fn a_duplicate_is_refused_and_an_unknown_field_is_not() {
        let dir = tempfile::tempdir().unwrap();
        let vault = crate::storage::secret::Vault::from_key(&[1; 32]);
        let core = Core::open(dir.path(), vault).await.unwrap();
        let file = async |content: &str| {
            let mut backup = core.export().await.unwrap();
            backup.content = content.to_owned();
            backup.checksum = checksum(&backup.content);
            backup
        };
        let viewing = r#"{"id":"a","type":"movie","title_id":"tt1","video_id":"tt1","rank":1}"#;
        let twice = format!(r#"{{"viewings":[{viewing},{viewing}]}}"#);
        let error = core.import(file(&twice).await).await.unwrap_err();
        assert_eq!(error.code, Code::BackupDamaged);
        assert_eq!(core.export().await.unwrap().counts().unwrap().viewings, 0);
        // A newer app added a field, and an older one left most of them out.
        let newer = format!(r#"{{"viewings":[{viewing}],"more":1.50}}"#);
        let restored = core.import(file(&newer).await).await.unwrap();
        assert_eq!(restored.viewings, 1);
        assert_eq!(core.export().await.unwrap().counts().unwrap().viewings, 1);
    }
}
