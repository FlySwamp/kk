//! What the user may like next. Candidates come from TMDB when an account is connected, else from the
//! catalogs of the addons. The choice is a sum anyone can check: the same history, the same day and
//! the same candidates always give the same list, and each title says why it is there.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::time::{Instant, timeout_at};
use utoipa::ToSchema;

use crate::catalog::content::{Browse, Catalog, Title, covers};
use crate::error::Result;
use crate::events::Event;
use crate::services::tmdb::Details;
use crate::storage::cache::{DAY, HOUR, Keep};
use crate::watching::lists::Feedback;
use crate::watching::tastes::Taste;
use crate::{Core, lock, now_ms};

const KEEP: Keep = Keep {
    fresh: DAY,
    stale: 30 * DAY,
};
const BRIEF: Keep = Keep {
    fresh: HOUR / 6,
    stale: 0,
};
/// A taste weighs half as much after this many days.
const HALF_LIFE: f64 = 90.0;
/// Titles whose content describes the user.
const MAX_FAVOURITES: usize = 40;
/// Titles whose neighbours are asked.
const SEEDS: usize = 6;
const TOP_GENRES: usize = 3;
const MAX_CATALOGS: usize = 24;
const MAX_CANDIDATES: usize = 1500;
/// Kept in the cache: some leave the list once watched or refused.
const KEPT: usize = 120;
/// Variety: how much looking like the titles just before costs.
const SAMENESS: f64 = 0.45;
const LOOK_BACK: usize = 6;
/// Slow services do not hold the first suggestions for ever.
const COLLECT_MAX: Duration = Duration::from_secs(12);
const AT_ONCE: usize = 8;
const MAX_SIMILAR: usize = 20;
const SIMILAR: Keep = Keep {
    fresh: DAY,
    stale: 6 * DAY,
};
const FEATURES_WAIT: Duration = Duration::from_millis(1200);
const FAVOURITES_KEPT: Duration = Duration::from_secs(10 * 60);

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct Suggestion {
    pub title: Title,
    pub reason: Why,
}

/// Why a title is suggested.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Why {
    /// Close to a title the user liked.
    SimilarTo {
        r#type: String,
        id: String,
        name: String,
    },
    /// Of a genre the user often watches.
    Genre { name: String },
    /// With somebody the user often watches.
    Person { name: String },
    /// Many people watch it.
    Popular,
}

/// What a title is made of.
#[derive(Debug, Clone, Default)]
pub struct Features {
    pub genres: Vec<String>,
    pub keywords: Vec<String>,
    pub people: Vec<String>,
}

/// A title the user gave an opinion on, by watching it or by saying it.
#[derive(Debug, Clone)]
pub struct Favourite {
    pub kind: String,
    pub id: String,
    pub name: String,
    /// Below 0 when it was not liked.
    pub weight: f64,
    pub features: Features,
}

#[derive(Debug, Clone)]
pub struct Candidate {
    pub title: Title,
    pub features: Features,
    /// From 0 to 1.
    pub popularity: f64,
    /// Places in the list of favourites it was found close to.
    pub close_to: Vec<usize>,
}

/// What the user thinks of a title, from 0 (nothing) up or down. Watching speaks as loud as clicking.
pub fn weight(
    taste: Option<&Taste>,
    feedback: Option<(Feedback, i64)>,
    listed: bool,
    now: i64,
) -> f64 {
    let fade = |at: i64| 0.5_f64.powf(((now - at) / DAY).max(0) as f64 / HALF_LIFE);
    let watched = taste.map_or(0.0, |taste| {
        let more = f64::from(taste.finished.saturating_sub(1).min(8)) * 0.125;
        let base = match taste.finished {
            _ if taste.dropped(now) => -1.0,
            0 => 0.4,
            _ => 1.0 + more,
        };
        let loved = f64::from(u8::from(taste.rewatched)) + f64::from(u8::from(taste.binged));
        (base + loved) * fade(taste.last_at)
    });
    let said = feedback.map_or(0.0, |(feedback, at)| {
        let value = match feedback {
            Feedback::Like => 2.0,
            Feedback::Dislike => -2.0,
            Feedback::NotForMe => -0.5,
        };
        value * fade(at)
    });
    watched + said + if listed { 0.4 } else { 0.0 }
}

/// How much each genre, keyword and person weighs for the user, rare ones more than common ones.
struct Profile<'a> {
    genres: BTreeMap<&'a str, f64>,
    keywords: BTreeMap<&'a str, f64>,
    people: BTreeMap<&'a str, f64>,
}

impl<'a> Profile<'a> {
    fn of(favourites: &'a [Favourite], candidates: &[Candidate]) -> Self {
        let total: f64 = favourites.iter().map(|f| f.weight.abs()).sum();
        let sum = |words: fn(&Features) -> &Vec<String>| {
            let mut spread: HashMap<&str, f64> = HashMap::new();
            for candidate in candidates {
                for word in words(&candidate.features) {
                    *spread.entry(word).or_default() += 1.0;
                }
            }
            let mut weights: BTreeMap<&'a str, f64> = BTreeMap::new();
            for favourite in favourites {
                let list = words(&favourite.features);
                let share = favourite.weight / total.max(1.0) / (list.len().max(1) as f64).sqrt();
                for word in list {
                    *weights.entry(word).or_default() += share;
                }
            }
            for (word, weight) in &mut weights {
                let common = spread.get(word).copied().unwrap_or(0.0);
                *weight *= (1.0 + candidates.len() as f64 / (1.0 + common)).ln();
            }
            weights
        };
        Self {
            genres: sum(|f| &f.genres),
            keywords: sum(|f| &f.keywords),
            people: sum(|f| &f.people),
        }
    }
}

/// The sum of the words of a title, and the one that counts the most.
fn match_of<'w>(words: &'w [String], weights: &BTreeMap<&str, f64>) -> (f64, Option<&'w str>) {
    let mut best: Option<(f64, &str)> = None;
    let mut sum = 0.0;
    for word in words {
        let weight = weights.get(word.as_str()).copied().unwrap_or(0.0);
        sum += weight;
        if weight > 0.0 && best.is_none_or(|(most, _)| weight > most) {
            best = Some((weight, word));
        }
    }
    let sum = sum / (words.len().max(1) as f64).sqrt();
    (sum, best.map(|(_, word)| word))
}

/// The best titles first, with some variety: no long run of titles that look the same.
pub fn choose(favourites: &[Favourite], candidates: &[Candidate], count: usize) -> Vec<Suggestion> {
    let profile = Profile::of(favourites, candidates);
    let strongest = favourites.iter().map(|f| f.weight).fold(1.0, f64::max);
    let mut scored: Vec<(f64, &Candidate, Why)> = candidates
        .iter()
        .map(|candidate| {
            let features = &candidate.features;
            let (genres, genre) = match_of(&features.genres, &profile.genres);
            let (keywords, _) = match_of(&features.keywords, &profile.keywords);
            let (people, person) = match_of(&features.people, &profile.people);
            let neighbours = candidate.close_to.iter().filter_map(|n| favourites.get(*n));
            let closeness: f64 = neighbours.clone().map(|f| f.weight / strongest).sum();
            let rating = candidate.title.rating.map_or(0.0, |r| f64::from(r) - 6.0) / 4.0;
            let score = 0.5 * genres
                + 1.5 * keywords
                + people
                + 0.6 * closeness.clamp(-1.0, 2.0)
                + 0.15 * rating.clamp(-1.0, 1.0)
                + 0.5 * candidate.popularity;
            let closest = neighbours
                .filter(|f| f.weight > 0.0)
                .max_by(|a, b| a.weight.total_cmp(&b.weight));
            let why = match (closest, person.filter(|_| people > genres), genre) {
                (Some(favourite), ..) => Why::SimilarTo {
                    r#type: favourite.kind.clone(),
                    id: favourite.id.clone(),
                    name: favourite.name.clone(),
                },
                (None, Some(name), _) => Why::Person {
                    name: name.to_owned(),
                },
                (None, None, Some(name)) => Why::Genre {
                    name: name.to_owned(),
                },
                (None, None, None) => Why::Popular,
            };
            (score, candidate, why)
        })
        .collect();
    scored.sort_by(|a, b| {
        b.0.total_cmp(&a.0)
            .then_with(|| a.1.title.id.cmp(&b.1.title.id))
    });

    let mut chosen: Vec<(&Candidate, Why)> = Vec::new();
    // What is far down cannot come back up: looking further would only cost time.
    scored.truncate(count * 4);
    while chosen.len() < count && !scored.is_empty() {
        let recent = &chosen[chosen.len().saturating_sub(LOOK_BACK)..];
        let adjusted = |(score, candidate, why): &(f64, &Candidate, Why)| {
            let alike = recent
                .iter()
                .map(|(other, _)| likeness(&candidate.features.genres, &other.features.genres));
            let same_reason = recent.iter().filter(|(_, other)| other == why).count() as f64;
            score - SAMENESS * alike.fold(0.0, f64::max) * 0.5 - 0.05 * same_reason
        };
        let best = scored
            .iter()
            .enumerate()
            .map(|(n, line)| (adjusted(line), n))
            // The first one wins a tie: the list is already in order.
            .fold((f64::NEG_INFINITY, 0), |best, line| {
                if line.0 > best.0 { line } else { best }
            });
        let (_, candidate, why) = scored.remove(best.1);
        chosen.push((candidate, why));
    }
    chosen
        .into_iter()
        .map(|(candidate, reason)| Suggestion {
            title: candidate.title.clone(),
            reason,
        })
        .collect()
}

/// Shared words among all of them, from 0 to 1.
fn likeness(a: &[String], b: &[String]) -> f64 {
    let shared = a.iter().filter(|word| b.contains(word)).count();
    let all = a.len() + b.len() - shared;
    if all == 0 {
        0.0
    } else {
        shared as f64 / all as f64
    }
}

/// The titles closest to one, the best first.
fn closest(features: &Features, kind: &str, candidates: &[Candidate], count: usize) -> Vec<Title> {
    let mut scored: Vec<_> = candidates
        .iter()
        .map(|candidate| {
            let other = &candidate.features;
            let score = likeness(&features.genres, &other.genres)
                + 1.5 * likeness(&features.keywords, &other.keywords)
                + likeness(&features.people, &other.people)
                + if candidate.title.r#type == kind {
                    0.2
                } else {
                    0.0
                }
                + 0.1 * candidate.popularity;
            (score, candidate)
        })
        .filter(|(score, _)| *score > 0.45)
        .collect();
    scored.sort_by(|a, b| {
        b.0.total_cmp(&a.0)
            .then_with(|| a.1.title.id.cmp(&b.1.title.id))
    });
    scored.truncate(count);
    scored.into_iter().map(|(_, c)| c.title.clone()).collect()
}

impl From<Details> for Candidate {
    fn from(details: Details) -> Self {
        let people = details.cast.into_iter().take(6).map(|person| person.name);
        Self {
            features: Features {
                genres: details.title.genres.clone(),
                keywords: details.keywords,
                people: details.directors.into_iter().chain(people).collect(),
            },
            // Their scale has no end: 100 is already very popular.
            popularity: f64::from(details.popularity / (details.popularity + 50.0)).max(0.0),
            title: details.title,
            close_to: Vec::new(),
        }
    }
}

impl Core {
    /// The titles that say the most about the user, first the ones that count the most.
    pub(crate) async fn favourites(&self, now: i64) -> Result<Arc<Vec<Favourite>>> {
        let version = (self.events.doings.now(), (now / DAY) as u64);
        if let Some(favourites) = self.memory.favourites.get(version) {
            return Ok(favourites);
        }
        let doings = self.doings().await?;
        let mut weights: Vec<(f64, &str, &str)> = doings
            .iter()
            .map(|(kind, id, doing)| {
                (
                    weight(
                        doing.taste.as_ref(),
                        doing.feedback,
                        doing.listed.is_some(),
                        now,
                    ),
                    kind,
                    id,
                )
            })
            .filter(|(weight, ..)| weight.abs() > 0.01)
            .collect();
        weights.sort_unstable_by(|a, b| {
            let most = b.0.abs().total_cmp(&a.0.abs());
            most.then_with(|| (a.1, a.2).cmp(&(b.1, b.2)))
        });
        weights.truncate(MAX_FAVOURITES);
        let weights = weights
            .into_iter()
            .map(|(weight, kind, id)| (weight, kind.to_owned(), id.to_owned()))
            .collect::<Vec<_>>();
        let until = Instant::now() + FEATURES_WAIT;
        let described = futures::stream::iter(weights).map(|(weight, kind, id)| async move {
            let (name, features) = self.features(&kind, &id, until).await?;
            Some(Favourite {
                kind,
                id,
                name,
                weight,
                features,
            })
        });
        let described: Vec<_> = described.buffered(AT_ONCE).collect().await;
        let favourites = described.into_iter().flatten().collect();
        // Not for ever: a page that did not answer may answer now.
        Ok(self
            .memory
            .favourites
            .keep(version, FAVOURITES_KEPT, favourites))
    }

    /// After `until`, only what is already known.
    async fn features(&self, kind: &str, id: &str, until: Instant) -> Option<(String, Features)> {
        // On its own task: too late for us, the answer serves the next time.
        let details = tokio::spawn({
            let (core, kind, id) = (self.clone(), kind.to_owned(), id.to_owned());
            async move { core.tmdb_details(&kind, &id).await }
        });
        if let Ok(Ok(Ok(Some(details)))) = timeout_at(until, details).await {
            let candidate = Candidate::from(details);
            return Some((candidate.title.name, candidate.features));
        }
        if let Some((page, _)) = self.page_at_hand(kind, id).await {
            let people = page.directors.iter().chain(&page.cast).cloned();
            let features = Features {
                genres: page.title.genres.clone(),
                keywords: Vec::new(),
                people: people.collect(),
            };
            return Some((page.title.name.clone(), features));
        }
        let title = self.known_title(kind, id).await.ok()??;
        let features = Features {
            genres: title.genres,
            ..Features::default()
        };
        Some((title.name, features))
    }

    /// Titles for the user, best first. The list of before is given at once while a new one is
    /// made, but what the user refused or watched since leaves it right away.
    pub async fn suggestions(&self) -> Result<Vec<Suggestion>> {
        let now = now_ms();
        let favourites = self.favourites(now).await?;
        let made_of = fingerprint(&favourites);
        let key = format!(
            "suggest|{}|{made_of}|{}",
            now / DAY,
            self.where_from().await?
        );
        let list = match self.kept::<Vec<Suggestion>>(&key).await {
            Some((list, _)) => list,
            None => match self.kept::<Vec<Suggestion>>("suggest|last").await {
                Some((list, _)) => {
                    self.renew_suggestions(key, now);
                    list
                }
                None => self.make_suggestions(&key, &favourites).await?,
            },
        };
        let doings = self.doings().await?;
        let new = list
            .iter()
            .filter(|s| !doings.known(&s.title.r#type, &s.title.id));
        Ok(new.cloned().collect())
    }

    fn renew_suggestions(&self, key: String, now: i64) {
        if !lock(&self.refreshing).insert("suggest".to_owned()) {
            return;
        }
        let core = self.clone();
        tokio::spawn(async move {
            let made = async {
                let favourites = core.favourites(now).await?;
                core.make_suggestions(&key, &favourites).await
            };
            match made.await {
                Ok(_) => core.events.send(Event::ContentUpdated {
                    path: "/v1/home".to_owned(),
                }),
                Err(error) => tracing::info!(%error, "no new suggestions"),
            }
            lock(&core.refreshing).remove("suggest");
        });
    }

    async fn make_suggestions(
        &self,
        key: &str,
        favourites: &[Favourite],
    ) -> Result<Arc<Vec<Suggestion>>> {
        let (mut candidates, complete) = self.candidates(favourites).await?;
        let doings = self.doings().await?;
        candidates.retain(|c| !doings.known(&c.title.r#type, &c.title.id));
        let liked = favourites.iter().any(|f| f.weight > 0.0);
        let list = if liked {
            choose(favourites, &candidates, KEPT)
        } else {
            Vec::new()
        };
        let list = Arc::new(list);
        // Made without all the answers, it is worth keeping a moment: asking again at once would
        // give the same.
        self.keep(key, if complete { KEEP } else { BRIEF }, &list)
            .await;
        if complete {
            self.keep("suggest|last", KEEP, &list).await;
        }
        Ok(list)
    }

    /// Titles that can be suggested, and whether every service answered.
    async fn candidates(&self, favourites: &[Favourite]) -> Result<(Vec<Candidate>, bool)> {
        let collect = async {
            if self.has_tmdb().await? {
                let (found, complete) = self.pool_of_tmdb(favourites).await;
                if !found.is_empty() {
                    return Ok((found, complete));
                }
            }
            self.pool_of_catalogs(favourites).await
        };
        match tokio::time::timeout(COLLECT_MAX, collect).await {
            Ok(found) => found,
            Err(_) => Ok((Vec::new(), false)),
        }
    }

    async fn pool_of_tmdb(&self, favourites: &[Favourite]) -> (Vec<Candidate>, bool) {
        enum Ask {
            CloseTo(usize, String, String),
            Genre(&'static str, String),
            Trending(&'static str),
        }
        let liked = favourites
            .iter()
            .enumerate()
            .filter(|(_, f)| f.weight > 0.0);
        let seeds = liked.take(SEEDS);
        let mut asks: Vec<Ask> = seeds
            .map(|(n, f)| Ask::CloseTo(n, f.kind.clone(), f.id.clone()))
            .collect();
        for kind in ["movie", "series"] {
            let genres = top_genres(favourites).into_iter();
            asks.extend(genres.map(|genre| Ask::Genre(kind, genre)));
            asks.push(Ask::Trending(kind));
        }
        let answers = futures::stream::iter(asks).map(|ask| async move {
            match ask {
                Ask::CloseTo(n, kind, id) => (Some(n), self.tmdb_related(&kind, &id).await),
                Ask::Genre(kind, genre) => (None, self.tmdb_by_genre(kind, &genre).await),
                Ask::Trending(kind) => (None, self.tmdb_trending(kind).await),
            }
        });
        let answers: Vec<_> = answers.buffered(3).collect().await;
        let mut pool = Pool::default();
        let mut complete = true;
        for (close_to, answer) in answers {
            match answer {
                Ok(list) => {
                    // Without IMDb id, no addon would know where to play it.
                    let playable = list.into_iter().filter(|d| d.title.id.starts_with("tt"));
                    playable.for_each(|details| pool.add(details.into(), close_to));
                }
                Err(_) => complete = false,
            }
        }
        (pool.candidates, complete)
    }

    async fn pool_of_catalogs(&self, favourites: &[Favourite]) -> Result<(Vec<Candidate>, bool)> {
        let genres = top_genres(favourites);
        let mut asks: Vec<(Catalog, Option<String>)> = Vec::new();
        for catalog in self.catalogs().await? {
            if catalog.only_search || !matches!(&*catalog.r#type, "movie" | "series") {
                continue;
            }
            let options = catalog.filters.iter().find(|f| f.name == "genre");
            let offered = options.map(|f| f.options.clone()).unwrap_or_default();
            // In the words of this addon.
            let wanted = genres
                .iter()
                .filter_map(|genre| offered.iter().find(|name| covers(name, genre)));
            let filtered: Vec<_> = wanted.map(|g| (catalog.clone(), Some(g.clone()))).collect();
            asks.push((catalog, None));
            asks.extend(filtered);
        }
        // Every catalog once, before the genres of the first ones.
        asks.sort_by_key(|(_, genre)| genre.is_some());
        asks.truncate(MAX_CATALOGS);
        let answers = futures::stream::iter(asks).map(|(catalog, genre)| async move {
            let browse = Browse {
                genre,
                ..Browse::default()
            };
            let (addon, kind, id) = (&catalog.addon_id, &catalog.r#type, &catalog.id);
            self.browse(addon, kind, id, &browse).await
        });
        let answers: Vec<_> = answers.buffered(AT_ONCE).collect().await;
        let mut pool = Pool::default();
        let mut complete = true;
        for answer in answers {
            let Ok(page) = answer else {
                complete = false;
                continue;
            };
            for (place, title) in page.items.into_iter().enumerate() {
                let features = Features {
                    genres: title.genres.clone(),
                    ..Features::default()
                };
                let candidate = Candidate {
                    title,
                    features,
                    popularity: 1.0 / (1.0 + place as f64 / 10.0),
                    close_to: Vec::new(),
                };
                pool.add(candidate, None);
            }
        }
        Ok((pool.candidates, complete))
    }

    /// Titles close to one. `only_new` leaves out the ones the user already knows.
    pub(crate) async fn similar(&self, kind: &str, id: &str, only_new: bool) -> Result<Vec<Title>> {
        let key = format!("similar|{kind}|{id}|{}", self.where_from().await?);
        let titles = match self.kept::<Vec<Title>>(&key).await {
            Some((titles, _)) => titles,
            None => {
                let (titles, complete) = self.find_similar(kind, id).await?;
                let titles = Arc::new(titles);
                if complete {
                    self.keep(&key, SIMILAR, &titles).await;
                }
                titles
            }
        };
        let doings = self.doings().await?;
        let fine = |t: &&Title| t.id != id && !(only_new && doings.known(&t.r#type, &t.id));
        Ok(titles
            .iter()
            .filter(fine)
            .take(MAX_SIMILAR)
            .cloned()
            .collect())
    }

    /// Changes with the addons and the account that give the candidates.
    async fn where_from(&self) -> Result<String> {
        let mut hash = Sha256::new();
        hash.update([u8::from(self.has_tmdb().await?)]);
        for addon in self.installed().await?.iter().filter(|a| a.enabled) {
            hash.update(&addon.id);
        }
        let digest = hash.finalize();
        Ok(digest.iter().take(8).map(|b| format!("{b:02x}")).collect())
    }

    /// And whether every service answered.
    async fn find_similar(&self, kind: &str, id: &str) -> Result<(Vec<Title>, bool)> {
        if let Ok(related) = self.tmdb_related(kind, id).await
            && !related.is_empty()
        {
            let titles = related.into_iter().map(|details| details.title);
            return Ok((titles.filter(|t| t.id.starts_with("tt")).collect(), true));
        }
        let until = Instant::now() + FEATURES_WAIT;
        let Some((name, features)) = self.features(kind, id, until).await else {
            return Ok((Vec::new(), false));
        };
        let itself = [Favourite {
            kind: kind.to_owned(),
            id: id.to_owned(),
            name,
            weight: 1.0,
            features: features.clone(),
        }];
        let (pool, complete) = self.pool_of_catalogs(&itself).await?;
        // More than shown: some are already known to the user.
        Ok((closest(&features, kind, &pool, 3 * MAX_SIMILAR), complete))
    }

    /// Well-known titles of all kinds, for a user nothing is known about.
    pub(crate) async fn to_pick(&self) -> Result<Vec<Title>> {
        let (mut pool, _) = self.candidates(&[]).await?;
        let doings = self.doings().await?;
        pool.retain(|c| c.title.poster.is_some() && !doings.known(&c.title.r#type, &c.title.id));
        let picked = choose(&[], &pool, 24);
        Ok(picked.into_iter().map(|s| s.title).collect())
    }
}

/// Each title once, whoever gave it.
#[derive(Default)]
struct Pool {
    candidates: Vec<Candidate>,
    places: HashMap<(String, String), usize>,
}

impl Pool {
    fn add(&mut self, candidate: Candidate, close_to: Option<usize>) {
        let key = (candidate.title.r#type.clone(), candidate.title.id.clone());
        let place = match self.places.get(&key) {
            Some(place) => *place,
            None if self.candidates.len() >= MAX_CANDIDATES => return,
            None => {
                self.candidates.push(candidate);
                self.places.insert(key, self.candidates.len() - 1);
                self.candidates.len() - 1
            }
        };
        self.candidates[place].close_to.extend(close_to);
    }
}

fn top_genres(favourites: &[Favourite]) -> Vec<String> {
    let mut genres: BTreeMap<&str, f64> = BTreeMap::new();
    for favourite in favourites {
        for genre in &favourite.features.genres {
            *genres.entry(genre).or_default() += favourite.weight;
        }
    }
    let mut genres: Vec<_> = genres.into_iter().filter(|(_, w)| *w > 0.0).collect();
    genres.sort_by(|a, b| b.1.total_cmp(&a.1));
    let names = genres.into_iter().take(TOP_GENRES);
    names.map(|(name, _)| name.to_owned()).collect()
}

/// Changes when the tastes do, not at each second of a video.
fn fingerprint(favourites: &[Favourite]) -> String {
    let mut hash = Sha256::new();
    for favourite in favourites {
        hash.update(format!(
            "{}|{}|{:.3}\n",
            favourite.kind, favourite.id, favourite.weight
        ));
    }
    let digest = hash.finalize();
    digest.iter().take(8).map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::content::Shape;

    const NOW: i64 = 10_000 * DAY;

    fn words(text: &str) -> Vec<String> {
        text.split_whitespace().map(str::to_owned).collect()
    }

    fn candidate(id: &str, genres: &str) -> Candidate {
        Candidate {
            title: Title {
                r#type: "movie".to_owned(),
                id: id.to_owned(),
                name: id.to_owned(),
                poster: None,
                poster_large: None,
                poster_shape: Shape::Poster,
                background: None,
                background_large: None,
                background_small: None,
                logo: None,
                description: None,
                release_info: None,
                released_at: None,
                runtime_ms: None,
                rating: None,
                genres: words(genres),
                season_count: None,
            },
            features: Features {
                genres: words(genres),
                ..Features::default()
            },
            popularity: 0.5,
            close_to: Vec::new(),
        }
    }

    fn favourite(id: &str, genres: &str, weight: f64) -> Favourite {
        Favourite {
            kind: "movie".to_owned(),
            id: id.to_owned(),
            name: id.to_owned(),
            weight,
            features: Features {
                genres: words(genres),
                ..Features::default()
            },
        }
    }

    fn ids(list: &[Suggestion]) -> Vec<&str> {
        list.iter().map(|s| &*s.title.id).collect()
    }

    fn taste(finished: u32, days: i64) -> Taste {
        Taste {
            finished,
            last_at: NOW - days * DAY,
            ..Taste::default()
        }
    }

    #[test]
    fn opinions_fade_and_every_signal_counts() {
        let of = |taste: &Taste| weight(Some(taste), None, false, NOW);
        assert_eq!(of(&taste(1, 0)), 1.0);
        assert_eq!(of(&taste(1, 90)), 0.5, "half after 90 days");
        assert!(of(&taste(10, 0)) > of(&taste(2, 0)));
        assert!(of(&taste(0, 0)) > 0.0, "started");
        let mut loved = taste(1, 0);
        loved.rewatched = true;
        assert_eq!(of(&loved), 2.0);
        let mut dropped = taste(0, 20);
        dropped.little = true;
        assert!(of(&dropped) < 0.0);
        assert_eq!(weight(None, Some((Feedback::Like, NOW)), false, NOW), 2.0);
        assert!(weight(None, Some((Feedback::Dislike, NOW)), true, NOW) < 0.0);
        assert!(weight(None, None, true, NOW) > 0.0);
        // The clock went back: nothing explodes.
        assert_eq!(of(&taste(1, -500)), 1.0);
    }

    #[test]
    fn what_looks_like_the_favourites_comes_first_and_says_why() {
        let favourites = [
            favourite("f1", "Crime Thriller", 2.0),
            favourite("f2", "Romance", -2.0),
        ];
        let mut close = candidate("close", "Western");
        close.close_to = vec![0];
        let candidates = [
            candidate("love", "Romance"),
            candidate("plain", "Western"),
            candidate("crime", "Crime Thriller"),
            close,
        ];
        let list = choose(&favourites, &candidates, 10);
        assert_eq!(ids(&list)[3], "love", "{list:?}");
        assert!(ids(&list)[..2].contains(&"crime"));
        assert!(ids(&list)[..2].contains(&"close"));
        let why = |id: &str| &list.iter().find(|s| s.title.id == id).unwrap().reason;
        assert!(matches!(why("crime"), Why::Genre { .. }));
        assert!(matches!(why("close"), Why::SimilarTo { id, .. } if id == "f1"));
        assert_eq!(why("plain"), &Why::Popular);
    }

    #[test]
    fn a_shared_actor_or_theme_counts() {
        let mut liked = favourite("f", "Drama", 1.0);
        liked.features.people = vec!["Ana".to_owned()];
        liked.features.keywords = vec!["heist".to_owned()];
        let mut actor = candidate("actor", "Comedy");
        actor.features.people = vec!["Ana".to_owned()];
        let mut theme = candidate("theme", "Comedy");
        theme.features.keywords = vec!["heist".to_owned()];
        let list = choose(&[liked], &[candidate("none", "Comedy"), actor, theme], 3);
        assert_eq!(ids(&list), ["theme", "actor", "none"]);
        let why = &list[1].reason;
        assert_eq!(
            why,
            &Why::Person {
                name: "Ana".to_owned()
            }
        );
    }

    #[test]
    fn the_list_is_varied() {
        let favourites = [favourite("f", "Crime", 1.0), favourite("g", "Comedy", 0.9)];
        let mut candidates: Vec<_> = (0..10)
            .map(|n| candidate(&format!("a{n}"), "Crime"))
            .collect();
        candidates.extend((0..10).map(|n| candidate(&format!("b{n}"), "Comedy")));
        let list = choose(&favourites, &candidates, 10);
        let crimes = ids(&list).iter().filter(|id| id.starts_with('a')).count();
        assert!((3..=7).contains(&crimes), "{:?}", ids(&list));
    }

    #[test]
    fn the_same_history_gives_the_same_list() {
        let favourites = [
            favourite("f", "Crime Drama", 1.3),
            favourite("g", "Comedy", 0.7),
        ];
        let genres = ["Crime", "Drama", "Comedy", "Crime Comedy", "Western"];
        let mut candidates: Vec<_> = (0..300)
            .map(|n| candidate(&format!("c{n:03}"), genres[n % genres.len()]))
            .collect();
        let first = choose(&favourites, &candidates, 50);
        assert_eq!(first.len(), 50);
        candidates.reverse();
        let mut turned = favourites.clone();
        turned.reverse();
        assert_eq!(ids(&choose(&turned, &candidates, 50)), ids(&first));
    }

    #[test]
    fn the_closest_titles_share_genres() {
        let pool = [
            candidate("a", "Crime Drama"),
            candidate("b", "Crime"),
            candidate("c", "Animation"),
        ];
        let features = Features {
            genres: words("Crime Drama"),
            ..Features::default()
        };
        let close = closest(&features, "movie", &pool, 5);
        let close: Vec<_> = close.iter().map(|t| &*t.id).collect();
        assert_eq!(close, ["a", "b"]);
    }
}
