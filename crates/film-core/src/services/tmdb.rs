//! TMDB, with the user's own key: what the addons do not say about a title, and lists of titles.
//! Official description: https://developer.themoviedb.org/reference

use std::collections::HashSet;
use std::time::Duration;

use chrono::NaiveDate;
use futures::{StreamExt, stream};
use reqwest::StatusCode;
use reqwest::header::{AUTHORIZATION, HeaderValue};
use serde::de::{DeserializeOwned, IgnoredAny};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::Core;
use crate::catalog::content::{Shape, Title, covers, in_our_words};
use crate::error::{Code, Error, Result};
use crate::network::client::Call;
use crate::services::accounts::{Provider, Subscription};
use crate::storage::cache::{DAY, Keep};
use crate::storage::secret::Secret;
use crate::user::settings::TEXT_LANGUAGE;

const DETAILS: Keep = Keep {
    fresh: 7 * DAY,
    stale: 90 * DAY,
};
const LISTS: Keep = Keep {
    fresh: DAY,
    stale: 30 * DAY,
};
const LIST_MAX: usize = 20;
const AT_ONCE: usize = 8;
const CAST_MAX: usize = 15;
const IMAGES: &str = "https://image.tmdb.org/t/p/";

/// What TMDB knows about a title.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Details {
    /// `id` is the IMDb id (what the addons use), or `tmdb:<number>` when there is none.
    pub title: Title,
    pub tmdb_id: u32,
    pub original_language: Option<String>,
    /// Lowercase.
    pub keywords: Vec<String>,
    pub cast: Vec<Person>,
    pub directors: Vec<String>,
    /// Of the US: `PG-13`, `TV-MA`.
    pub certification: Option<String>,
    pub popularity: f32,
    /// TMDB ids, best first: recommendations, then similar ones, without duplicates.
    pub related: Vec<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Person {
    pub name: String,
    pub character: Option<String>,
    pub photo: Option<String>,
}

/// Every field may be missing or null: a hole in their data never loses the whole answer.
#[derive(Default, Deserialize)]
struct Answer {
    title: Option<String>,
    name: Option<String>,
    overview: Option<String>,
    poster_path: Option<String>,
    backdrop_path: Option<String>,
    original_language: Option<String>,
    release_date: Option<String>,
    first_air_date: Option<String>,
    last_air_date: Option<String>,
    status: Option<String>,
    runtime: Option<u64>,
    episode_run_time: Option<Vec<u64>>,
    vote_average: Option<f32>,
    vote_count: Option<u64>,
    popularity: Option<f32>,
    genres: Option<Vec<Genre>>,
    created_by: Option<Vec<Member>>,
    external_ids: Option<ExternalIds>,
    keywords: Option<Keywords>,
    credits: Option<Credits>,
    aggregate_credits: Option<Credits>,
    recommendations: Option<Results<Entry>>,
    similar: Option<Results<Entry>>,
    images: Option<Images>,
    release_dates: Option<Results<CountryReleases>>,
    content_ratings: Option<Results<CountryRating>>,
}

#[derive(Clone, Serialize, Deserialize)]
struct Genre {
    id: Option<u32>,
    name: Option<String>,
}

#[derive(Deserialize)]
struct Genres {
    genres: Option<Vec<Genre>>,
}

#[derive(Deserialize)]
struct ExternalIds {
    imdb_id: Option<String>,
}

/// Movies say `keywords`, series say `results`.
#[derive(Deserialize)]
struct Keywords {
    keywords: Option<Vec<Named>>,
    results: Option<Vec<Named>>,
}

#[derive(Deserialize)]
struct Named {
    name: Option<String>,
}

#[derive(Deserialize)]
struct Credits {
    cast: Option<Vec<Member>>,
    crew: Option<Vec<Member>>,
}

#[derive(Deserialize)]
struct Member {
    name: Option<String>,
    character: Option<String>,
    /// In `aggregate_credits`, instead of `character`.
    roles: Option<Vec<Role>>,
    job: Option<String>,
    profile_path: Option<String>,
}

#[derive(Deserialize)]
struct Role {
    character: Option<String>,
}

#[derive(Deserialize)]
struct Results<T> {
    results: Option<Vec<T>>,
}

#[derive(Deserialize)]
struct Entry {
    id: Option<u32>,
    adult: Option<bool>,
}

#[derive(Deserialize)]
struct Images {
    logos: Option<Vec<Image>>,
}

#[derive(Deserialize)]
struct Image {
    iso_639_1: Option<String>,
    file_path: Option<String>,
}

#[derive(Deserialize)]
struct CountryReleases {
    iso_3166_1: Option<String>,
    release_dates: Option<Vec<Release>>,
}

#[derive(Deserialize)]
struct Release {
    certification: Option<String>,
}

#[derive(Deserialize)]
struct CountryRating {
    iso_3166_1: Option<String>,
    rating: Option<String>,
}

#[derive(Deserialize)]
struct Found {
    movie_results: Option<Vec<Entry>>,
    tv_results: Option<Vec<Entry>>,
}

/// Is the key good. They tell no end of subscription: there is none.
pub async fn check(core: &Core, key: &Secret) -> Result<Subscription> {
    let _: IgnoredAny = request(core, key, "3/configuration").await?;
    Ok(Subscription::default())
}

async fn request<T: DeserializeOwned>(core: &Core, key: &Secret, path: &str) -> Result<T> {
    let url = core.tuning.tmdb.join(path);
    let mut call = Call::get(url.map_err(|_| Error::invalid("address of TMDB"))?);
    call.limits.attempt = Duration::from_secs(6);
    call.limits.total = Duration::from_secs(12);
    // The long "read access token" goes in a header, the short key only works in the address.
    if key.expose().starts_with("eyJ") {
        let mut value =
            HeaderValue::from_str(&format!("Bearer {}", key.expose())).map_err(|_| {
                Error::new(Code::AccountKeyInvalid, "the key has impossible characters")
            })?;
        value.set_sensitive(true);
        call.headers.insert(AUTHORIZATION, value);
    } else {
        call.url
            .query_pairs_mut()
            .append_pair("api_key", key.expose());
    }
    let reply = core.net.send(call).await?;
    if reply.status == StatusCode::UNAUTHORIZED {
        return Err(Error::new(Code::AccountKeyInvalid, "TMDB refuses the key"));
    }
    reply.ok()?.json()
}

impl Core {
    /// Whether an account is connected and not refused a moment ago.
    pub async fn has_tmdb(&self) -> Result<bool> {
        Ok(self.account_key(Provider::Tmdb).await?.is_some()
            && self.recent_refusal(Provider::Tmdb).is_none())
    }

    /// `id` is an IMDb id or `tmdb:<number>`. `None` without account, or when TMDB does not know it.
    pub async fn tmdb_details(&self, kind: &str, id: &str) -> Result<Option<Details>> {
        let Some(media) = self.tmdb_media(kind).await? else {
            return Ok(None);
        };
        let number = match id.strip_prefix("tmdb:") {
            Some(number) => number.parse().ok(),
            None => self.tmdb_find(media, id).await?,
        };
        match number {
            Some(number) => self.tmdb_number(media, number).await,
            None => Ok(None),
        }
    }

    /// Titles close to this one, 20 at most. Empty without account.
    pub async fn tmdb_related(&self, kind: &str, id: &str) -> Result<Vec<Details>> {
        match self.tmdb_details(kind, id).await? {
            Some(details) => Ok(self.tmdb_list(kind, &details.related).await),
            None => Ok(Vec::new()),
        }
    }

    /// What everyone watches this week.
    pub async fn tmdb_trending(&self, kind: &str) -> Result<Vec<Details>> {
        let Some(media) = self.tmdb_media(kind).await? else {
            return Ok(Vec::new());
        };
        let language = self.text_language().await?;
        let key = format!("trending|tmdb|{language}|{kind}");
        let path = format!("3/trending/{media}/week?language={language}");
        let ids = self.tmdb_cached(&key, LISTS, path, ids).await?;
        Ok(self.tmdb_list(kind, &ids.unwrap_or_default()).await)
    }

    /// Popular titles of a genre given by its name ("Drama"). Empty when TMDB has no such genre.
    pub async fn tmdb_by_genre(&self, kind: &str, genre: &str) -> Result<Vec<Details>> {
        let Some(media) = self.tmdb_media(kind).await? else {
            return Ok(Vec::new());
        };
        let genres = self.tmdb_genres(media).await?;
        let Some(number) = find_genre(&genres, genre) else {
            return Ok(Vec::new());
        };
        let language = self.text_language().await?;
        let key = format!("discover|tmdb|{language}|{kind}|{number}");
        let path = format!(
            "3/discover/{media}?with_genres={number}&sort_by=popularity.desc&vote_count.gte=200\
             &language={language}"
        );
        let ids = self.tmdb_cached(&key, LISTS, path, ids).await?;
        Ok(self.tmdb_list(kind, &ids.unwrap_or_default()).await)
    }

    /// Reads each title of a list, in order. The ones that fail are left out.
    pub(crate) async fn tmdb_list(&self, kind: &str, ids: &[u32]) -> Vec<Details> {
        let Some(media) = media_of(kind) else {
            return Vec::new();
        };
        let reads = ids.iter().copied().take(LIST_MAX).map(|number| {
            let core = self.clone();
            async move { core.tmdb_number(media, number).await }
        });
        let found: Vec<_> = stream::iter(reads).buffered(AT_ONCE).collect().await;
        found.into_iter().filter_map(|r| r.ok().flatten()).collect()
    }

    /// Their word for this type, when there is an account to ask with.
    async fn tmdb_media(&self, kind: &str) -> Result<Option<&'static str>> {
        let connected = self.account_key(Provider::Tmdb).await?.is_some();
        Ok(media_of(kind).filter(|_| connected))
    }

    async fn text_language(&self) -> Result<String> {
        Ok(self.settings().await?.word(TEXT_LANGUAGE).to_owned())
    }

    async fn tmdb_find(&self, media: &'static str, imdb: &str) -> Result<Option<u32>> {
        // It goes into the address: nothing but an IMDb id may.
        let digits = imdb.strip_prefix("tt").unwrap_or_default();
        if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return Ok(None);
        }
        let language = self.text_language().await?;
        let key = format!("find|tmdb|{media}|{imdb}");
        let path = format!("3/find/{imdb}?external_source=imdb_id&language={language}");
        let convert = move |found: Found| {
            let results = match media {
                "movie" => found.movie_results,
                _ => found.tv_results,
            };
            results.into_iter().flatten().find_map(|entry| entry.id)
        };
        let found = self.tmdb_cached(&key, DETAILS, path, convert).await?;
        Ok(found.flatten())
    }

    async fn tmdb_number(&self, media: &'static str, number: u32) -> Result<Option<Details>> {
        let language = self.text_language().await?;
        let short = language.split('-').next().unwrap_or("en").to_owned();
        // Genre names must be the English ones of the addons, whatever the language of the texts.
        let english = match short.as_str() {
            "en" => Vec::new(),
            _ => self.tmdb_genres(media).await.unwrap_or_default(),
        };
        let kind = if media == "movie" { "movie" } else { "series" };
        let extra = match kind {
            "movie" => "credits,release_dates",
            _ => "aggregate_credits,content_ratings",
        };
        let key = format!("meta|tmdb|{language}|{kind}|{number}");
        let path = format!(
            "3/{media}/{number}?language={language}&include_image_language={short},en,null\
             &append_to_response=external_ids,keywords,recommendations,similar,images,{extra}"
        );
        let convert = move |answer| details(answer, kind, number, &short, &english);
        self.tmdb_cached(&key, DETAILS, path, convert).await
    }

    async fn tmdb_genres(&self, media: &str) -> Result<Vec<Genre>> {
        let key = format!("genres|tmdb|{media}");
        let path = format!("3/genre/{media}/list?language=en");
        let convert = |answer: Genres| answer.genres.unwrap_or_default();
        let genres = self.tmdb_cached(&key, DETAILS, path, convert).await?;
        Ok(genres.unwrap_or_default())
    }

    /// `None` when TMDB does not have it, which is remembered too.
    async fn tmdb_cached<A, T>(
        &self,
        key: &str,
        keep: Keep,
        path: String,
        convert: impl FnOnce(A) -> T + Send + 'static,
    ) -> Result<Option<T>>
    where
        A: DeserializeOwned + Send + 'static,
        T: Serialize + DeserializeOwned + Clone + Send + Sync + 'static,
    {
        let answer = self.cached(key, keep, "", async move |core| {
            match core.tmdb_get::<A>(&path).await {
                Ok(answer) => Ok(Some(convert(answer))),
                Err(error) if error.code == Code::NotFound => Ok(None),
                Err(error) => Err(error),
            }
        });
        Ok(answer.await?.as_ref().clone())
    }

    async fn tmdb_get<T: DeserializeOwned>(&self, path: &str) -> Result<T> {
        if let Some(refusal) = self.recent_refusal(Provider::Tmdb) {
            return Err(refusal);
        }
        let changes = self.changes.now();
        let key = self.account_key(Provider::Tmdb).await?;
        let key = key.ok_or_else(|| Error::not_found("TMDB account"))?;
        let result = request(self, &key, path).await;
        // The answer to an old key says nothing about the new one.
        if self.changes.now() == changes {
            self.note_account(Provider::Tmdb, result.as_ref().err());
        }
        result
    }
}

fn media_of(kind: &str) -> Option<&'static str> {
    match kind {
        "movie" => Some("movie"),
        "series" => Some("tv"),
        _ => None,
    }
}

/// The ids of a list, without adult titles.
fn ids(list: Results<Entry>) -> Vec<u32> {
    let entries = list.results.into_iter().flatten();
    entries
        .filter(|entry| entry.adult != Some(true))
        .filter_map(|entry| entry.id)
        .collect()
}

fn find_genre(genres: &[Genre], wanted: &str) -> Option<u32> {
    genres
        .iter()
        .find(|genre| covers(genre.name.as_deref().unwrap_or_default(), wanted))
        .and_then(|genre| genre.id)
}

fn text(value: Option<String>) -> Option<String> {
    value.filter(|text| !text.trim().is_empty())
}

fn image(size: &str, path: Option<String>) -> Option<String> {
    text(path).map(|path| format!("{IMAGES}{size}{path}"))
}

fn year(date: Option<&str>) -> Option<&str> {
    date?
        .get(..4)
        .filter(|year| year.bytes().all(|b| b.is_ascii_digit()))
}

/// `2010`, `2008-2013`, `2024-`, as the addons write it.
fn release_info(
    series: bool,
    first: Option<&str>,
    last: Option<&str>,
    status: Option<&str>,
) -> Option<String> {
    let first = year(first)?;
    if !series {
        return Some(first.to_owned());
    }
    let ended = matches!(status, Some("Ended" | "Canceled"));
    let last = year(last).filter(|_| ended).unwrap_or_default();
    Some(format!("{first}-{last}"))
}

fn details(answer: Answer, kind: &str, number: u32, language: &str, english: &[Genre]) -> Details {
    let series = kind == "series";
    let date = text(if series {
        answer.first_air_date
    } else {
        answer.release_date
    });
    let release_info = release_info(
        series,
        date.as_deref(),
        answer.last_air_date.as_deref(),
        answer.status.as_deref(),
    );
    let released_at = date
        .and_then(|date| NaiveDate::parse_from_str(&date, "%Y-%m-%d").ok())
        .and_then(|date| date.and_hms_opt(0, 0, 0))
        .map(|time| time.and_utc().timestamp_millis());
    let minutes = if series {
        answer.episode_run_time.and_then(|all| all.first().copied())
    } else {
        answer.runtime
    };

    let genres = answer.genres.into_iter().flatten().filter_map(|genre| {
        let known = english.iter().find(|g| g.id.is_some() && g.id == genre.id);
        text(known.and_then(|g| g.name.clone()).or(genre.name))
    });
    let genres = in_our_words(genres);

    let logos: Vec<Image> = answer
        .images
        .and_then(|images| images.logos)
        .unwrap_or_default();
    let logo = [Some(language), Some("en"), None]
        .iter()
        .find_map(|wanted| logos.iter().find(|l| l.iso_639_1.as_deref() == *wanted))
        .and_then(|logo| image("w500", logo.file_path.clone()));

    let (cast, crew) = match answer.aggregate_credits.or(answer.credits) {
        Some(credits) => (credits.cast, credits.crew),
        None => (None, None),
    };
    let cast = cast
        .into_iter()
        .flatten()
        .filter_map(|member| {
            let role = member.roles.into_iter().flatten().next();
            Some(Person {
                name: text(member.name)?,
                character: text(member.character.or(role.and_then(|r| r.character))),
                photo: image("w185", member.profile_path),
            })
        })
        .take(CAST_MAX)
        .collect();
    let directors = if series {
        answer.created_by.unwrap_or_default()
    } else {
        let crew = crew.into_iter().flatten();
        crew.filter(|m| m.job.as_deref() == Some("Director"))
            .collect()
    };

    let us = Some("US");
    let certification = if series {
        let ratings = answer.content_ratings.and_then(|r| r.results);
        ratings
            .into_iter()
            .flatten()
            .filter(|country| country.iso_3166_1.as_deref() == us)
            .find_map(|country| text(country.rating))
    } else {
        let countries = answer.release_dates.and_then(|r| r.results);
        countries
            .into_iter()
            .flatten()
            .filter(|country| country.iso_3166_1.as_deref() == us)
            .flat_map(|country| country.release_dates.unwrap_or_default())
            .find_map(|release| text(release.certification))
    };

    let keywords = answer
        .keywords
        .and_then(|k| k.keywords.or(k.results))
        .unwrap_or_default();
    let mut seen = HashSet::from([number]);
    let related = [answer.recommendations, answer.similar]
        .into_iter()
        .flatten()
        .flat_map(ids)
        .filter(|id| seen.insert(*id))
        .collect();
    let id = text(answer.external_ids.and_then(|e| e.imdb_id));

    Details {
        title: Title {
            r#type: kind.to_owned(),
            id: id.unwrap_or_else(|| format!("tmdb:{number}")),
            name: text(answer.title.or(answer.name)).unwrap_or_default(),
            poster_large: image("w780", answer.poster_path.clone()),
            poster: image("w500", answer.poster_path),
            poster_shape: Shape::Poster,
            background_large: image("original", answer.backdrop_path.clone()),
            background_small: image("w780", answer.backdrop_path.clone()),
            background: image("w1920_and_h1080_bestv2", answer.backdrop_path),
            logo,
            description: text(answer.overview),
            release_info,
            released_at,
            runtime_ms: minutes.filter(|m| *m > 0).map(|m| m.saturating_mul(60_000)),
            rating: answer
                .vote_average
                .filter(|_| answer.vote_count.is_some_and(|votes| votes > 0)),
            genres,
            season_count: None,
        },
        tmdb_id: number,
        original_language: text(answer.original_language),
        keywords: keywords
            .into_iter()
            .filter_map(|k| text(k.name))
            .map(|name| name.to_lowercase())
            .collect(),
        cast,
        directors: directors.into_iter().filter_map(|m| text(m.name)).collect(),
        certification,
        popularity: answer.popularity.unwrap_or_default(),
        related,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;

    fn read(value: Value, kind: &str) -> Details {
        let answer = serde_json::from_value(value).unwrap();
        details(answer, kind, 7, "fr", &[])
    }

    #[test]
    fn genres_are_said_and_found_in_the_words_of_the_addons() {
        let genre = |id, name: &str| Genre {
            id: Some(id),
            name: Some(name.to_owned()),
        };
        let tv = [
            genre(1, "Action & Adventure"),
            genre(2, "Sci-Fi & Fantasy"),
            genre(3, "War & Politics"),
            genre(4, "Drama"),
        ];
        for (wanted, id) in [
            ("Action", Some(1)),
            ("Adventure", Some(1)),
            ("Sci-Fi", Some(2)),
            ("Fantasy", Some(2)),
            ("War", Some(3)),
            ("drama", Some(4)),
            ("Western", None),
            ("Science Fiction", Some(2)),
            ("", None),
        ] {
            assert_eq!(find_genre(&tv, wanted), id, "{wanted}");
        }
        assert_eq!(
            find_genre(&[genre(9, "Science Fiction")], "Sci-Fi"),
            Some(9)
        );

        let names = ["Action & Adventure", "Science Fiction", "Sci-Fi & Fantasy"];
        let genres: Vec<_> = names.iter().map(|name| json!({ "name": name })).collect();
        let title = read(json!({ "genres": genres }), "movie").title;
        assert_eq!(title.genres, ["Action", "Adventure", "Sci-Fi", "Fantasy"]);
    }

    #[test]
    fn years_are_written_as_the_addons_write_them() {
        let first = Some("2008-01-20");
        let last = Some("2013-09-29");
        for (series, status, expected) in [
            (false, Some("Released"), "2008"),
            (true, Some("Ended"), "2008-2013"),
            (true, Some("Canceled"), "2008-2013"),
            (true, Some("Returning Series"), "2008-"),
            (true, None, "2008-"),
        ] {
            let info = release_info(series, first, last, status);
            assert_eq!(info.as_deref(), Some(expected), "{status:?}");
        }
        assert_eq!(release_info(false, Some(""), None, None), None);
        assert_eq!(release_info(false, None, None, None), None);
    }

    #[test]
    fn a_rich_answer_is_read() {
        let cast: Vec<_> = (0..20)
            .map(|n| json!({"name": format!("Actor {n}"), "roles": [{"character": "Hero"}], "profile_path": "/a.jpg"}))
            .collect();
        let found = read(
            json!({
                "name": "A show", "overview": "Words.", "first_air_date": "2008-01-20",
                "last_air_date": "2013-09-29", "status": "Ended", "episode_run_time": [45],
                "vote_average": 8.5, "vote_count": 10, "poster_path": "/p.jpg",
                "created_by": [{"name": "Maker"}],
                "external_ids": {"imdb_id": "tt9"},
                "keywords": {"results": [{"name": "Heist"}]},
                "aggregate_credits": {"cast": cast},
                "content_ratings": {"results": [{"iso_3166_1": "US", "rating": "TV-MA"}]},
                "recommendations": {"results": [{"id": 3}, {"id": 4}, {"id": 5, "adult": true}]},
                "similar": {"results": [{"id": 4}, {"id": 7}, {"id": 6}]},
                "images": {"logos": [
                    {"iso_639_1": "en", "file_path": "/en.png"}, {"iso_639_1": "fr", "file_path": "/fr.png"}
                ]},
            }),
            "series",
        );
        assert_eq!(found.title.id, "tt9");
        assert_eq!(found.title.release_info.as_deref(), Some("2008-2013"));
        assert_eq!(found.title.released_at, Some(1_200_787_200_000));
        assert_eq!(found.title.runtime_ms, Some(45 * 60_000));
        assert_eq!(found.title.rating, Some(8.5));
        assert_eq!(
            found.title.poster.as_deref(),
            Some("https://image.tmdb.org/t/p/w500/p.jpg")
        );
        assert_eq!(
            found.title.logo.as_deref(),
            Some("https://image.tmdb.org/t/p/w500/fr.png")
        );
        assert_eq!(found.directors, ["Maker"]);
        assert_eq!(found.keywords, ["heist"]);
        assert_eq!(found.certification.as_deref(), Some("TV-MA"));
        assert_eq!(found.cast.len(), CAST_MAX);
        assert_eq!(found.cast[0].character.as_deref(), Some("Hero"));
        assert_eq!(found.related, [3, 4, 6]);
    }

    #[test]
    fn an_almost_empty_answer_is_read_too() {
        for value in [
            json!({}),
            json!({"title": "", "overview": null, "genres": null, "credits": {"cast": [{}]},
                   "release_date": "", "runtime": 0, "vote_average": 0.0, "vote_count": 0,
                   "external_ids": {"imdb_id": ""}, "recommendations": {"results": [{}]}}),
        ] {
            let found = read(value, "movie");
            assert_eq!(found.title.id, "tmdb:7");
            assert_eq!(found.title.description, None);
            assert_eq!(found.title.release_info, None);
            assert_eq!(found.title.runtime_ms, None);
            assert_eq!(found.title.rating, None);
            assert!(found.cast.is_empty() && found.related.is_empty());
        }
    }
}
