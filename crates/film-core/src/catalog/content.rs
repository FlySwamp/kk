//! Catalogs, search and title pages, in our own shape: the types of stremio-core never reach the
//! contract.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use futures::FutureExt;
use serde::{Deserialize, Serialize};
use stremio_core::types::addon::{ExtraValue, ManifestCatalog, ResourcePath, ResourceResponse};
use stremio_core::types::resource::{
    Link, MetaItem, MetaItemPreview, PosterShape, StreamSource, Video,
};
use url::Url;
use utoipa::ToSchema;

use crate::catalog::addons::Installed;
use crate::error::{Code, Error, Result};
use crate::network::gather::{first_good, gather};
use crate::network::stremio::fact;
use crate::services::tmdb::Person;
use crate::storage::cache::{DAY, HOUR, Keep, cache_key};
use crate::{Core, now_ms};

const CATALOG: Keep = Keep {
    fresh: HOUR,
    stale: 30 * DAY,
};
/// Has its own place in an interface: not on the home page, nor among movies.
pub const SPORT: &str = "sport";
/// Matches start and end.
const LIVE: Keep = Keep {
    fresh: HOUR / 60,
    stale: HOUR / 6,
};
const SEARCH: Keep = Keep {
    fresh: HOUR,
    stale: DAY,
};
const META: Keep = Keep {
    fresh: 6 * HOUR,
    stale: 90 * DAY,
};
/// A better placed addon has this long before the next one is asked too.
const PATIENCE: Duration = Duration::from_millis(1500);
const SEARCH_GRACE: Duration = Duration::from_millis(2500);
const SEARCH_MAX: Duration = Duration::from_secs(10);
const DEFAULT_PAGE: usize = 100;
const MAX_PAGE: usize = 200;
/// Of one answer: well-behaved addons send 100.
const MAX_ITEMS: usize = 2000;
const MAX_QUERY_LEN: usize = 200;

/// A title as shown in a list.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct Title {
    /// `movie`, `series`, and any other type an addon invents.
    pub r#type: String,
    pub id: String,
    pub name: String,
    /// About 500 pixels wide when its server has several sizes: right for a row.
    pub poster: Option<String>,
    /// About 780 pixels wide, for a page or a large screen. Absent when there is no larger one.
    #[serde(default)]
    pub poster_large: Option<String>,
    /// Width to height of the poster: `poster` (2:3), `landscape` (16:9) or `square`.
    pub poster_shape: Shape,
    /// About 1920 pixels wide when its server has several sizes.
    pub background: Option<String>,
    /// For a 4K screen, about 1 MB. Absent when there is no larger one.
    #[serde(default)]
    pub background_large: Option<String>,
    /// 480 to 780 pixels wide: for a card, or to show at once while the large one comes.
    #[serde(default)]
    pub background_small: Option<String>,
    /// The name of the title as a picture. When it does not load, show the name.
    pub logo: Option<String>,
    pub description: Option<String>,
    /// As written by the addon: `2010`, `2008-2013`, `2024-`.
    pub release_info: Option<String>,
    pub released_at: Option<i64>,
    pub runtime_ms: Option<u64>,
    /// IMDb rating, out of 10.
    pub rating: Option<f32>,
    pub genres: Vec<String>,
    /// How many seasons are out, when a list knows it: for an anime.
    #[serde(default)]
    pub season_count: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum Shape {
    Poster,
    Landscape,
    Square,
}

/// The page of a title.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct Meta {
    #[serde(flatten)]
    pub title: Title,
    pub cast: Vec<String>,
    pub directors: Vec<String>,
    pub writers: Vec<String>,
    /// YouTube ids.
    pub trailers: Vec<String>,
    /// In order, specials (season 0) last.
    pub seasons: Vec<Season>,
    /// In the same order. Empty for a movie.
    pub episodes: Vec<Episode>,
    /// As written by the addon: `Won 16 Primetime Emmys. 172 wins & 269 nominations total`.
    #[serde(default)]
    pub awards: Option<String>,
    #[serde(default)]
    pub country: Option<String>,
    /// No more episodes will come. Absent when unknown, and for a movie.
    #[serde(default)]
    pub ended: Option<bool>,
    #[serde(default)]
    pub tmdb_id: Option<u32>,
    /// What to play when there are no episodes.
    pub default_video_id: String,
    pub live: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Season {
    pub number: u32,
    pub episode_count: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct Episode {
    /// To give to `/streams` and `/play`.
    pub video_id: String,
    pub season: Option<u32>,
    pub episode: Option<u32>,
    pub name: String,
    pub overview: Option<String>,
    pub thumbnail: Option<String>,
    pub released_at: Option<i64>,
    /// Out of 10.
    #[serde(default)]
    pub rating: Option<f32>,
}

/// What completes a title page. Asked apart, so that the page itself never waits for it.
#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
pub struct More {
    pub imdb_id: Option<String>,
    pub tmdb_id: Option<u32>,
    pub original_language: Option<String>,
    pub certification: Option<String>,
    pub keywords: Vec<String>,
    pub cast: Vec<Person>,
    pub directors: Vec<String>,
    pub similar: Vec<Title>,
    /// The data comes from TMDB, whose terms ask to say so.
    pub from_tmdb: bool,
}

/// Something to browse.
#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
pub struct Catalog {
    pub addon_id: String,
    pub addon_name: String,
    pub r#type: String,
    pub id: String,
    pub name: String,
    /// Accepts `search`.
    pub searchable: bool,
    /// Cannot be opened without `search`.
    pub only_search: bool,
    pub filters: Vec<Filter>,
}

#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
pub struct Filter {
    /// The name of the query parameter, such as `genre`.
    pub name: String,
    pub required: bool,
    pub options: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
pub struct Page {
    pub items: Vec<Title>,
    /// To send back as `cursor` for the next page. Absent at the end.
    pub next_cursor: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
pub struct SearchResults {
    /// Best first, without duplicates.
    pub items: Vec<Title>,
    /// Addons that could not answer.
    pub problems: Vec<AddonProblem>,
}

#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
pub struct AddonProblem {
    pub addon_id: String,
    pub code: Code,
}

#[derive(Debug, Default, Clone)]
pub struct Browse {
    pub search: Option<String>,
    pub genre: Option<String>,
    pub cursor: Option<String>,
    pub limit: Option<usize>,
}

impl Core {
    pub async fn catalogs(&self) -> Result<Vec<Catalog>> {
        let mut catalogs = Vec::new();
        for addon in self.installed().await?.iter() {
            if addon.enabled && addon.link.is_some() {
                let described = addon.manifest.catalogs.iter().map(|c| describe(addon, c));
                catalogs.extend(described);
            }
        }
        Ok(catalogs)
    }

    pub async fn browse(&self, addon: &str, kind: &str, id: &str, browse: &Browse) -> Result<Page> {
        let installed = self.installed().await?;
        let addon = installed
            .iter()
            .find(|a| a.id == addon && a.enabled)
            .ok_or_else(|| Error::not_found("addon"))?;
        let catalog = addon
            .manifest
            .find_catalog(&id.to_owned(), &kind.to_owned())
            .ok_or_else(|| Error::not_found("catalog"))?;
        let (skip, offset) = parse_cursor(browse.cursor.as_deref())?;
        let mut extra = catalog
            .default_required_extra()
            .filter(|_| browse.search.is_none())
            .unwrap_or_default();
        for (name, value) in [("search", &browse.search), ("genre", &browse.genre)] {
            if let Some(value) = value {
                extra.retain(|e| e.name != name);
                extra.push(extra_value(name, value));
            }
        }
        let first = self.catalog_page(addon, kind, id, extra.clone());
        let page = match skip {
            0 => first.await?,
            _ => {
                let mut next = extra.clone();
                next.push(extra_value("skip", &skip.to_string()));
                let page = self.catalog_page(addon, kind, id, next).await?;
                // Some addons ignore `skip` and send the first page for ever.
                if !page.is_empty() && page.first() == first.await?.first() {
                    Arc::default()
                } else {
                    page
                }
            }
        };
        let limit = browse.limit.unwrap_or(DEFAULT_PAGE).clamp(1, MAX_PAGE);
        let rest = page.get(offset..).unwrap_or_default();
        let families = self.families(rest).await;
        let families = families.as_deref();
        let count = families.map_or(limit.min(rest.len()), |list| list.count_whole(rest, limit));
        let end = offset.min(page.len()) + count;
        let next_cursor = if end < page.len() {
            Some(format!("{skip}.{end}"))
        } else if !page.is_empty() && catalog.any_extra_names_supported(["skip"]) {
            Some(format!("{}.0", skip + page.len()))
        } else {
            None
        };
        let items = page.get(offset..end).unwrap_or_default().to_vec();
        Ok(Page {
            items: self.gather_anime(families, items).await,
            next_cursor,
        })
    }

    async fn catalog_page(
        &self,
        addon: &Installed,
        kind: &str,
        id: &str,
        extra: Vec<ExtraValue>,
    ) -> Result<Arc<Vec<Title>>> {
        let path = ResourcePath::with_extra("catalog", kind, id, &extra);
        if !addon.manifest.is_resource_supported(&path) {
            return Err(Error::invalid("this catalog does not accept these filters"));
        }
        let words: Vec<_> = extra
            .iter()
            .map(|e| format!("{}={}", e.name, e.value))
            .collect();
        let key = format!("catalog|{}|{kind}|{id}|{}", addon.id, words.join("&"));
        let keep = if extra.iter().any(|e| e.name == "search") {
            SEARCH
        } else if matches!(kind, SPORT | "tv" | "channel" | "events") {
            LIVE
        } else {
            CATALOG
        };
        let route = format!("/v1/catalogs/{}/{kind}/{id}", addon.id);
        let addon = addon.clone();
        self.cached(&key, keep, &route, async move |core| {
            match core.ask(&addon, &path).await? {
                ResourceResponse::Metas { metas } => {
                    Ok(metas.into_iter().take(MAX_ITEMS).map(Title::from).collect())
                }
                ResourceResponse::MetasDetailed { metas_detailed } => Ok(metas_detailed
                    .into_iter()
                    .take(MAX_ITEMS)
                    .map(|m| Title::from(m.preview))
                    .collect()),
                _ => Err(unexpected()),
            }
        })
        .await
    }

    /// Searches every catalog that can be searched.
    pub async fn search(&self, query: &str, kind: Option<&str>) -> Result<SearchResults> {
        let query = query.trim();
        if query.is_empty() || query.len() > MAX_QUERY_LEN {
            return Err(Error::invalid(format!(
                "q must have 1 to {MAX_QUERY_LEN} characters"
            )));
        }
        let installed = self.installed().await?;
        let mut asked = Vec::new();
        let mut requests = Vec::new();
        for addon in installed.iter().filter(|a| a.enabled && a.link.is_some()) {
            for catalog in &addon.manifest.catalogs {
                let extra = vec![extra_value("search", query)];
                let wanted = kind.map_or(catalog.r#type != SPORT, |k| k == catalog.r#type);
                if catalog.is_extra_supported(&extra) && wanted {
                    asked.push(addon);
                    requests.push(
                        self.catalog_page(addon, &catalog.r#type, &catalog.id, extra)
                            .boxed(),
                    );
                }
            }
        }
        let mut lists = Vec::new();
        let mut problems: Vec<AddonProblem> = Vec::new();
        for (addon, result) in asked
            .iter()
            .zip(gather(requests, SEARCH_GRACE, SEARCH_MAX).await)
        {
            match result {
                Ok(list) => lists.push(list),
                Err(error) if error.code == Code::NotFound => {}
                Err(error) if problems.iter().all(|p| p.addon_id != addon.id) => {
                    problems.push(AddonProblem {
                        addon_id: addon.id.clone(),
                        code: error.code,
                    });
                }
                Err(_) => {}
            }
        }
        let items = merge(lists, query);
        let families = self.families(&items).await;
        Ok(SearchResults {
            items: self.gather_anime(families.as_deref(), items).await,
            problems,
        })
    }

    pub async fn meta(&self, kind: &str, id: &str) -> Result<Arc<Meta>> {
        let path = ResourcePath::without_extra("meta", kind, id);
        let addons = self.addons_for(&path).await?;
        let requests = addons.into_iter().map(|addon| {
            let key = format!("meta|{}|{kind}|{id}", addon.id);
            let route = format!("/v1/meta/{kind}/{id}");
            let path = path.clone();
            async move {
                self.cached(&key, META, &route, async move |core| {
                    match core.ask(&addon, &path).await? {
                        ResourceResponse::Meta { meta } => Ok(Meta::from(meta)),
                        _ => Err(unexpected()),
                    }
                })
                .await
            }
            .boxed()
        });
        let requests: Vec<_> = requests.collect();
        first_good(requests, PATIENCE)
            .await
            .unwrap_or_else(|| Err(Error::not_found("title")))
    }

    /// The page as it was last read, without asking anybody, and whether it is still fresh.
    pub(crate) async fn page_at_hand(&self, kind: &str, id: &str) -> Option<(Arc<Meta>, bool)> {
        let path = ResourcePath::without_extra("meta", kind, id);
        for addon in self.addons_for(&path).await.ok()? {
            let key = cache_key(&format!("meta|{}|{kind}|{id}", addon.id));
            if let Some((page, fresh_until)) = self.kept(&key).await {
                return Some((page, fresh_until > now_ms()));
            }
        }
        None
    }

    /// From TMDB when it can, from the addons otherwise.
    pub async fn more(&self, kind: &str, id: &str) -> Result<More> {
        let imdb = |id: &str| id.starts_with("tt").then(|| id.to_owned());
        match self.tmdb_details(kind, id).await {
            Ok(Some(details)) => {
                let similar = self.tmdb_list(kind, &details.related).await;
                return Ok(More {
                    imdb_id: imdb(&details.title.id),
                    tmdb_id: Some(details.tmdb_id),
                    original_language: details.original_language,
                    certification: details.certification,
                    keywords: details.keywords,
                    cast: details.cast,
                    directors: details.directors,
                    similar: similar.into_iter().map(|d| d.title).collect(),
                    from_tmdb: true,
                });
            }
            Ok(None) => {}
            Err(error) => tracing::debug!(code = ?error.code, "no details from TMDB"),
        }
        let meta = self.meta(kind, id).await?;
        let person = |name| Person {
            name,
            character: None,
            photo: None,
        };
        Ok(More {
            imdb_id: imdb(id),
            tmdb_id: None,
            original_language: None,
            certification: None,
            keywords: Vec::new(),
            cast: meta.cast.iter().cloned().map(person).collect(),
            directors: meta.directors.clone(),
            similar: self.similar(kind, id, false).await?,
            from_tmdb: false,
        })
    }
}

fn unexpected() -> Error {
    Error::new(Code::UpstreamInvalid, "the addon answered something else")
}

fn extra_value(name: &str, value: &str) -> ExtraValue {
    ExtraValue {
        name: name.to_owned(),
        value: value.to_owned(),
    }
}

/// `<items skipped by the addon>.<items of that page already given>`
fn parse_cursor(cursor: Option<&str>) -> Result<(usize, usize)> {
    let Some(cursor) = cursor else {
        return Ok((0, 0));
    };
    cursor
        .split_once('.')
        .and_then(|(skip, offset)| Some((skip.parse().ok()?, offset.parse().ok()?)))
        .ok_or_else(|| Error::invalid("cursor is not one we gave"))
}

/// Exact names first, then names that start with the query, then the order of the catalogs: the
/// first result of each, then the second of each...
fn merge(lists: Vec<Arc<Vec<Title>>>, query: &str) -> Vec<Title> {
    let query = query.to_lowercase();
    let mut ranked: Vec<(u8, usize, Title)> = lists
        .into_iter()
        .flat_map(|list| Arc::unwrap_or_clone(list).into_iter().enumerate())
        .map(|(rank, title)| {
            let name = title.name.to_lowercase();
            let class = match name {
                _ if name == query => 0,
                _ if name.starts_with(&query) => 1,
                _ => 2,
            };
            (class, rank, title)
        })
        .collect();
    ranked.sort_by_key(|(class, rank, _)| (*class, *rank));
    let mut seen = HashSet::new();
    ranked
        .into_iter()
        .map(|(_, _, title)| title)
        .filter(|title| seen.insert((title.r#type.clone(), title.id.clone())))
        .collect()
}

fn describe(addon: &Installed, catalog: &ManifestCatalog) -> Catalog {
    let filters = catalog
        .extra
        .iter()
        .filter(|e| e.name != "skip" && e.name != "search")
        .map(|e| Filter {
            name: e.name.clone(),
            required: e.is_required,
            options: e.options.clone(),
        })
        .collect();
    Catalog {
        addon_id: addon.id.clone(),
        addon_name: addon.manifest.name.clone(),
        r#type: catalog.r#type.clone(),
        id: catalog.id.clone(),
        name: catalog.name.clone().unwrap_or_else(|| catalog.id.clone()),
        searchable: catalog.any_extra_names_supported(["search"]),
        only_search: catalog.extra_name_required("search"),
        filters,
    }
}

impl From<MetaItemPreview> for Title {
    fn from(item: MetaItemPreview) -> Self {
        let genres = in_our_words(named(&item.links, &["genres", "genre"]));
        let rating = named(&item.links, &["imdb"])
            .first()
            .and_then(|rating| rating.trim().parse().ok())
            // 0 means that nobody voted.
            .filter(|rating| *rating > 0.0);
        let [poster, background, logo] =
            [item.poster, item.background, item.logo].map(|url| url.filter(is_real));
        let other = |url: &Option<Url>, wanted| picture(url.as_ref()?, wanted);
        let best = |url: Option<Url>, wanted| other(&url, wanted).or(url.map(String::from));
        Self {
            r#type: item.r#type,
            id: item.id,
            name: item.name,
            poster_large: other(&poster, Use::PosterLarge),
            poster: best(poster, Use::Poster),
            poster_shape: match item.poster_shape {
                PosterShape::Square => Shape::Square,
                PosterShape::Landscape => Shape::Landscape,
                PosterShape::Poster => Shape::Poster,
            },
            background_large: other(&background, Use::BackgroundLarge),
            background_small: other(&background, Use::BackgroundSmall),
            background: best(background, Use::Background),
            logo: best(logo, Use::Logo),
            description: item.description,
            release_info: item.release_info,
            released_at: item.released.map(|date| date.timestamp_millis()),
            runtime_ms: item.runtime.as_deref().and_then(parse_runtime),
            rating,
            genres,
            season_count: None,
        }
    }
}

impl From<MetaItem> for Meta {
    fn from(item: MetaItem) -> Self {
        let hints = &item.preview.behavior_hints;
        let live = item.is_live();
        let default_video_id = hints
            .default_video_id
            .clone()
            .unwrap_or_else(|| item.preview.id.clone());
        let trailers = item
            .preview
            .trailer_streams
            .iter()
            .filter_map(|stream| match &stream.source {
                StreamSource::YouTube { yt_id } => Some(yt_id.clone()),
                _ => None,
            })
            .collect();
        let links = &item.preview.links;
        let mut episodes: Vec<Episode> = item.videos.iter().map(Episode::from).collect();
        let numbered = |e: &Episode| e.season.is_some() || e.episode.is_some();
        if matches!(&*item.preview.r#type, "series" | "anime") && !episodes.iter().any(numbered) {
            // An addon that gives no number: one season, in the order of the dates.
            episodes.sort_by_key(|e| e.released_at);
            for (n, episode) in (1..).zip(&mut episodes) {
                (episode.season, episode.episode) = (Some(1), Some(n));
            }
        }
        let facts: HashMap<&str, &str> = links.iter().filter_map(fact).collect();
        let text = |name: &str| facts.get(name).map(|text| (*text).to_owned());
        for episode in &mut episodes {
            let rating = facts.get(&*format!("rating:{}", episode.video_id));
            // 0 means that nobody voted.
            episode.rating = rating.and_then(|r| r.parse().ok()).filter(|r| *r > 0.0);
        }
        let ended = facts.get("status").and_then(|status| match *status {
            "Ended" | "Canceled" | "Cancelled" => Some(true),
            "Continuing" | "Running" | "Returning Series" | "In Production" => Some(false),
            _ => None,
        });
        let mut seasons: Vec<Season> = Vec::new();
        for number in episodes.iter().filter_map(|e| e.season) {
            match seasons.iter_mut().find(|s| s.number == number) {
                Some(season) => season.episode_count += 1,
                None => seasons.push(Season {
                    number,
                    episode_count: 1,
                }),
            }
        }
        Self {
            cast: named(links, &["cast", "actor", "actors"]),
            directors: named(links, &["directors", "director"]),
            writers: named(links, &["writers", "writer"]),
            trailers,
            awards: text("awards"),
            country: text("country"),
            ended,
            tmdb_id: facts.get("moviedb_id").and_then(|id| id.parse().ok()),
            seasons,
            episodes,
            default_video_id,
            live,
            title: item.preview.into(),
        }
    }
}

impl From<&Video> for Episode {
    fn from(video: &Video) -> Self {
        let series = video.series_info.as_ref();
        Self {
            video_id: video.id.clone(),
            season: series.map(|s| s.season),
            episode: series.map(|s| s.episode),
            name: video.title.clone(),
            overview: video.overview.clone(),
            thumbnail: video
                .thumbnail
                .clone()
                .filter(|url| Url::parse(url).is_ok()),
            released_at: video.released.map(|date| date.timestamp_millis()),
            rating: None,
        }
    }
}

/// What a picture is for.
#[derive(Clone, Copy)]
enum Use {
    /// In a row: 340 to 550 pixels wide.
    Poster,
    /// On a page: 680 to 780 pixels.
    PosterLarge,
    /// The whole screen: 1920 pixels.
    Background,
    /// The whole of a 4K screen.
    BackgroundLarge,
    /// A card: 480 to 780 pixels.
    BackgroundSmall,
    Logo,
}

/// The same picture in the right size, for the servers that nearly every addon uses. Addons ask for
/// the smallest one, blurred on a large screen, or for the original one, twenty times too heavy.
/// `None` when this server has nothing for this use.
fn picture(url: &Url, wanted: Use) -> Option<String> {
    let path = url.path();
    let resized = match url.host_str()? {
        "image.tmdb.org" => {
            let (_, file) = path.strip_prefix("/t/p/")?.split_once('/')?;
            let size = match wanted {
                Use::Poster | Use::Logo => "w500",
                Use::PosterLarge | Use::BackgroundSmall => "w780",
                Use::Background => "w1920_and_h1080_bestv2",
                Use::BackgroundLarge => "original",
            };
            // A drawing has no sizes, but the same one exists as a picture.
            format!("/t/p/{size}/{}", file.replace(".svg", ".png"))
        }
        "images.metahub.space" => {
            let mut parts = path.trim_start_matches('/').splitn(3, '/');
            let (kind, _, rest) = (parts.next()?, parts.next()?, parts.next()?);
            let size = match wanted {
                Use::Poster | Use::Background | Use::Logo => "medium",
                Use::PosterLarge => "large",
                Use::BackgroundSmall => "small",
                Use::BackgroundLarge => return None,
            };
            format!("/{kind}/{size}/{rest}")
        }
        "artworks.thetvdb.com" => {
            let (name, extension) = path.rsplit_once('.')?;
            let name = name.trim_end_matches("_t");
            match wanted {
                Use::Poster | Use::BackgroundSmall => format!("{name}_t.{extension}"),
                Use::PosterLarge | Use::Background | Use::Logo => format!("{name}.{extension}"),
                Use::BackgroundLarge => return None,
            }
        }
        "media.kitsu.app" | "media.kitsu.io" if path.contains("/poster_images/") => {
            let (folder, name) = path.rsplit_once('/')?;
            let (_, extension) = name.rsplit_once('.')?;
            format!("{folder}/large.{extension}")
        }
        _ => return None,
    };
    let mut url = url.clone();
    url.set_path(&resized);
    Some(url.into())
}

/// Some addons give a picture that says "no picture": the interface has better.
fn is_real(url: &Url) -> bool {
    let name = url.path().rsplit('/').next().unwrap_or_default();
    let name = name.to_lowercase().replace(['-', '_'], "");
    !["missingposter", "noposter", "noimage", "placeholder"]
        .iter()
        .any(|word| name.contains(word))
}

fn named(links: &[Link], categories: &[&str]) -> Vec<String> {
    let mut seen = HashSet::new();
    links
        .iter()
        .filter(|link| categories.contains(&link.category.to_lowercase().as_str()))
        .filter(|link| seen.insert(&link.name))
        .map(|link| link.name.clone())
        .collect()
}

/// The same genre has several names. Ours are the ones of the Cinemeta addon.
fn genre_words(name: &str) -> &[&str] {
    match name {
        "Action & Adventure" => &["Action", "Adventure"],
        "Science Fiction" | "SciFi" => &["Sci-Fi"],
        "Sci-Fi & Fantasy" => &["Sci-Fi", "Fantasy"],
        "War & Politics" => &["War"],
        "Sports" => &["Sport"],
        "Reality" => &["Reality-TV"],
        "Talk" | "Talk Show" => &["Talk-Show"],
        "Game Show" => &["Game-Show"],
        "Children" => &["Kids"],
        _ => &[],
    }
}

/// Each genre once.
pub(crate) fn in_our_words(names: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut genres: Vec<String> = Vec::new();
    for name in names {
        let words = match genre_words(&name) {
            [] => vec![name],
            words => words.iter().map(|word| (*word).to_owned()).collect(),
        };
        for word in words {
            if !genres.contains(&word) {
                genres.push(word);
            }
        }
    }
    genres
}

/// The genre called `offered` by an addon holds the titles of the genre `wanted`.
pub(crate) fn covers(offered: &str, wanted: &str) -> bool {
    let words = |name: &str| match genre_words(name) {
        [] => vec![name.to_lowercase()],
        words => words.iter().map(|word| word.to_lowercase()).collect(),
    };
    words(wanted)
        .iter()
        .any(|word| words(offered).contains(word))
}

/// `1h 49min`, `2h`, `109 min`, `109`.
fn parse_runtime(text: &str) -> Option<u64> {
    let mut minutes = 0;
    let mut number: Option<u64> = None;
    for part in text
        .to_lowercase()
        .split_inclusive(|c: char| !c.is_ascii_digit())
    {
        let digits = part.trim_end_matches(|c: char| !c.is_ascii_digit());
        if !digits.is_empty() {
            number = digits.parse().ok();
        }
        if part.ends_with('h') {
            minutes += number.take()? * 60;
        }
    }
    minutes += number.unwrap_or(0);
    (1..=60 * 24).contains(&minutes).then_some(minutes * 60_000)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pictures_are_asked_in_the_right_size() {
        let of = |text: &str, wanted| picture(&Url::parse(text).unwrap(), wanted);
        let tmdb = "https://image.tmdb.org/t/p/";
        let metahub = "https://images.metahub.space/";
        let tvdb = "https://artworks.thetvdb.com/banners/v4/series/1/";
        let kitsu = "https://media.kitsu.app/anime/poster_images/7442/";
        for (server, given, wanted, expected) in [
            (
                tmdb,
                "w600_and_h900_bestv2/a.jpg",
                Use::Poster,
                "w500/a.jpg",
            ),
            (tmdb, "original/a.jpg", Use::PosterLarge, "w780/a.jpg"),
            (
                tmdb,
                "original/a.jpg",
                Use::Background,
                "w1920_and_h1080_bestv2/a.jpg",
            ),
            (tmdb, "w1280/a.jpg", Use::BackgroundLarge, "original/a.jpg"),
            (tmdb, "original/a.svg", Use::Logo, "w500/a.png"),
            (
                metahub,
                "poster/small/tt1/img",
                Use::Poster,
                "poster/medium/tt1/img",
            ),
            (
                metahub,
                "poster/small/tt1/img",
                Use::PosterLarge,
                "poster/large/tt1/img",
            ),
            (tvdb, "posters/a.jpg", Use::Poster, "posters/a_t.jpg"),
            (tvdb, "posters/a_t.jpg", Use::Poster, "posters/a_t.jpg"),
            (tvdb, "posters/a_t.jpg", Use::PosterLarge, "posters/a.jpg"),
            (kitsu, "medium.jpg", Use::Poster, "large.jpg"),
        ] {
            let found = of(&format!("{server}{given}"), wanted);
            assert_eq!(found, Some(format!("{server}{expected}")));
        }
        // An unknown server keeps its address, with the key it may hold.
        assert_eq!(
            of("https://posters.example/KEY/small/tt1.jpg", Use::Poster),
            None
        );
        for (address, real) in [
            ("https://a.example/missing_poster.png", false),
            ("https://a.example/no-poster.jpg", false),
            ("https://a.example/The.Missing/poster.jpg", true),
        ] {
            assert_eq!(is_real(&Url::parse(address).unwrap()), real, "{address}");
        }
    }

    #[test]
    fn a_genre_has_one_name() {
        let names = [
            "Science Fiction",
            "Sci-Fi",
            "Sci-Fi & Fantasy",
            "Sports",
            "Drama",
        ];
        let found = in_our_words(names.map(str::to_owned));
        assert_eq!(found, ["Sci-Fi", "Fantasy", "Sport", "Drama"]);
        assert!(covers("Science Fiction", "Sci-Fi"));
        assert!(!covers("Drama", "Sci-Fi"));
    }

    #[test]
    fn reads_runtimes() {
        for (text, minutes) in [
            ("109 min", Some(109)),
            ("109", Some(109)),
            ("1h 49min", Some(109)),
            ("1h49", Some(109)),
            ("2h", Some(120)),
            ("2 h 5 min", Some(125)),
            ("0 min", None),
            ("", None),
            ("unknown", None),
            ("99999999999999999999 min", None),
        ] {
            assert_eq!(parse_runtime(text), minutes.map(|m| m * 60_000), "{text}");
        }
    }

    #[test]
    fn refuses_foreign_cursors() {
        assert_eq!(parse_cursor(None).unwrap(), (0, 0));
        assert_eq!(parse_cursor(Some("100.20")).unwrap(), (100, 20));
        for cursor in ["", "5", "a.b", "-1.0", "1.2.3"] {
            assert_eq!(
                parse_cursor(Some(cursor)).unwrap_err().code,
                Code::InvalidRequest
            );
        }
    }
}
