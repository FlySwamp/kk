//! A backend with a movie, a series, and a player that behaves well.

use film_core::Core;
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};
use url::Url;

use super::Backend;
use super::fake::{Answer, FakeAddon, manifest};
use super::video::{File, VideoServer};

pub const MINUTE: u64 = 60_000;
pub const HOUR: u64 = 60 * MINUTE;
const DAY: i64 = 24 * 60 * 60 * 1000;

pub struct Stage {
    pub backend: Backend,
    pub addon: FakeAddon,
    pub videos: VideoServer,
}

pub fn date(days: i64) -> String {
    let at = chrono::DateTime::from_timestamp_millis(film_core::now_ms() + days * DAY).unwrap();
    at.to_rfc3339()
}

/// The movie `tt1`, and the series `tt9`: a special, two seasons of three episodes, and the first
/// episode of the third one in ten days.
pub async fn stage() -> Stage {
    stage_with(|_| {}).await
}

pub async fn stage_with(tune: impl Fn(&mut Core)) -> Stage {
    let nowhere: Url = "http://127.0.0.1:9/".parse().unwrap();
    let backend = Backend::start_with(|core| {
        core.tuning.min_video = 1000;
        // Tests never touch the Internet.
        core.tuning.introdb = nowhere.clone();
        core.tuning.aniskip = nowhere.clone();
        core.tuning.anime_ids = nowhere.clone();
        core.tuning.anime_list = nowhere.clone();
        core.tuning.wikidata = nowhere.clone();
        tune(core);
    })
    .await;
    let addon = FakeAddon::start(manifest("one")).await;
    let videos = VideoServer::start().await;
    let link = videos.set("/video.mkv", File::Video { size: 9000 });
    let movie = json!({"meta": {"id": "tt1", "type": "movie", "name": "A movie"}});
    addon.set("/meta/movie/tt1.json", Answer::Json(movie));
    let mut episodes = vec![(0, 1, -900)];
    episodes.extend((1..=2).flat_map(|s| (1..=3).map(move |e| (s, e, -500 + s * 10 + e))));
    episodes.push((3, 1, 10));
    let listed: Vec<_> = episodes
        .iter()
        .map(|(season, episode, days)| {
            json!({"id": format!("tt9:{season}:{episode}"), "season": season, "episode": episode,
                "title": format!("Episode {season}.{episode}"), "released": date(*days)})
        })
        .collect();
    let series = json!({"meta": {"id": "tt9", "type": "series", "name": "A series",
        "videos": listed}});
    addon.set("/meta/series/tt9.json", Answer::Json(series));
    let source = |name: String| json!({"streams": [{"name": "s", "url": link, "behaviorHints": {"filename": name}}]});
    addon.set(
        "/stream/movie/tt1.json",
        Answer::Json(source("Movie.2024.1080p.mkv".to_owned())),
    );
    for (season, episode, _) in episodes {
        addon.set(
            &format!("/stream/series/tt9%3A{season}%3A{episode}.json"),
            Answer::Json(source(format!("Show.S{season:02}E{episode:02}.1080p.mkv"))),
        );
    }
    backend.add(&addon.link).await;
    Stage {
        backend,
        addon,
        videos,
    }
}

impl Stage {
    pub async fn play(&self, kind: &str, video_id: &str) -> Player<'_> {
        let body = json!({"type": kind, "video_id": video_id});
        let (status, playback) = self.backend.call(Method::POST, "/v1/play", body).await;
        assert_eq!(status, StatusCode::OK, "{playback}");
        Player::of(&self.backend, playback)
    }

    /// The server of the videos loses the one every source leads to.
    pub fn kill_video(&self) {
        self.videos.set("/video.mkv", File::Status(410));
    }

    pub fn other_video(&self) -> String {
        self.videos.set("/other.mkv", File::Video { size: 8000 })
    }

    /// As if the links already found had become old.
    pub async fn forget_links(&self) {
        self.backend.core.forget_links();
    }

    /// Watches a video of one hour to its end.
    pub async fn finish(&self, kind: &str, video_id: &str) {
        let mut player = self.play(kind, video_id).await;
        let progress = player.watch(0, HOUR).await;
        assert_eq!(progress["finished"], true, "{progress}");
        player.stop().await;
    }

    pub async fn state(&self, kind: &str, id: &str) -> Value {
        self.backend.get(&format!("/v1/state/{kind}/{id}")).await
    }

    /// `kind video position` of each title of "continue".
    pub async fn continued(&self) -> Vec<String> {
        let list = self.backend.get("/v1/continue").await;
        let line = |item: &Value| {
            let action = &item["action"];
            let kind = action["kind"].as_str().unwrap();
            let video = action["video_id"].as_str().unwrap();
            match action["position_ms"].as_u64() {
                Some(ms) => format!("{kind} {video} {}", ms / 1000),
                None => format!("{kind} {video}"),
            }
        };
        list.as_array().unwrap().iter().map(line).collect()
    }

    pub async fn send(&self, method: Method, path: &str, body: Value) -> Value {
        let (status, body) = self.backend.call(method, path, body).await;
        assert!(status.is_success(), "{path}: {status} {body}");
        body
    }
}

/// A player that behaves as the guide asks, with one message a minute.
pub struct Player<'a> {
    pub backend: &'a Backend,
    pub session: String,
    pub playback: Value,
    pub n: u32,
    at: u64,
}

impl<'a> Player<'a> {
    pub fn of(backend: &'a Backend, playback: Value) -> Self {
        Self {
            backend,
            session: playback["session_id"].as_str().unwrap().to_owned(),
            playback,
            n: 0,
            at: 0,
        }
    }

    /// The viewer moves the mouse.
    pub async fn touch(&mut self) {
        self.n += 1;
        let beat = json!({"n": self.n, "at_ms": self.at, "position_ms": MINUTE,
            "state": "playing", "touched": true});
        let path = format!("/v1/sessions/{}/progress", self.session);
        let (status, _) = self.backend.call(Method::POST, &path, beat).await;
        assert_eq!(status, StatusCode::OK);
    }

    pub async fn say(&mut self, position: u64, state: &str) -> Value {
        self.n += 1;
        let beat = json!({"n": self.n, "at_ms": self.at, "position_ms": position,
            "duration_ms": HOUR, "state": state});
        let path = format!("/v1/sessions/{}/progress", self.session);
        let (status, progress) = self.backend.call(Method::POST, &path, beat).await;
        assert_eq!(status, StatusCode::OK, "{progress}");
        progress
    }

    /// Jumps to `from`, then plays to `to`.
    pub async fn watch(&mut self, from: u64, to: u64) -> Value {
        let mut position = from;
        let mut progress = self.say(position, "playing").await;
        while position < to {
            let step = MINUTE.min(to - position);
            position += step;
            self.at += step;
            progress = self.say(position, "playing").await;
        }
        progress
    }

    pub async fn stop(self) {
        let path = format!("/v1/sessions/{}/stop", self.session);
        let (status, body) = self.backend.call(Method::POST, &path, json!({})).await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }
}
