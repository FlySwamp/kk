//! The home page: rows of titles, in the order the user wants. A row that is empty or broken is left
//! out, and nothing here waits long: what arrives late is announced and shown the next time.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use futures::FutureExt;
use futures::future::BoxFuture;
use serde::{Deserialize, Serialize};
use tokio::time::{Instant, timeout_at};
use utoipa::ToSchema;

use crate::catalog::content::{Browse, Catalog, Episode, SPORT, Title};
use crate::catalog::suggest::{Favourite, Suggestion, Why};
use crate::error::{Error, Result};
use crate::events::Event;
use crate::storage::cache::DAY;
use crate::watching::lists::{Action, ActionKind};
use crate::{Core, now_ms};

const ROW_ITEMS: usize = 30;
/// Nobody scrolls further, and an addon can have hundreds of catalogs.
const MAX_ROWS: usize = 60;
const KEPT: Duration = Duration::from_secs(5 * 60);
const KEPT_INCOMPLETE: Duration = Duration::from_secs(20);
/// The series watched last: the calendar shows them all.
const MAX_SERIES: usize = 100;
/// The rows still missing after this time are left out for now.
const WAIT: Duration = Duration::from_millis(3500);
/// A title that says so little is not worth a row "because you watched it".
const MIN_BECAUSE: f64 = 0.6;
const MIN_BECAUSE_ITEMS: usize = 5;
const NEW_FOR: i64 = 30 * DAY;
/// Below, the user is asked for a few titles they like.
const ENOUGH_FAVOURITES: usize = 3;
const MAX_NAME_LEN: usize = 100;

const CONTINUE: &str = "continue";
const NEW_EPISODES: &str = "new_episodes";
const PICK: &str = "pick_titles";
const FOR_YOU: &str = "for_you";
const BECAUSE: [&str; 3] = ["because_1", "because_2", "because_3"];
const LIBRARY: &str = "library";
const TRENDING: &str = "trending";

#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
pub struct Home {
    pub rows: Vec<Row>,
}

/// For an interface in the same program, and ready to send to the others.
#[derive(Debug)]
pub struct HomePage {
    pub home: Home,
    pub json: Bytes,
}

#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
pub struct Row {
    /// Stable: to give to `PATCH /home/rows`.
    pub id: String,
    pub kind: RowKind,
    /// The one the user chose, else the one of the addon for a catalog. Absent for the others: the
    /// interface has its own words.
    pub name: Option<String>,
    /// `name` is the one the user chose.
    pub renamed: bool,
    /// Only for `because`: the title it comes from.
    pub because: Option<Title>,
    /// Only for `catalog`: where the rest of it is.
    pub catalog: Option<CatalogRef>,
    pub items: Vec<Item>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum RowKind {
    /// Videos left in the middle, and next episodes.
    Continue,
    /// Episodes of followed series that came out in the last 30 days.
    NewEpisodes,
    /// Nothing is known about the user yet: ask which of these they like, with `/feedback`.
    PickTitles,
    ForYou,
    /// Close to a title the user liked.
    Because,
    Library,
    /// What everyone watches this week.
    Trending,
    /// A catalog of an addon.
    Catalog,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct CatalogRef {
    pub addon_id: String,
    pub addon_name: String,
    pub r#type: String,
    pub id: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
pub struct Item {
    pub title: Title,
    /// What to play, for `continue` and `new_episodes`.
    pub action: Option<Action>,
    /// Why it is suggested, for `for_you`.
    pub reason: Option<Why>,
}

/// A row and what the user decided about it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct RowSetting {
    pub id: String,
    pub kind: RowKind,
    pub name: Option<String>,
    /// `name` is the one the user chose.
    pub renamed: bool,
    /// Only for `catalog`.
    pub catalog: Option<CatalogRef>,
    pub hidden: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, ToSchema)]
pub struct RowChange {
    pub id: String,
    /// New place among all the rows, from 0.
    pub position: Option<usize>,
    pub hidden: Option<bool>,
    /// An empty name gives back the usual one.
    pub name: Option<String>,
}

impl Catalog {
    /// Where its row goes while the user has not moved it: what everyone watches first, then what
    /// is new, then the services, then one genre at a time. An addon can have a hundred catalogs in
    /// any order.
    pub fn usual_place(&self) -> u8 {
        let name = self.name.to_lowercase();
        let says = |words: &[&str]| words.iter().any(|word| name.contains(word));
        // `Action Movies`, `Crime Shows`: the name is one of its own filters.
        let genre = self.filters.iter().any(|filter| {
            filter.options.iter().any(|option| {
                let option = option.to_lowercase();
                option.len() > 2 && name.starts_with(&option)
            })
        });
        let anime = u8::from(self.r#type.starts_with("anime"));
        match () {
            () if says(&["trending"]) => anime * 2,
            () if says(&["popular", "top"]) => 1 + anime * 2,
            () if says(&["latest", "new", "airing"]) => 4,
            () if genre => 7,
            () if says(&["rated", "featured"]) => 6,
            () => 5,
        }
    }
}

impl From<Title> for Item {
    fn from(title: Title) -> Self {
        Self {
            title,
            action: None,
            reason: None,
        }
    }
}

/// A title is suggested once: the row that comes first keeps it. A row "because you watched" that
/// has too little left to say goes away.
fn once(rows: &mut Vec<Row>) {
    let mut seen: HashSet<(String, String)> = HashSet::new();
    rows.retain_mut(|row| {
        if !matches!(row.kind, RowKind::ForYou | RowKind::Because) {
            return true;
        }
        let known = |item: &Item| (item.title.r#type.clone(), item.title.id.clone());
        row.items.retain(|item| seen.insert(known(item)));
        row.kind == RowKind::ForYou || row.items.len() >= MIN_BECAUSE_ITEMS
    });
}

struct Slot {
    setting: RowSetting,
    catalog: Option<Catalog>,
}

impl Core {
    /// Every row there can be, in the order of the user.
    async fn slots(&self) -> Result<Vec<Slot>> {
        let ours = [
            (CONTINUE, RowKind::Continue),
            (NEW_EPISODES, RowKind::NewEpisodes),
            (PICK, RowKind::PickTitles),
            (FOR_YOU, RowKind::ForYou),
            (BECAUSE[0], RowKind::Because),
            (LIBRARY, RowKind::Library),
            (TRENDING, RowKind::Trending),
            (BECAUSE[1], RowKind::Because),
            (BECAUSE[2], RowKind::Because),
        ];
        let slot = |id: String, kind, name, catalog: Option<Catalog>| Slot {
            setting: RowSetting {
                catalog: catalog.as_ref().map(|c| CatalogRef {
                    addon_id: c.addon_id.clone(),
                    addon_name: c.addon_name.clone(),
                    r#type: c.r#type.clone(),
                    id: c.id.clone(),
                }),
                renamed: false,
                id,
                kind,
                name,
                hidden: false,
            },
            catalog,
        };
        let mut slots: Vec<Slot> = ours
            .into_iter()
            .map(|(id, kind)| slot(id.to_owned(), kind, None, None))
            .collect();
        let mut catalogs = self.catalogs().await?;
        catalogs.sort_by_key(Catalog::usual_place);
        for catalog in catalogs {
            // Only good for searching, or useless without choosing a filter first.
            if catalog.only_search
                || catalog.r#type == SPORT
                || catalog
                    .filters
                    .iter()
                    .any(|f| f.required && f.options.is_empty())
            {
                continue;
            }
            let id = format!(
                "catalog:{}:{}:{}",
                catalog.addon_id, catalog.r#type, catalog.id
            );
            let name = Some(catalog.name.clone());
            slots.push(slot(id, RowKind::Catalog, name, Some(catalog)));
        }
        let changed: Vec<(String, Option<i64>, bool, Option<String>)> =
            sqlx::query_as("SELECT id, position, hidden, name FROM home_rows WHERE profile_id = 1")
                .fetch_all(self.db.reader())
                .await?;
        let mut positions = HashMap::new();
        for (id, position, hidden, name) in changed {
            if let Some(slot) = slots.iter_mut().find(|s| s.setting.id == id) {
                slot.setting.hidden = hidden;
                slot.setting.renamed = name.is_some();
                slot.setting.name = name.or(slot.setting.name.take());
                positions.extend(position.map(|position| (id, position)));
            }
        }
        // A row never seen before goes to the end.
        slots.sort_by_key(|s| positions.get(&s.setting.id).copied().unwrap_or(i64::MAX));
        Ok(slots)
    }

    pub async fn home_rows(&self) -> Result<Vec<RowSetting>> {
        Ok(self.slots().await?.into_iter().map(|s| s.setting).collect())
    }

    pub async fn change_home_rows(&self, changes: &[RowChange]) -> Result<Vec<RowSetting>> {
        let mut slots = self.slots().await?;
        let mut names: HashMap<&str, Option<&str>> = HashMap::new();
        for change in changes {
            let at = slots.iter().position(|s| s.setting.id == change.id);
            let at = at.ok_or_else(|| Error::not_found(&format!("the row {}", change.id)))?;
            if let Some(hidden) = change.hidden {
                slots[at].setting.hidden = hidden;
            }
            if let Some(name) = change.name.as_deref().map(str::trim) {
                if name.chars().count() > MAX_NAME_LEN {
                    return Err(Error::invalid(format!(
                        "a name has {MAX_NAME_LEN} characters at most"
                    )));
                }
                names.insert(&change.id, Some(name).filter(|name| !name.is_empty()));
            }
            if let Some(to) = change.position {
                let slot = slots.remove(at);
                slots.insert(to.min(slots.len()), slot);
            }
        }
        let mut tx = self.db.writer().begin().await?;
        for (position, slot) in slots.iter().enumerate() {
            let id = &*slot.setting.id;
            sqlx::query(
                "INSERT INTO home_rows (id, position, hidden, name) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT DO UPDATE SET position = ?2, hidden = ?3,
                    name = iif(?5, ?4, name)",
            )
            .bind(id)
            .bind(position as i64)
            .bind(slot.setting.hidden)
            .bind(names.get(id).copied().flatten())
            .bind(names.contains_key(id))
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        self.home_changed();
        self.home_rows().await
    }

    /// The home page, made again only when something on it changed.
    pub async fn home(&self) -> Result<Arc<HomePage>> {
        let version = (self.events.all.now(), self.beats.now());
        if let Some(page) = self.memory.home.get(version) {
            return Ok(page);
        }
        let (home, complete) = self.make_home().await?;
        let json = Bytes::from(serde_json::to_vec(&home)?);
        // Time passes too: episodes come out, and what was broken may work again.
        let age = if complete { KEPT } else { KEPT_INCOMPLETE };
        let page = HomePage { home, json };
        Ok(self.memory.home.keep(version, age, page))
    }

    /// And whether every row answered.
    async fn make_home(&self) -> Result<(Home, bool)> {
        let now = now_ms();
        let slots = self.slots().await?;
        let until = Instant::now() + WAIT;
        let favourites = self.favourites(now).await?;
        let shown = slots.into_iter().filter(|s| !s.setting.hidden);
        let rows = shown.take(MAX_ROWS).map(|slot| {
            // On its own task: a row that is late goes on, and is ready the next time.
            let (core, favourites) = (self.clone(), favourites.clone());
            let row = tokio::spawn(async move {
                let row = core.row(slot, &favourites).await;
                if Instant::now() > until && row.as_ref().is_ok_and(Option::is_some) {
                    core.home_changed();
                }
                row
            });
            async move {
                match timeout_at(until, row).await {
                    Ok(Ok(Ok(row))) => (row, true),
                    Ok(Ok(Err(error))) => {
                        tracing::info!(code = ?error.code, "row left out");
                        (None, false)
                    }
                    _ => (None, false),
                }
            }
        });
        let rows = futures::future::join_all(rows).await;
        let complete = rows.iter().all(|(_, answered)| *answered);
        let mut rows = rows.into_iter().filter_map(|(row, _)| row).collect();
        once(&mut rows);
        Ok((Home { rows }, complete))
    }

    fn home_changed(&self) {
        self.events.send(Event::ContentUpdated {
            path: "/v1/home".to_owned(),
        });
    }

    async fn row(&self, slot: Slot, favourites: &[Favourite]) -> Result<Option<Row>> {
        let mut because = None;
        let id = slot.setting.id.clone();
        let items: BoxFuture<'_, Result<Vec<Item>>> = match slot.setting.kind {
            RowKind::Continue => self.continue_items().boxed(),
            RowKind::NewEpisodes => self.new_episode_items().boxed(),
            RowKind::PickTitles => async {
                let liked = favourites.iter().filter(|f| f.weight > 0.0);
                if liked.count() >= ENOUGH_FAVOURITES {
                    return Ok(Vec::new());
                }
                let titles = self.to_pick().await?;
                Ok(titles.into_iter().map(Item::from).collect())
            }
            .boxed(),
            RowKind::ForYou => async {
                let list = self.suggestions().await?.into_iter();
                let item = |s: Suggestion| Item {
                    title: s.title,
                    action: None,
                    reason: Some(s.reason),
                };
                Ok(list.take(ROW_ITEMS).map(item).collect())
            }
            .boxed(),
            RowKind::Because => {
                let place = BECAUSE.iter().position(|b| *b == id).unwrap_or(0);
                let liked = favourites.iter().filter(|f| f.weight >= MIN_BECAUSE);
                let Some(favourite) = liked.clone().nth(place) else {
                    return Ok(None);
                };
                because = self.known_title(&favourite.kind, &favourite.id).await?;
                if because.is_none() {
                    return Ok(None);
                }
                async {
                    let titles = self.similar(&favourite.kind, &favourite.id, true).await?;
                    if titles.len() < MIN_BECAUSE_ITEMS {
                        return Ok(Vec::new());
                    }
                    Ok(titles.into_iter().map(Item::from).collect())
                }
                .boxed()
            }
            RowKind::Library => async {
                let page = self.library(None, None, Some(ROW_ITEMS as i64)).await?;
                Ok(page.items.into_iter().map(|i| i.title.into()).collect())
            }
            .boxed(),
            RowKind::Trending => async {
                let (movies, series) =
                    futures::join!(self.tmdb_trending("movie"), self.tmdb_trending("series"));
                let (movies, series) = (movies?.into_iter(), series?.into_iter());
                let mixed = movies
                    .zip(series)
                    .flat_map(|(movie, series)| [movie, series]);
                let playable = mixed.map(|d| d.title).filter(|t| t.id.starts_with("tt"));
                let mut titles: Vec<Title> = playable.collect();
                if titles.is_empty() {
                    titles = self.trending_of_addons().await?;
                }
                Ok(titles.into_iter().map(Item::from).collect())
            }
            .boxed(),
            RowKind::Catalog => {
                let Some(catalog) = &slot.catalog else {
                    return Ok(None);
                };
                async move {
                    let browse = Browse {
                        limit: Some(ROW_ITEMS),
                        ..Browse::default()
                    };
                    let (addon, kind) = (&catalog.addon_id, &catalog.r#type);
                    let page = self.browse(addon, kind, &catalog.id, &browse).await?;
                    Ok(page.items.into_iter().map(Item::from).collect())
                }
                .boxed()
            }
        };
        let mut items = items.await?;
        items.truncate(ROW_ITEMS);
        if items.is_empty() {
            return Ok(None);
        }
        Ok(Some(Row {
            id: slot.setting.id,
            kind: slot.setting.kind,
            name: slot.setting.name,
            renamed: slot.setting.renamed,
            because,
            catalog: slot.setting.catalog,
            items,
        }))
    }

    /// Without a TMDB account: what the addons say everyone watches, a movie then a series.
    async fn trending_of_addons(&self) -> Result<Vec<Title>> {
        let catalogs = self.catalogs().await?;
        let of = async |kind: &str| -> Result<Vec<Title>> {
            let trending = |c: &&Catalog| {
                c.r#type == kind && !c.only_search && c.name.to_lowercase().contains("trending")
            };
            let Some(catalog) = catalogs.iter().find(trending) else {
                return Ok(Vec::new());
            };
            let week = |f: &crate::catalog::content::Filter| f.options.iter().any(|o| o == "Week");
            let browse = Browse {
                genre: catalog.filters.iter().any(week).then(|| "Week".to_owned()),
                limit: Some(ROW_ITEMS),
                ..Browse::default()
            };
            let page = self.browse(&catalog.addon_id, kind, &catalog.id, &browse);
            Ok(page.await?.items)
        };
        let (movies, series) = futures::join!(of("movie"), of("series"));
        let (movies, series) = (movies?, series?);
        Ok(movies
            .into_iter()
            .zip(series)
            .flat_map(|(movie, series)| [movie, series])
            .collect())
    }

    async fn continue_items(&self) -> Result<Vec<Item>> {
        let list = self.continue_watching(Some(ROW_ITEMS)).await?;
        let item = |c: crate::watching::lists::Continue| Item {
            title: c.title,
            action: Some(c.action),
            reason: None,
        };
        Ok(list.into_iter().map(item).collect())
    }

    /// The last episodes first. Several of one series take one place: the first not watched.
    async fn new_episode_items(&self) -> Result<Vec<Item>> {
        let now = now_ms();
        let mut series = self.followed().await?;
        series.sort_by_key(|series| std::cmp::Reverse(series.last_at));
        series.truncate(MAX_SERIES);
        let releases = self.releases(series, now - NEW_FOR, now).await?;
        let mut items: Vec<(i64, Item)> = Vec::new();
        for release in releases {
            let Episode { season, .. } = release.episode;
            if release.watched || season == Some(0) {
                continue;
            }
            let at = release.episode.released_at.unwrap_or(0);
            let title = &release.title;
            let known = items
                .iter_mut()
                .find(|(_, i)| i.title.id == title.id && i.title.r#type == title.r#type);
            match known {
                Some((latest, _)) => *latest = at.max(*latest),
                None => {
                    let action = Action::play(&release.episode, ActionKind::Next);
                    items.push((
                        at,
                        Item {
                            title: release.title,
                            action: Some(action),
                            reason: None,
                        },
                    ));
                }
            }
        }
        items.sort_by_key(|(at, _)| std::cmp::Reverse(*at));
        Ok(items.into_iter().map(|(_, item)| item).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(kind: RowKind, ids: &[usize]) -> Row {
        let title = |id: &usize| -> Title {
            let id = format!("tt{id}");
            serde_json::from_value(serde_json::json!({
                "type": "movie", "id": id, "name": id, "poster_shape": "poster", "genres": [],
            }))
            .unwrap()
        };
        Row {
            id: String::new(),
            kind,
            name: None,
            renamed: false,
            because: None,
            catalog: None,
            items: ids.iter().map(title).map(Item::from).collect(),
        }
    }

    #[test]
    fn a_title_is_suggested_once() {
        let mut rows = vec![
            row(RowKind::Continue, &[1, 2]),
            row(RowKind::ForYou, &[3, 4]),
            row(RowKind::Because, &[3, 5, 6, 7, 8, 9]),
            row(RowKind::Because, &[4, 5, 6, 7, 8, 9]),
            row(RowKind::Catalog, &[1, 3, 5]),
        ];
        once(&mut rows);
        let left: Vec<_> = rows.iter().map(|row| (row.kind, row.items.len())).collect();
        assert_eq!(
            left,
            [
                (RowKind::Continue, 2),
                (RowKind::ForYou, 2),
                (RowKind::Because, 5),
                (RowKind::Catalog, 3)
            ]
        );
    }

    #[test]
    fn what_everyone_watches_comes_before_one_genre() {
        let place = |kind: &str, name: &str| {
            Catalog {
                addon_id: String::new(),
                addon_name: String::new(),
                r#type: kind.to_owned(),
                id: String::new(),
                name: name.to_owned(),
                searchable: false,
                only_search: false,
                filters: vec![crate::catalog::content::Filter {
                    name: "genre".to_owned(),
                    required: false,
                    options: vec!["Action".to_owned(), "Crime".to_owned()],
                }],
            }
            .usual_place()
        };
        let order = [
            place("movie", "Trending Movies"),
            place("series", "Popular"),
            place("anime", "Kitsu Trending"),
            place("movie", "Latest Movies"),
            place("movie", "Netflix Movies"),
            place("series", "Featured"),
            place("movie", "Crime Movies"),
        ];
        assert!(order.is_sorted(), "{order:?}");
    }
}
