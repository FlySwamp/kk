//! Installed addons: added by link, ordered, switched off, refreshed.

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use sqlx::{FromRow, SqliteConnection};
use stremio_core::constants::{ADDON_LEGACY_PATH, ADDON_MANIFEST_PATH};
use stremio_core::runtime::Env;
use stremio_core::types::addon::{Manifest, ResourcePath, ResourceResponse};
use url::Url;
use utoipa::ToSchema;

use crate::error::{Code, Error, Result};
use crate::events::Event;
use crate::network::client::is_private_host;
use crate::network::stremio::{StremioEnv, env_error};
use crate::storage::memory::FOR_EVER;
use crate::storage::secret::Secret;
use crate::{Core, lock, now_ms, random_id};

pub(crate) const MAX_ADDONS: usize = 100;
const MAX_LINK_LEN: usize = 16 * 1024;
const REFRESH_AFTER_MS: i64 = 24 * 60 * 60 * 1000;

/// An installed addon. Its link is a secret and never leaves the backend.
#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
pub struct Addon {
    pub id: String,
    /// Lower comes first, everywhere addons are compared.
    pub position: u32,
    pub enabled: bool,
    pub name: String,
    pub description: Option<String>,
    pub version: String,
    pub logo: Option<String>,
    /// What it can give: `catalog`, `meta`, `stream`, `subtitles`.
    pub resources: Vec<String>,
    /// `movie`, `series`, and any other type the addon invents.
    pub types: Vec<String>,
    /// It has a page where its options are chosen.
    pub configurable: bool,
    /// Restored from a backup without its link: send the link again with `PATCH`.
    pub needs_link: bool,
    /// Why its last request failed. Absent when it went well.
    pub problem: Option<Code>,
    pub added_at: i64,
    pub refreshed_at: i64,
}

#[derive(Debug, Default, Deserialize, ToSchema)]
pub struct AddonChanges {
    pub enabled: Option<bool>,
    /// New place in the list, from 0.
    pub position: Option<u32>,
    /// Replaces the link, for instance after changing the options of the addon on its website.
    #[schema(value_type = Option<String>)]
    pub link: Option<Secret>,
}

/// An addon ready to be asked.
#[derive(Debug, Clone)]
pub struct Installed {
    pub id: String,
    pub enabled: bool,
    pub link: Option<Url>,
    pub manifest: Manifest,
    pub(crate) position: u32,
    pub(crate) added_at: i64,
    refreshed_at: i64,
}

#[derive(FromRow)]
struct Row {
    id: String,
    position: u32,
    enabled: bool,
    link_sealed: Option<Vec<u8>>,
    manifest_sealed: Vec<u8>,
    added_at: i64,
    refreshed_at: i64,
}

impl Core {
    pub async fn addons(&self) -> Result<Vec<Addon>> {
        let installed = self.installed().await?;
        Ok(installed.iter().map(|addon| self.describe(addon)).collect())
    }

    /// Every addon, in order, the disabled ones included.
    pub async fn installed(&self) -> Result<Arc<Vec<Installed>>> {
        let version = (self.changes.now(), 0);
        if let Some(installed) = self.memory.addons.get(version) {
            return Ok(installed);
        }
        let mut db = self.db.reader().acquire().await.map_err(Error::from)?;
        let installed = self.load(&mut db).await?;
        Ok(self.memory.addons.keep(version, FOR_EVER, installed))
    }

    /// The addons that can answer this request, in order.
    pub async fn addons_for(&self, path: &ResourcePath) -> Result<Vec<Installed>> {
        let installed = self.installed().await?;
        let able = installed
            .iter()
            .filter(|a| a.enabled && a.link.is_some() && a.manifest.is_resource_supported(path));
        Ok(able.cloned().collect())
    }

    /// Adding the same link again returns the addon already there.
    pub async fn add_addon(&self, link: &Secret) -> Result<Addon> {
        let link = parse_link(link.expose())?;
        let installed = self.installed().await?;
        if let Some(known) = with_link(&installed, &link) {
            return Ok(self.describe(known));
        }
        let manifest = fetch_manifest(&link).await?;
        let now = now_ms();
        let mut tx = self.db.writer().begin().await?;
        let installed = self.load(&mut tx).await?;
        // The same link may have been added while the manifest was on its way.
        if let Some(known) = with_link(&installed, &link) {
            return Ok(self.describe(known));
        }
        if installed.len() >= MAX_ADDONS {
            return Err(Error::invalid(format!("no more than {MAX_ADDONS} addons")));
        }
        let addon = Installed {
            id: random_id(),
            enabled: true,
            link: Some(link),
            manifest,
            position: installed.len() as u32,
            added_at: now,
            refreshed_at: now,
        };
        sqlx::query(
            "INSERT INTO addons (id, position, link_sealed, manifest_sealed, added_at, refreshed_at)
             VALUES (?, ?, ?, ?, ?, ?)",
        )
        .bind(&addon.id)
        .bind(addon.position)
        .bind(self.seal_link(&addon)?)
        .bind(self.seal_manifest(&addon)?)
        .bind(now)
        .bind(now)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        self.start_over();
        self.events.send(Event::AddonsChanged);
        Ok(self.describe(&addon))
    }

    pub async fn change_addon(&self, id: &str, changes: AddonChanges) -> Result<Addon> {
        let relink = match &changes.link {
            Some(link) => {
                let link = parse_link(link.expose())?;
                let manifest = fetch_manifest(&link).await?;
                Some((link, manifest))
            }
            None => None,
        };
        let mut relinked = false;
        let mut tx = self.db.writer().begin().await?;
        let mut installed = self.load(&mut tx).await?;
        let from = position_of(&installed, id)?;
        if let Some((link, manifest)) = relink {
            if with_link(&installed, &link).is_some_and(|other| other.id != id) {
                return Err(Error::invalid("another addon already has this link"));
            }
            installed[from].link = Some(link);
            installed[from].manifest = manifest;
            installed[from].refreshed_at = now_ms();
            lock(&self.problems).remove(id);
            relinked = true;
        }
        if let Some(enabled) = changes.enabled {
            installed[from].enabled = enabled;
        }
        let to = changes
            .position
            .map_or(from, |p| (p as usize).min(installed.len() - 1));
        let moved = installed.remove(from);
        installed.insert(to, moved);
        for (position, addon) in installed.iter_mut().enumerate() {
            addon.position = position as u32;
            sqlx::query("UPDATE addons SET position = ? WHERE id = ?")
                .bind(addon.position)
                .bind(&addon.id)
                .execute(&mut *tx)
                .await?;
        }
        let addon = &installed[to];
        sqlx::query(
            "UPDATE addons SET enabled = ?, link_sealed = ?, manifest_sealed = ?, refreshed_at = ?
             WHERE id = ?",
        )
        .bind(addon.enabled)
        .bind(self.seal_link(addon)?)
        .bind(self.seal_manifest(addon)?)
        .bind(addon.refreshed_at)
        .bind(&addon.id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        if relinked {
            // Its old answers belong to the old link.
            self.forget_addon(id).await;
        }
        self.start_over();
        self.events.send(Event::AddonsChanged);
        Ok(self.describe(addon))
    }

    pub async fn remove_addon(&self, id: &str) -> Result<()> {
        let mut tx = self.db.writer().begin().await?;
        let installed = self.load(&mut tx).await?;
        let position = position_of(&installed, id)?;
        sqlx::query("DELETE FROM addons WHERE id = ?")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        sqlx::query("UPDATE addons SET position = position - 1 WHERE position > ?")
            .bind(position as u32)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        lock(&self.problems).remove(id);
        self.forget_addon(id).await;
        self.start_over();
        self.events.send(Event::AddonsChanged);
        Ok(())
    }

    /// Its settings may have changed: its manifest is read again, and what it answered is asked
    /// again.
    pub async fn refresh_addon(&self, id: &str) -> Result<Addon> {
        self.read_again(id, true).await
    }

    async fn read_again(&self, id: &str, forget: bool) -> Result<Addon> {
        let installed = self.installed().await?;
        let mut addon = installed[position_of(&installed, id)?].clone();
        let before = addon.refreshed_at;
        let fetched = fetch_manifest(link_of(&addon)?).await;
        self.note_problem(id, fetched.as_ref().err());
        addon.manifest = fetched?;
        addon.refreshed_at = now_ms();
        // Only the manifest, and only if nobody changed the addon in the meantime.
        let done = sqlx::query(
            "UPDATE addons SET manifest_sealed = ?, refreshed_at = ? WHERE id = ? AND refreshed_at = ?",
        )
        .bind(self.seal_manifest(&addon)?)
        .bind(addon.refreshed_at)
        .bind(id)
        .bind(before)
        .execute(self.db.writer())
        .await?;
        if done.rows_affected() == 0 {
            let installed = self.installed().await?;
            return Ok(self.describe(&installed[position_of(&installed, id)?]));
        }
        if forget {
            self.forget_addon(id).await;
        }
        self.start_over();
        self.events.send(Event::AddonsChanged);
        Ok(self.describe(&addon))
    }

    /// Refreshes the addons that were not refreshed for a day.
    pub async fn refresh_old_addons(&self) -> Result<()> {
        let limit = now_ms() - REFRESH_AFTER_MS;
        for addon in self.installed().await?.iter() {
            if addon.enabled && addon.link.is_some() && addon.refreshed_at < limit {
                // A failure is noted on the addon, and its old manifest still works.
                let _ = self.read_again(&addon.id, false).await;
            }
        }
        Ok(())
    }

    /// Sends one request of the addon protocol.
    pub async fn ask(&self, addon: &Installed, path: &ResourcePath) -> Result<ResourceResponse> {
        let start = std::time::Instant::now();
        // Two steps: the transport itself cannot be held across an await.
        let request = StremioEnv::addon_transport(link_of(addon)?).resource(path);
        let answer = request.await.map_err(env_error);
        let error = answer.as_ref().err();
        // "I do not have this title" is an answer, not a breakdown. It does not say that the rest
        // works again either.
        if error.is_none_or(|e| e.code != Code::NotFound) {
            self.note_problem(&addon.id, error);
        }
        tracing::debug!(
            addon = addon.manifest.name,
            resource = path.resource,
            ms = start.elapsed().as_millis() as u64,
            error = ?error.map(|e| e.code),
            "addon answered"
        );
        answer
    }

    pub(crate) fn note_problem(&self, id: &str, error: Option<&Error>) {
        let code = error.map(|e| e.code);
        let before = {
            let mut problems = lock(&self.problems);
            match code {
                Some(code) => problems.insert(id.to_owned(), code),
                None => problems.remove(id),
            }
        };
        // Pages load again at each of these events: another reason is not worth it.
        if before.is_some() != code.is_some() {
            self.events.send(Event::AddonsChanged);
        }
    }

    fn describe(&self, addon: &Installed) -> Addon {
        let manifest = &addon.manifest;
        let mut resources: Vec<String> = manifest
            .resources
            .iter()
            .map(|r| r.name().to_owned())
            .collect();
        if !manifest.catalogs.is_empty() {
            resources.push("catalog".to_owned());
        }
        resources.sort();
        resources.dedup();
        Addon {
            id: addon.id.clone(),
            position: addon.position,
            enabled: addon.enabled,
            name: manifest.name.clone(),
            description: manifest.description.clone(),
            version: manifest.version.to_string(),
            logo: manifest.logo.as_ref().map(Url::to_string),
            resources,
            types: manifest.types.clone(),
            configurable: manifest.behavior_hints.configurable,
            needs_link: addon.link.is_none(),
            problem: lock(&self.problems).get(&addon.id).copied(),
            added_at: addon.added_at,
            refreshed_at: addon.refreshed_at,
        }
    }

    pub(crate) async fn load(&self, db: &mut SqliteConnection) -> Result<Vec<Installed>> {
        let rows: Vec<Row> = sqlx::query_as(
            "SELECT id, position, enabled, link_sealed, manifest_sealed, added_at, refreshed_at
             FROM addons ORDER BY position",
        )
        .fetch_all(db)
        .await?;
        let open = |row: Row| {
            let link = row
                .link_sealed
                .map(|blob| self.vault.unseal_json(&link_context(&row.id), &blob))
                .transpose()?;
            let manifest = self
                .vault
                .unseal_json(&manifest_context(&row.id), &row.manifest_sealed)?;
            Ok(Installed {
                id: row.id,
                enabled: row.enabled,
                link,
                manifest,
                position: row.position,
                added_at: row.added_at,
                refreshed_at: row.refreshed_at,
            })
        };
        rows.into_iter().map(open).collect()
    }

    fn seal_link(&self, addon: &Installed) -> Result<Option<Vec<u8>>> {
        let seal = |link| self.vault.seal_json(&link_context(&addon.id), link);
        addon.link.as_ref().map(seal).transpose()
    }

    fn seal_manifest(&self, addon: &Installed) -> Result<Vec<u8>> {
        self.seal_manifest_of(&addon.id, &addon.manifest)
    }

    pub(crate) fn seal_manifest_of(&self, id: &str, manifest: &Manifest) -> Result<Vec<u8>> {
        self.vault.seal_json(&manifest_context(id), manifest)
    }
}

fn link_context(id: &str) -> String {
    format!("addons.link:{id}")
}

fn manifest_context(id: &str) -> String {
    format!("addons.manifest:{id}")
}

fn with_link<'a>(installed: &'a [Installed], link: &Url) -> Option<&'a Installed> {
    installed.iter().find(|a| a.link.as_ref() == Some(link))
}

fn position_of(installed: &[Installed], id: &str) -> Result<usize> {
    installed
        .iter()
        .position(|a| a.id == id)
        .ok_or_else(|| Error::not_found("addon"))
}

fn link_of(addon: &Installed) -> Result<&Url> {
    addon
        .link
        .as_ref()
        .ok_or_else(|| Error::new(Code::AddonNeedsLink, "give the link of this addon again"))
}

async fn fetch_manifest(link: &Url) -> Result<Manifest> {
    let request = StremioEnv::addon_transport(link).manifest();
    let manifest = request
        .await
        .map_err(env_error)
        .map_err(|error| match error.code {
            Code::UpstreamInvalid | Code::NotFound => {
                Error::new(Code::AddonInvalid, "there is no Stremio addon at this link")
            }
            _ => error,
        })?;
    if manifest.behavior_hints.configuration_required {
        return Err(Error::new(
            Code::AddonNeedsConfiguration,
            "this addon must first be configured on its website, which gives another link",
        ));
    }
    Ok(manifest)
}

/// Accepts what people really paste: `stremio://`, a page ending in `/configure`, or the bare
/// address of the addon. Messages never quote the link.
fn parse_link(text: &str) -> Result<Url> {
    let invalid = |why: &str| Error::new(Code::AddonInvalid, format!("the addon link {why}"));
    let text = text.trim();
    if text.is_empty() || text.len() > MAX_LINK_LEN {
        return Err(invalid("is empty or too long"));
    }
    let text = match text.split_once("://") {
        Some((scheme, rest)) if scheme.eq_ignore_ascii_case("stremio") => format!("https://{rest}"),
        Some(_) => text.to_owned(),
        None => format!("https://{text}"),
    };
    let mut url = Url::parse(&text).map_err(|_| invalid("is not a valid address"))?;
    url.set_fragment(None);
    match (url.scheme(), url.host()) {
        ("https", Some(_)) => {}
        // Without encryption, the keys inside the link would travel in clear.
        ("http", Some(host)) if is_private_host(&host) => {}
        ("http", Some(_)) => return Err(invalid("must start with https://")),
        _ => return Err(invalid("must start with https:// or stremio://")),
    }
    let path = url.path().trim_end_matches('/').to_owned();
    if !path.ends_with(ADDON_MANIFEST_PATH) && !path.ends_with(ADDON_LEGACY_PATH) {
        let base = path.strip_suffix("/configure").unwrap_or(&path);
        url.set_path(&format!("{base}{ADDON_MANIFEST_PATH}"));
    }
    Ok(url)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_the_links_people_paste() {
        for (pasted, expected) in [
            (
                "https://a.example/manifest.json",
                "https://a.example/manifest.json",
            ),
            (
                "  stremio://a.example/manifest.json\n",
                "https://a.example/manifest.json",
            ),
            (
                "STREMIO://a.example/k=v/manifest.json",
                "https://a.example/k=v/manifest.json",
            ),
            (
                "https://a.example/configure",
                "https://a.example/manifest.json",
            ),
            (
                "https://a.example/k=v/configure/",
                "https://a.example/k=v/manifest.json",
            ),
            ("https://a.example", "https://a.example/manifest.json"),
            ("a.example/abc/", "https://a.example/abc/manifest.json"),
            (
                "https://a.example/manifest.json?key=1#x",
                "https://a.example/manifest.json?key=1",
            ),
            (
                "https://a.example/x=1|y=2/manifest.json",
                "https://a.example/x=1|y=2/manifest.json",
            ),
            (
                "https://a.example/stremio/v1",
                "https://a.example/stremio/v1",
            ),
            (
                "http://127.0.0.1:7000/manifest.json",
                "http://127.0.0.1:7000/manifest.json",
            ),
            ("http://nas:7000", "http://nas:7000/manifest.json"),
        ] {
            assert_eq!(parse_link(pasted).unwrap().as_str(), expected, "{pasted}");
        }
    }

    #[test]
    fn refuses_other_links_without_quoting_them() {
        for pasted in [
            "",
            "   ",
            "http://a.example/SECRET/manifest.json",
            "ftp://a.example/SECRET/manifest.json",
            "https://",
            "javascript:SECRET",
            "https://exa mple/SECRET",
            &"a".repeat(MAX_LINK_LEN + 1),
        ] {
            let error = parse_link(pasted).unwrap_err();
            assert_eq!(error.code, Code::AddonInvalid, "{pasted}");
            assert!(!error.message.contains("SECRET"));
        }
    }
}
