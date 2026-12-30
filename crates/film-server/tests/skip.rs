//! Skippable parts, against services played on this machine.
#![allow(clippy::unwrap_used)]

mod common;

use std::time::{Duration, Instant};

use common::Backend;
use common::fake::Answer;
use common::skips::FakeSkips;
use film_core::services::skip::{Segment, SegmentKind, Video};
use serde_json::{Value, json};

use SegmentKind::{AfterCredits, Credits, Intro, Recap};

const EPISODE: &str = "/segments?imdb_id=tt2560140&season=1&episode=2";
const BY_KITSU: &str = "/api/v2/ids?source=kitsu&id=7442";
const BY_IMDB: &str = "/api/v2/imdb?id=tt2560140";
const ANISKIP: &str = "/v2/skip-times/16498/2";

async fn start() -> (Backend, FakeSkips) {
    let fake = FakeSkips::start().await;
    let url = fake.url.clone();
    let backend = Backend::start_with(|core| {
        core.tuning.introdb = url.clone();
        core.tuning.aniskip = url.clone();
        core.tuning.anime_ids = url.clone();
    })
    .await;
    (backend, fake)
}

async fn segments(backend: &Backend, kind: &str, id: &str) -> Vec<Segment> {
    let title_id = id.split(':').next().unwrap();
    let video = Video {
        kind,
        title_id,
        video_id: id,
        season: None,
        episode: None,
    };
    backend.core.segments(&video).await
}

fn part(kind: SegmentKind, start_ms: u64, end_ms: u64) -> Segment {
    Segment {
        kind,
        start_ms,
        end_ms,
    }
}

fn span(start_ms: u64, end_ms: u64) -> Value {
    json!({"start_ms": start_ms, "end_ms": end_ms, "confidence": 1})
}

fn ids() -> Value {
    json!({"imdb": "tt2560140", "kitsu": 7442, "myanimelist": 16498, "thetvdb-season": 1,
           "media": "TV"})
}

fn aniskip(results: &[(&str, f64, f64)]) -> Answer {
    let results: Vec<_> = results
        .iter()
        .map(|(kind, start, end)| {
            json!({"interval": {"startTime": start, "endTime": end}, "skipType": kind})
        })
        .collect();
    Answer::Json(json!({"found": true, "results": results, "statusCode": 200}))
}

#[tokio::test]
async fn an_episode_gets_the_parts_introdb_knows() {
    let (backend, fake) = start().await;
    fake.set(
        EPISODE,
        Answer::Json(json!({
            "intro": {"start_sec": 314.5, "end_sec": 331},
            "recap": span(5_000, 5_000),
            "outro": span(1_300_000, 1_400_000),
            "post_credits": null,
        })),
    );
    assert_eq!(
        segments(&backend, "series", "tt2560140:1:2").await,
        [
            part(Intro, 314_500, 331_000),
            part(Credits, 1_300_000, 1_400_000)
        ]
    );
}

#[tokio::test]
async fn a_movie_keeps_its_scene_after_the_credits() {
    let (backend, fake) = start().await;
    fake.set(
        "/segments?imdb_id=tt0848228&is_movie=true",
        Answer::Json(json!({
            "outro": span(8_000_000, 8_500_000),
            "post_credits": span(8_400_000, 8_500_000),
        })),
    );
    assert_eq!(
        segments(&backend, "movie", "tt0848228").await,
        [
            part(Credits, 8_000_000, 8_400_000),
            part(AfterCredits, 8_400_000, 8_500_000)
        ]
    );
    assert_eq!(fake.asked().len(), 1, "a movie is not asked to AniSkip");
}

#[tokio::test]
async fn an_anime_by_kitsu_id_is_found_through_the_other_ids() {
    let (backend, fake) = start().await;
    fake.set(BY_KITSU, Answer::Json(ids()));
    fake.set(BY_IMDB, Answer::Json(json!([ids()])));
    fake.set(
        ANISKIP,
        aniskip(&[
            ("mixed-op", 1.0, 2.0),
            ("op", 28.783, 118.783),
            ("ed", 1300.0, 1390.0),
        ]),
    );
    assert_eq!(
        segments(&backend, "series", "kitsu:7442:2").await,
        [
            part(Intro, 28_783, 118_783),
            part(Credits, 1_300_000, 1_390_000)
        ]
    );
    assert!(fake.asked().contains(&EPISODE.to_owned()));
}

#[tokio::test]
async fn the_second_part_of_a_season_is_not_taken_for_the_first() {
    let (backend, fake) = start().await;
    fake.set(BY_KITSU, Answer::Json(ids()));
    fake.set(BY_IMDB, Answer::Json(json!([ids(), ids()])));
    fake.set(ANISKIP, aniskip(&[("op", 11.0, 99.0)]));
    assert_eq!(
        segments(&backend, "series", "kitsu:7442:2").await,
        [part(Intro, 11_000, 99_000)]
    );
    assert!(!fake.asked().contains(&EPISODE.to_owned()));
}

#[tokio::test]
async fn the_second_service_fills_what_the_first_does_not_know() {
    let (backend, fake) = start().await;
    fake.set(
        EPISODE,
        Answer::Json(json!({"intro": span(10_000, 100_000)})),
    );
    let second_part = json!({"myanimelist": 2, "thetvdb-season": 2, "media": "TV"});
    let special = json!({"myanimelist": 3, "thetvdb-season": 1, "media": "OVA"});
    fake.set(BY_IMDB, Answer::Json(json!([ids(), second_part, special])));
    fake.set(ANISKIP, aniskip(&[("op", 11.0, 99.0), ("recap", 0.0, 9.0)]));
    assert_eq!(
        segments(&backend, "series", "tt2560140:1:2").await,
        [part(Recap, 0, 9_000), part(Intro, 10_000, 100_000)]
    );
}

#[tokio::test]
async fn a_season_in_several_parts_is_not_asked_to_aniskip() {
    let (backend, fake) = start().await;
    fake.set(BY_IMDB, Answer::Json(json!([ids(), ids()])));
    fake.set(ANISKIP, aniskip(&[("op", 11.0, 99.0)]));
    let found = segments(&backend, "series", "tt2560140:1:2").await;
    assert!(found.is_empty());
    assert!(!fake.asked().contains(&ANISKIP.to_owned()));
}

#[tokio::test]
async fn introdb_being_down_leaves_aniskip() {
    let (backend, fake) = start().await;
    fake.set(EPISODE, Answer::Status(500));
    fake.set(BY_KITSU, Answer::Json(ids()));
    fake.set(BY_IMDB, Answer::Json(json!([ids()])));
    fake.set(ANISKIP, aniskip(&[("op", 11.0, 99.0)]));
    assert_eq!(
        segments(&backend, "series", "kitsu:7442:2").await,
        [part(Intro, 11_000, 99_000)]
    );

    // The failure was not cached.
    fake.set(EPISODE, Answer::Json(json!({"recap": span(0, 9_000)})));
    assert_eq!(segments(&backend, "series", "kitsu:7442:2").await.len(), 2);
}

#[tokio::test]
async fn a_mute_service_does_not_hold_back_what_the_others_found() {
    let (backend, fake) = start().await;
    fake.set(EPISODE, Answer::Never);
    fake.set(BY_KITSU, Answer::Json(ids()));
    fake.set(BY_IMDB, Answer::Json(json!([ids()])));
    fake.set(ANISKIP, aniskip(&[("op", 11.0, 99.0)]));
    let start = Instant::now();
    assert_eq!(
        segments(&backend, "series", "kitsu:7442:2").await,
        [part(Intro, 11_000, 99_000)]
    );
    assert!(start.elapsed() < Duration::from_secs(8));
}

#[tokio::test]
async fn a_second_call_asks_nobody() {
    let (backend, fake) = start().await;
    fake.set(
        EPISODE,
        Answer::Json(json!({"intro": span(10_000, 100_000)})),
    );
    let first = segments(&backend, "series", "tt2560140:1:2").await;
    let asked = fake.asked().len();
    assert_eq!(segments(&backend, "series", "tt2560140:1:2").await, first);
    assert_eq!(fake.asked().len(), asked);
}

#[tokio::test]
async fn an_unknown_video_has_nothing_and_that_is_remembered() {
    let (backend, fake) = start().await;
    for _ in 0..2 {
        assert!(segments(&backend, "series", "kitsu:1:1").await.is_empty());
        let found = segments(&backend, "series", "tt2560140:1:2").await;
        assert!(found.is_empty());
    }
    // The ids by kitsu, IntroDB, and the ids by imdb: once each.
    assert_eq!(fake.asked().len(), 3, "{:?}", fake.asked());
}
