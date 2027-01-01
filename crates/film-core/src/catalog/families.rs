//! What belongs together: the seasons of an anime, that anime sites list as so many titles, and the
//! movies of a saga.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use futures::{StreamExt, stream};
use reqwest::header::{ACCEPT, HeaderValue, USER_AGENT};
use serde::{Deserialize, Serialize};
use tokio::time::{Instant, timeout};
use url::Url;

use crate::catalog::content::{Meta, Title};
use crate::error::Result;
use crate::events::Event;
use crate::network::client::Call;
use crate::storage::cache::{DAY, Keep, cache_key};
use crate::{Core, now_ms};

/// A new season is in this list before it comes out.
const ANIME: Keep = Keep {
    fresh: DAY,
    stale: 90 * DAY,
};
const SAGAS: Keep = Keep {
    fresh: 7 * DAY,
    stale: 180 * DAY,
};
const LIST: &str = "anime|list";
/// The first time, a page waits this long for the list of anime. Then it shows what the addon says.
const LIST_WAIT: Duration = Duration::from_secs(2);
/// It is several megabytes, and a slow network brings it for the next page.
const LIST_COMES: Duration = Duration::from_secs(90);
/// All the anime of a row together. Less than Home waits for a row: one that is always late would
/// have Home made again for ever.
const ROW_WAIT: Duration = Duration::from_secs(3);
const PAGE_WAIT: Duration = Duration::from_secs(5);
const AT_ONCE: usize = 10;
/// Anything shorter is an extra of the DVD.
const SHORT: u64 = 40 * 60 * 1000;
const MAX_SAGA: usize = 60;
/// Wikidata asks to know who calls.
const CALLER: HeaderValue = HeaderValue::from_static("KK (https://github.com/FlySwamp/kk)");

/// The sagas that most people know, by their number at Wikidata, which keeps them up to date.
const KNOWN: &[&str] = &[
    "Q216930",
    "Q22092344",
    "Q190214",
    "Q63405798",
    "Q1576873",
    "Q194318",
    "Q17862144",
    "Q12859908",
    "Q1210827",
    "Q106544377",
    "Q11885031",
    "Q99600913",
    "Q99601314",
    "Q1356213",
    "Q29387886",
    "Q109300883",
    "Q2316015",
    "Q61946928",
    "Q98114628",
    "Q98120630",
    "Q2081372",
    "Q943532",
    "Q74331",
    "Q652599",
    "Q2006869",
    "Q29559108",
    "Q29226413",
    "Q18636789",
    "Q26451486",
    "Q91558",
    "Q98018448",
    "Q3225260",
    "Q1078084",
    "Q98063049",
    "Q143039478",
    "Q3275141",
    "Q2073466",
    "Q868683",
    "Q3305670",
    "Q18611408",
    "Q1211909",
    "Q109311969",
    "Q111993071",
    "Q115676286",
    "Q44099631",
    "Q55696373",
    "Q18148065",
    "Q113956747",
    "Q55360232",
    "Q388659",
    "Q1145690",
    "Q223261",
    "Q16997013",
    "Q2716420",
    "Q7380709",
    "Q1587838",
    "Q4463076",
];

/// Which title an entry of an anime site is a season of.
#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct AnimeList {
    /// `kitsu:8671` to its IMDb id, and whether it is a movie.
    titles: HashMap<String, (String, bool)>,
    /// The movies of each series, by IMDb id.
    movies: BTreeMap<String, Vec<String>>,
}

/// One line of the list, as written by its authors.
#[derive(Deserialize)]
struct Entry {
    r#type: Option<String>,
    imdb_id: Option<Vec<String>>,
    kitsu_id: Option<u32>,
    mal_id: Option<u32>,
    anilist_id: Option<u32>,
    anidb_id: Option<u32>,
    tvdb_id: Option<u32>,
    season: Option<Place>,
}

#[derive(Deserialize)]
struct Place {
    tvdb: Option<i32>,
}

impl From<Vec<Entry>> for AnimeList {
    fn from(entries: Vec<Entry>) -> Self {
        let is_movie = |entry: &Entry| entry.r#type.as_deref() == Some("MOVIE");
        let imdb = |entry: &Entry| {
            let ids = entry.imdb_id.iter().flatten();
            ids.into_iter().find(|id| id.starts_with("tt")).cloned()
        };
        // Some movies are only an episode of their series at IMDb.
        let series: HashSet<String> = entries
            .iter()
            .filter(|entry| !is_movie(entry))
            .filter_map(imdb)
            .collect();
        let mut of_tvdb: HashMap<u32, String> = HashMap::new();
        for entry in entries.iter().filter(|entry| !is_movie(entry)) {
            // Season 0 holds the specials: they may have a page of their own.
            let main = entry.season.as_ref().is_none_or(|s| s.tvdb != Some(0));
            if let (true, Some(number), Some(id)) = (main, entry.tvdb_id, imdb(entry)) {
                of_tvdb.entry(number).or_insert(id);
            }
        }
        let mut list = Self::default();
        for entry in &entries {
            let Some(id) = imdb(entry) else { continue };
            let movie = is_movie(entry) && !series.contains(&id);
            for (site, number) in [
                ("kitsu", entry.kitsu_id),
                ("mal", entry.mal_id),
                ("anilist", entry.anilist_id),
                ("anidb", entry.anidb_id),
            ] {
                if let Some(number) = number {
                    list.titles
                        .insert(format!("{site}:{number}"), (id.clone(), movie));
                }
            }
            let of = entry.tvdb_id.and_then(|number| of_tvdb.get(&number));
            if let (true, Some(of)) = (movie, of) {
                let movies = list.movies.entry(of.clone()).or_default();
                if !movies.contains(&id) {
                    movies.push(id);
                }
            }
        }
        list
    }
}

impl AnimeList {
    fn has(&self, id: &str) -> bool {
        self.titles.values().any(|(known, _)| known == id)
    }

    /// The type and the id of the title it is a part of.
    fn whole<'a>(&'a self, title: &'a Title) -> (&'a str, &'a str) {
        match self.titles.get(&title.id) {
            Some((id, true)) => ("movie", id),
            Some((id, false)) => ("series", id),
            None => (&title.r#type, &title.id),
        }
    }

    /// How many of these titles make `limit` different ones, seasons of one anime counting as one.
    pub(crate) fn count_whole(&self, titles: &[Title], limit: usize) -> usize {
        let mut seen = HashSet::new();
        for (n, title) in titles.iter().enumerate() {
            let key = self.whole(title);
            if seen.len() == limit && !seen.contains(&key) {
                return n;
            }
            seen.insert(key);
        }
        titles.len()
    }
}

fn of_anime_site(id: &str) -> bool {
    let site = id.split(':').next().unwrap_or_default();
    matches!(site, "kitsu" | "mal" | "anilist" | "anidb")
}

/// Titles in the order to watch them.
#[derive(Debug, Clone, PartialEq)]
pub struct Saga {
    pub name: String,
    pub titles: Vec<Title>,
}

/// A saga in a list: its titles are read when it opens.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SagaName {
    pub name: String,
    /// IMDb ids, in the order to watch them.
    pub movies: Vec<String>,
}

/// What Wikidata groups: the type and the IMDb id of each title.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Group {
    name: Option<String>,
    titles: Vec<(String, String)>,
}

#[derive(Deserialize)]
struct Answer {
    results: Lines,
}

#[derive(Deserialize)]
struct Lines {
    bindings: Vec<HashMap<String, Cell>>,
}

#[derive(Deserialize)]
struct Cell {
    value: String,
}

/// The groups of an answer. What has no date yet is only announced: it is left out.
fn groups(answer: Answer) -> Vec<Group> {
    let mut groups: Vec<(String, Group)> = Vec::new();
    for mut line in answer.results.bindings {
        let mut take = |name: &str| line.remove(name).map(|cell| cell.value);
        let (Some(id), Some(_)) = (take("i"), take("date")) else {
            continue;
        };
        let (key, name) = (take("s").unwrap_or_default(), take("name"));
        let kind = match take("tv").as_deref() {
            Some("true") => "series",
            _ => "movie",
        };
        let place = groups.iter().position(|(known, _)| *known == key);
        let place = place.unwrap_or_else(|| {
            let titles = Vec::new();
            groups.push((key, Group { name, titles }));
            groups.len() - 1
        });
        let title = (kind.to_owned(), id);
        if !groups[place].1.titles.contains(&title) {
            groups[place].1.titles.push(title);
        }
    }
    groups.into_iter().map(|(_, group)| group).collect()
}

/// `Eon James Bond series` is for librarians.
fn short(name: &str) -> String {
    let name = name.trim_start_matches("Eon ");
    let ends = [" film series", " series", " franchise", " in film"];
    let cut = ends.iter().find_map(|end| name.strip_suffix(end));
    cut.unwrap_or(name).to_owned()
}

fn is_imdb(id: &str) -> bool {
    let digits = id.strip_prefix("tt").unwrap_or_default();
    !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())
}

impl Core {
    /// `None` when it does not come in time. It goes on coming, for the next page.
    async fn anime_list(&self) -> Option<Arc<AnimeList>> {
        let core = self.clone();
        let list = tokio::spawn(async move {
            let asked = Instant::now();
            // Every page of the interface may hold an anime.
            let list = core.cached(LIST, ANIME, "/v1/home", async move |core| {
                let mut call = Call::get(core.tuning.anime_list.clone());
                (call.limits.attempt, call.limits.total) = (LIST_COMES, LIST_COMES);
                let entries: Vec<Entry> = core.net.send(call).await?.ok()?.json()?;
                Ok(AnimeList::from(entries))
            });
            let list = list.await;
            if list.is_ok() && asked.elapsed() > LIST_WAIT {
                let path = "/v1/home".to_owned();
                core.events.send(Event::ContentUpdated { path });
            }
            list
        });
        timeout(LIST_WAIT, list).await.ok()?.ok()?.ok()
    }

    /// Whether anime sites know this title, as far as the list already here tells: playing never waits
    /// for it.
    pub(crate) async fn is_listed_anime(&self, id: &str) -> bool {
        let list = self.kept::<AnimeList>(&cache_key(LIST)).await;
        list.is_some_and(|(list, _)| list.has(id))
    }

    /// The list, when one of these titles comes from an anime site.
    pub(crate) async fn families(&self, titles: &[Title]) -> Option<Arc<AnimeList>> {
        if !titles.iter().any(|title| of_anime_site(&title.id)) {
            return None;
        }
        self.anime_list().await
    }

    /// Each season of an anime becomes the anime itself, once, with all its seasons.
    pub(crate) async fn gather_anime(
        &self,
        list: Option<&AnimeList>,
        titles: Vec<Title>,
    ) -> Vec<Title> {
        let Some(list) = list else {
            return titles;
        };
        let until = Instant::now() + ROW_WAIT;
        let mut seen = HashSet::new();
        let whole = |title: &Title| {
            let (kind, id) = list.whole(title);
            (kind.to_owned(), id.to_owned())
        };
        let kept = titles.into_iter().map(|title| (whole(&title), title));
        let kept: Vec<_> = kept.filter(|(key, _)| seen.insert(key.clone())).collect();
        let reads = kept.into_iter().map(|((kind, id), title)| async move {
            // One that another addon already gave whole only misses its number of seasons.
            if !of_anime_site(&title.id) && !(kind == "series" && list.has(&id)) {
                return title;
            }
            match self.page_until(&kind, &id, until).await {
                Some(page) if page.title.poster.is_some() => anime(&page),
                _ => title,
            }
        });
        stream::iter(reads).buffered(AT_ONCE).collect().await
    }

    /// The titles that go with this one, itself included: a trilogy, or the movies of an anime. `None`
    /// when it is alone.
    pub async fn saga(&self, kind: &str, id: &str) -> Result<Option<Saga>> {
        if !is_imdb(id) {
            return Ok(None);
        }
        if let Some(list) = self.anime_list().await {
            let own = |(of, movies): &(&String, &Vec<String>)| {
                of.as_str() == id || movies.iter().any(|movie| movie == id)
            };
            if let Some((of, movies)) = list.movies.iter().find(own) {
                let movies = movies.iter().map(|id| ("movie".to_owned(), id.clone()));
                if kind == "series" {
                    let titles = self.pages_of(movies.collect()).await;
                    let name = "Movies".to_owned();
                    return Ok((!titles.is_empty()).then_some(Saga { name, titles }));
                }
                let series = ("series".to_owned(), of.clone());
                let mut titles = self.pages_of(vec![series]).await;
                let name = titles.first().map(|title| title.name.clone());
                titles.extend(self.pages_of(movies.collect()).await);
                let name = name.unwrap_or_else(|| "Same story".to_owned());
                return Ok((titles.len() > 1).then_some(Saga { name, titles }));
            }
        }
        let wanted = id.to_owned();
        let key = format!("saga|{id}");
        let group = self.cached(&key, SAGAS, "", async move |core| core.group(&wanted).await);
        let Some(group) = group.await?.as_ref().clone() else {
            return Ok(None);
        };
        let titles = self.pages_of(group.titles).await;
        let name = group.name.as_deref().map(short);
        let name = name.or_else(|| Some(titles.first()?.name.clone()));
        Ok(name
            .filter(|_| titles.len() > 1)
            .map(|name| Saga { name, titles }))
    }

    /// The well-known sagas, to browse.
    pub async fn sagas(&self) -> Result<Arc<Vec<SagaName>>> {
        self.cached("sagas|known", SAGAS, "", async move |core| {
            let wanted: Vec<String> = KNOWN.iter().map(|id| format!("wd:{id}")).collect();
            let query = format!(
                "SELECT ?s ?name ?i (MIN(?d) AS ?date) WHERE {{ VALUES ?s {{ {} }} \
                 ?o wdt:P179 ?s; wdt:P345 ?i. FILTER(STRSTARTS(?i, \"tt\")) \
                 OPTIONAL {{ ?o wdt:P577 ?d }} \
                 OPTIONAL {{ ?s rdfs:label ?name FILTER(LANG(?name) = \"en\") }} \
                 }} GROUP BY ?s ?name ?i ORDER BY ?date",
                wanted.join(" ")
            );
            let answer = core.wikidata(&query).await?;
            // In our order, the best known first. The answer is in the order of the dates.
            let place = |line: &HashMap<String, Cell>| {
                let own = line.get("s").map_or("", |cell| cell.value.as_str());
                let number = own.rsplit('/').next().unwrap_or_default();
                KNOWN.iter().position(|id| *id == number)
            };
            let mut bindings = answer.results.bindings;
            bindings.sort_by_key(place);
            let found = groups(Answer {
                results: Lines { bindings },
            });
            let found = found.into_iter().filter_map(|group| {
                let movies: Vec<String> = group.titles.into_iter().map(|(_, id)| id).collect();
                // Without a name in English at Wikidata, for now: Die Hard.
                let name = group.name.as_deref().map(short)?;
                (movies.len() > 1).then_some(SagaName { name, movies })
            });
            Ok(found.collect())
        })
        .await
    }

    /// The pages of these titles, without the ones no addon knows and the short ones.
    pub async fn pages_of(&self, wanted: Vec<(String, String)>) -> Vec<Title> {
        let reads = wanted.into_iter().map(|(kind, id)| async move {
            let until = Instant::now() + PAGE_WAIT;
            self.page_until(&kind, &id, until).await
        });
        let pages: Vec<Option<Arc<Meta>>> = stream::iter(reads)
            .buffered(AT_ONCE)
            .collect::<Vec<_>>()
            .await;
        let mut titles: Vec<Title> = pages
            .iter()
            .flatten()
            .map(|page| page.title.clone())
            .filter(|title| title.r#type != "movie" || title.runtime_ms.is_none_or(|ms| ms > SHORT))
            .collect();
        // Stable: what has no date stays where it was.
        titles.sort_by_key(|title| title.released_at.unwrap_or(i64::MAX));
        titles
    }

    /// The smallest group this title is in, else what comes before and after it.
    async fn group(&self, id: &str) -> Result<Option<Group>> {
        // Film series, trilogies, franchises. Not lists such as "the best films of a century".
        let series = format!(
            "SELECT ?s ?name ?i ?tv (MIN(?d) AS ?date) WHERE {{ ?f wdt:P345 \"{id}\"; wdt:P179 ?s. \
             VALUES ?k {{ wd:Q24856 wd:Q13593818 wd:Q196600 wd:Q56884562 wd:Q130371093 \
             wd:Q29982285 wd:Q1443637 wd:Q2617970 wd:Q2656974 }} ?s wdt:P31 ?k. \
             FILTER NOT EXISTS {{ ?s wdt:P31 wd:Q431289 }} \
             FILTER NOT EXISTS {{ ?s wdt:P31 wd:Q13406463 }} \
             ?o wdt:P179 ?s; wdt:P345 ?i. FILTER(STRSTARTS(?i, \"tt\")) \
             OPTIONAL {{ ?o wdt:P577 ?d }} \
             OPTIONAL {{ ?s rdfs:label ?name FILTER(LANG(?name) = \"en\") }} \
             BIND(EXISTS {{ ?o wdt:P31 wd:Q5398426 }} AS ?tv) \
             }} GROUP BY ?s ?name ?i ?tv ORDER BY ?date"
        );
        let found = groups(self.wikidata(&series).await?);
        let fits = |group: &Group| (2..=MAX_SAGA).contains(&group.titles.len());
        let smallest = found.into_iter().filter(fits);
        if let Some(group) = smallest.min_by_key(|group| group.titles.len()) {
            return Ok(Some(group));
        }
        let chain = format!(
            "SELECT ?i (MIN(?d) AS ?date) WHERE {{ ?f wdt:P345 \"{id}\". \
             ?f (wdt:P155|wdt:P156|^wdt:P155|^wdt:P156)* ?o. \
             ?o wdt:P345 ?i; wdt:P31/wdt:P279* wd:Q11424. OPTIONAL {{ ?o wdt:P577 ?d }} \
             }} GROUP BY ?i ORDER BY ?date LIMIT {MAX_SAGA}"
        );
        Ok(groups(self.wikidata(&chain).await?).into_iter().find(fits))
    }

    async fn wikidata(&self, query: &str) -> Result<Answer> {
        let mut url: Url = self.tuning.wikidata.clone();
        url.query_pairs_mut().append_pair("query", query);
        let mut call = Call::get(url);
        call.limits.attempt = Duration::from_secs(15);
        call.limits.total = Duration::from_secs(30);
        call.headers.insert(USER_AGENT, CALLER);
        let json = HeaderValue::from_static("application/sparql-results+json");
        call.headers.insert(ACCEPT, json);
        self.net.send(call).await?.ok()?.json()
    }
}

/// The title of an anime, that says how many seasons are out.
fn anime(page: &Meta) -> Title {
    let now = now_ms();
    let out = |number: u32| {
        let mut episodes = page.episodes.iter().filter(|e| e.season == Some(number));
        episodes.any(|e| e.released_at.is_some_and(|at| at <= now))
    };
    let seasons = page
        .seasons
        .iter()
        .filter(|s| s.number > 0 && out(s.number));
    let count = seasons.count() as u32;
    Title {
        season_count: Some(count).filter(|count| *count > 0),
        ..page.title.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list() -> AnimeList {
        let entries: Vec<Entry> = serde_json::from_value(serde_json::json!([
            {"type": "TV", "imdb_id": ["tt1"], "kitsu_id": 10, "mal_id": 100, "tvdb_id": 7,
             "season": {"tvdb": 1, "tmdb": 1}},
            {"type": "TV", "imdb_id": ["tt1"], "kitsu_id": 11, "tvdb_id": 7,
             "season": {"tvdb": 2}, "episode_offset": {"tvdb": 12}},
            {"type": "MOVIE", "imdb_id": ["tt5"], "kitsu_id": 12, "tvdb_id": 7,
             "themoviedb_id": {"movie": [3]}, "season": {"tvdb": 0}},
            {"type": "MOVIE", "imdb_id": ["tt1"], "kitsu_id": 13, "tvdb_id": 7},
            {"type": "OVA", "kitsu_id": 14, "anime-planet_id": "x"},
        ]))
        .unwrap();
        entries.into()
    }

    #[test]
    fn the_seasons_of_an_anime_are_one_title() {
        let list = list();
        let of = |id: &str| {
            let title = crate::watching::lists::bare("series", id);
            let (kind, id) = list.whole(&title);
            format!("{kind}/{id}")
        };
        assert_eq!(of("kitsu:10"), "series/tt1");
        assert_eq!(of("kitsu:11"), "series/tt1");
        assert_eq!(of("mal:100"), "series/tt1");
        assert_eq!(of("kitsu:12"), "movie/tt5");
        // A movie that IMDb counts as an episode is found in the series.
        assert_eq!(of("kitsu:13"), "series/tt1");
        assert_eq!(of("kitsu:14"), "series/kitsu:14");
        assert_eq!(list.movies["tt1"], ["tt5"]);
    }

    #[test]
    fn a_saga_is_in_order_without_what_has_no_date() {
        let line = |s: &str, i: &str, date: Option<&str>| {
            let mut line = serde_json::json!({"s": {"value": s}, "i": {"value": i},
                "name": {"value": format!("{s} film series")}, "tv": {"value": "false"}});
            if let Some(date) = date {
                line["date"] = serde_json::json!({"value": date});
            }
            line
        };
        let answer = serde_json::json!({"results": {"bindings": [
            line("A", "tt9", None),
            line("A", "tt1", Some("1999")),
            line("B", "tt1", Some("1999")),
            line("A", "tt2", Some("2003")),
        ]}});
        let found = groups(serde_json::from_value(answer).unwrap());
        let movie = |id: &str| ("movie".to_owned(), id.to_owned());
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].titles, [movie("tt1"), movie("tt2")]);
        assert_eq!(short(found[0].name.as_deref().unwrap()), "A");
        assert_eq!(short("Eon James Bond series"), "James Bond");
        assert_eq!(short("The Dark Knight trilogy"), "The Dark Knight trilogy");
    }

    #[test]
    fn only_an_imdb_id_goes_into_a_question() {
        assert!(is_imdb("tt0133093"));
        for id in ["tt", "tt1\" }", "kitsu:1", ""] {
            assert!(!is_imdb(id), "{id}");
        }
    }
}
