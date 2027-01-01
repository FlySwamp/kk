//! The player: finds a version, plays it, tells the backend where the user is, and goes on with the
//! next episode. What it draws is in `view`.

mod bar;
mod hdr;
mod live;
mod mini;
mod mpv;
mod panels;
mod press;
mod scout;
mod tracks;
mod video;
mod view;

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet, VecDeque};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use film_core::catalog::content::{Meta, SPORT};
use film_core::error::{Code, Error, Result};
use film_core::playback::next::{Next, Skip, ToSkip};
use film_core::playback::people::Sharing;
use film_core::playback::play::{PlayRequest, Playback, Tracks};
use film_core::playback::sources::SourceKind;
use film_core::playback::subtitles::Subtitles;
use film_core::playback::timing::Timing;
use film_core::services::skip::{Chapter, SegmentKind};
use film_core::user::settings::SUBTITLE_LANGUAGES;
use film_core::watching::progress::{Beat, PlayerState};
use gpui_kit::*;
use serde_json::json;
use windows::Win32::System::Power::{
    ES_CONTINUOUS, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED, SetThreadExecutionState,
};

use self::bar::Scrub;
use self::hdr::Screen;
pub use self::hdr::settle;
use self::live::Day;
use self::mini::Mini;
use self::mpv::Event;
use self::panels::Panel;
use self::press::Press;
use self::scout::Scout;
use self::tracks::{Start, Track, Voice};
use self::video::Video;
#[cfg(feature = "driver")]
pub use self::video::handle;
pub use self::view::KEYS;
use crate::engine::{Engine, ask, engine, get_ready};
use crate::prefs::{self, Prefs, prefs};
use crate::ui::Scroll;
use crate::versions::{Chosen, Versions};
use crate::words;

/// The backend wants to hear from us this often.
const BEAT: Duration = Duration::from_secs(10);
/// The controls go away after this without a move.
const AWAKE: Duration = Duration::from_secs(3);
/// A version that shows nothing after this is left for the next one.
const PATIENCE: Duration = Duration::from_secs(25);
/// A link of a match that works shows its picture in a second or two.
const LIVE_PATIENCE: Duration = Duration::from_secs(12);
/// The sound may come before the picture: it is looked for again after this.
const NO_PICTURE_YET: Duration = Duration::from_millis(20);
/// The one the user chose has more time.
const CHOSEN_PATIENCE: Duration = Duration::from_secs(40);
/// Files of subtitles tried when the first one was made for another video.
const OTHERS: usize = 4;
/// Versions tried by themselves before asking the user.
const TRIES: usize = 4;
/// Versions without any voice the user understands that are left for another one.
const FOREIGN: usize = 2;
/// mpv surely still holds this much of what was just played.
const BEHIND: u64 = 30_000;
/// The mouse rests at a place of the bar for this long before it is read.
const POINTED: Duration = Duration::from_millis(60);
/// A video from a link holds this much in advance before the second player reads the same link.
const MARGIN: u64 = 10_000;
/// The second player goes away after this: it holds up to 150 MB, and a connection.
const REST: Duration = Duration::from_secs(30);
/// Times a video that was cut is opened again before another version.
const CUTS: u32 = 8;
/// A live video that ends twice within this is over.
const OVER: Duration = Duration::from_secs(10 * 60);
/// Seconds after which a live video that waits for its next part is opened again.
const FROZEN: u32 = 20;
/// A film that stops further from its end than this was cut.
const REAL_END: u64 = 30_000;
/// Between two of them.
const CUT: Duration = Duration::from_secs(3);
/// A screen stays black for about this long after its HDR changed.
const BLACK: Duration = Duration::from_millis(1500);
/// Lines from which a video is sharp enough by itself.
const SHARP: u32 = 1300;
/// A live video needs this much in advance not to stop.
const LIVE_EDGE: u64 = 4000;
const NOTE: Duration = Duration::from_secs(5);
/// The next episode is looked for this long before the end.
const NEARLY: u64 = 5 * 60 * 1000;

/// What to play.
#[derive(Debug, Clone, PartialEq)]
pub struct Ask {
    pub kind: String,
    pub title_id: String,
    pub video_id: String,
    /// Exactly this version.
    pub source_id: Option<String>,
    /// On now, as on television: no beginning, no end, nothing to follow.
    pub live: bool,
    /// Said until the page of the title is there.
    pub name: String,
}

impl Ask {
    pub fn request(&self) -> PlayRequest {
        PlayRequest {
            title_id: Some(self.title_id.clone()),
            source_id: self.source_id.clone(),
            // mpv follows a link anywhere, even inside the home network. The backend does not.
            relay: true,
            ..PlayRequest::new(&self.kind, &self.video_id)
        }
    }
}

/// What the button that skips a part does.
enum Onward {
    /// To this place, and what the button says.
    To(u64, String),
    Next,
}

enum Phase {
    /// The backend looks for a version that answers.
    Finding,
    /// Start again where the user stopped, at this position?
    Asking(u64),
    /// The player opens it.
    Opening,
    Playing,
    Failed(Error),
}

/// Asks Windows to leave the screen on. mpv does it only for a window of its own.
#[derive(Default)]
struct AwakeScreen(bool);

impl AwakeScreen {
    fn set(&mut self, on: bool) {
        if std::mem::replace(&mut self.0, on) != on {
            let asked = match on {
                true => ES_CONTINUOUS | ES_DISPLAY_REQUIRED | ES_SYSTEM_REQUIRED,
                false => ES_CONTINUOUS,
            };
            // SAFETY: only tells Windows, for this thread, which lives as long as the program.
            unsafe { SetThreadExecutionState(asked) };
        }
    }
}

/// A few words in the corner, and what `Undo` goes back to.
struct Note {
    text: String,
    undo: Option<u64>,
    _gone: Task<()>,
}

pub struct Player {
    engine: Arc<Engine>,
    wanted: Ask,
    focus: FocusHandle,
    video: Option<Video>,
    phase: Phase,
    meta: Option<Arc<Meta>>,
    playback: Option<Playback>,
    /// Versions the player could not read.
    excluded: Vec<String>,
    /// Those of them that only speak languages nobody asked for: better than nothing.
    foreign: Vec<String>,
    /// Times a live video was cut and opened again.
    cuts: u32,
    /// The live video said that it is over.
    ended_at: Option<Instant>,
    /// Seconds that a live video waits for its next part.
    frozen: u32,
    /// Alive as long as somebody waits for the version that is looked for.
    search: Arc<()>,
    /// Where to begin, instead of what the backend says.
    begin_at: Option<u64>,
    /// The page where an addon wants to see that the user is a person.
    check: Option<String>,
    /// It is open in the browser: the video is looked for again when the user is back.
    checking: bool,

    position: u64,
    duration: u64,
    /// Loaded in advance, up to this position.
    ahead: u64,
    paused: bool,
    waiting: bool,
    waits_since: Instant,
    volume: f64,
    muted: bool,
    speed: f64,
    /// Width of the picture for a height of one.
    ratio: f64,
    /// Ends of the part to repeat that are chosen: none, its start, both.
    repeat: u8,
    /// Of the voice and of the subtitles, in seconds.
    delays: [f64; 2],
    tracks: Vec<Track>,
    /// They are those of this video, not of the one before.
    listed: bool,
    subtitles: Option<Subtitles>,
    /// What the backend did to the time of each file of subtitles, by address.
    timings: HashMap<String, Timing>,
    /// Files of subtitles left by themselves: they were made for another video.
    left: usize,
    /// The first voice and subtitles were chosen for this video.
    chosen: bool,

    segments: Vec<ToSkip>,
    /// Of the file, until the backend knows them.
    chapters: Vec<Chapter>,
    /// Where the part we are in starts, and since when.
    part: Option<(u64, Instant)>,
    /// Parts the user came back to: never skipped by themselves again.
    kept: Vec<u64>,
    next: Option<Next>,
    /// The card of the next episode is on screen since.
    offered: Option<Instant>,
    refused: bool,
    sharing: Option<Sharing>,
    note: Option<Note>,

    panel: Option<Panel>,
    panel_scroll: Entity<Scroll>,
    /// Of the languages, inside their panel, then of the files in one language.
    list_scroll: Entity<Scroll>,
    files_scroll: Entity<Scroll>,
    /// Every language of subtitles is listed, not only those that matter.
    all_subtitles: bool,
    /// The same for the settings of the picture.
    all_picture: bool,
    /// The language that was on screen when the panel opened.
    first_subtitles: Option<String>,
    /// Languages the user reads, best first.
    reads: Vec<String>,
    /// Where the button of each panel is.
    places: Rc<RefCell<HashMap<Panel, Bounds<Pixels>>>>,
    /// Megabytes received in each of the last seconds.
    history: VecDeque<f32>,
    /// Where mpv was told to write the subtitles, in hundredths of the picture.
    lifted: Option<f32>,
    /// Where the title and the buttons are, for the subtitles.
    title_at: Rc<Cell<Bounds<Pixels>>>,
    buttons_at: Rc<Cell<Bounds<Pixels>>>,
    /// Only for a match: what is on today.
    day: Day,
    asking_day: Task<()>,
    versions: Option<(Entity<Versions>, Subscription)>,
    season: Option<u32>,
    /// The episodes the user watched, or began.
    seen: HashSet<String>,
    stats: Vec<(&'static str, String)>,
    awake: bool,
    colors: [i32; 3],
    timeline: Rc<Scrub>,
    scout: Option<Scout>,
    looking: Task<()>,
    on_top: bool,
    mini: Mini,
    press: Press,
    /// Lines of the video, and whether it is HDR. Zero until it is known.
    lines: u32,
    hdr: bool,
    /// HDR of the screen, on or off. `None` when it has none.
    screen_hdr: Option<bool>,
    /// What the NVIDIA card does to the picture, as mpv writes it.
    filter: &'static str,
    /// A screen that KK changed, and how it was.
    found: Option<(Screen, bool)>,
    switching: Task<()>,
    quiet_mouse: view::QuietMouse,
    awake_screen: AwakeScreen,
    /// The file of subtitles KK asked last by itself, for this video.
    adding: Option<String>,

    /// Of this playback, for the backend.
    began: Instant,
    beats: u32,
    touched: bool,

    asking: Task<()>,
    asking_subtitles: Task<()>,
    asking_segments: Task<()>,
    telling_chapters: Task<()>,
    asking_next: Task<()>,
    asking_sharing: Task<()>,
    asking_stats: Task<()>,
    opening: Task<()>,
    seeing: Task<()>,
    listing: Task<()>,
    sleeping: Task<()>,
    _ticking: Task<()>,
    asking_check: Task<()>,
    _watching: [Subscription; 2],
}

impl Player {
    pub fn new(wanted: Ask, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut options = options(prefs(cx));
        // What the graphics card needs to draw a video, made once: 0.17 s less at each start.
        let shaders = engine(cx).folder.join("shaders");
        if let Some(folder) = shaders.to_str() {
            options.push(("gpu-shader-cache-dir", folder));
        }
        let (video, trouble) = match Video::open(&options, window, cx) {
            Ok((video, mut events)) => {
                cx.spawn_in(window, async move |this, cx| {
                    while let Some(event) = events.recv().await {
                        let heard = this.update_in(cx, |this, window, cx| {
                            this.happened(event, window, cx);
                        });
                        if heard.is_err() {
                            return;
                        }
                    }
                })
                .detach();
                (Some(video), None)
            }
            Err(error) => (None, Some(error)),
        };
        let ticking = cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                if this.update_in(cx, Self::tick).is_err() {
                    return;
                }
            }
        });
        let on_prefs = cx.observe_global::<Prefs>(|this, cx| this.apply_prefs(cx));
        let on_return = cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() && this.checking {
                this.try_again(cx);
            }
        });
        let mut player = Self {
            engine: engine(cx),
            wanted,
            focus: cx.focus_handle(),
            video,
            phase: Phase::Finding,
            meta: None,
            playback: None,
            excluded: Vec::new(),
            foreign: Vec::new(),
            cuts: 0,
            ended_at: None,
            frozen: 0,
            search: Arc::default(),
            begin_at: None,
            check: None,
            checking: false,
            position: 0,
            duration: 0,
            ahead: 0,
            paused: false,
            waiting: false,
            waits_since: Instant::now(),
            volume: f64::from(prefs(cx).number(prefs::VOLUME)),
            muted: false,
            speed: 1.,
            ratio: 16. / 9.,
            repeat: 0,
            delays: [0.; 2],
            tracks: Vec::new(),
            listed: false,
            subtitles: None,
            timings: HashMap::new(),
            left: 0,
            chosen: false,
            segments: Vec::new(),
            chapters: Vec::new(),
            part: None,
            kept: Vec::new(),
            next: None,
            offered: None,
            refused: false,
            sharing: None,
            note: None,
            panel: None,
            panel_scroll: cx.new(|_| Scroll::default()),
            list_scroll: cx.new(|_| Scroll::default()),
            files_scroll: cx.new(|_| Scroll::default()),
            all_subtitles: false,
            all_picture: false,
            first_subtitles: None,
            reads: Vec::new(),
            places: Rc::default(),
            history: VecDeque::new(),
            lifted: None,
            title_at: Rc::default(),
            buttons_at: Rc::default(),
            day: None,
            asking_day: Task::ready(()),
            versions: None,
            seen: HashSet::new(),
            season: None,
            stats: Vec::new(),
            awake: true,
            colors: [0; 3],
            timeline: Rc::default(),
            scout: None,
            looking: Task::ready(()),
            on_top: false,
            mini: Mini::default(),
            press: Press::default(),
            lines: 0,
            hdr: false,
            screen_hdr: None,
            filter: "",
            found: None,
            switching: Task::ready(()),
            quiet_mouse: view::QuietMouse::default(),
            awake_screen: AwakeScreen::default(),
            adding: None,
            began: Instant::now(),
            beats: 0,
            touched: false,
            asking: Task::ready(()),
            asking_subtitles: Task::ready(()),
            asking_segments: Task::ready(()),
            telling_chapters: Task::ready(()),
            asking_next: Task::ready(()),
            asking_sharing: Task::ready(()),
            asking_stats: Task::ready(()),
            opening: Task::ready(()),
            seeing: Task::ready(()),
            listing: Task::ready(()),
            sleeping: Task::ready(()),
            _ticking: ticking,
            asking_check: Task::ready(()),
            _watching: [on_prefs, on_return],
        };
        player.apply_prefs(cx);
        match trouble {
            Some(error) => player.phase = Phase::Failed(error),
            None => player.find(false, cx),
        }
        let (kind, id) = (player.wanted.kind.clone(), player.wanted.title_id.clone());
        // Kept by the page the user comes from: here at once.
        let title = ask(
            cx,
            |core| async move { core.meta(&kind, &id).await },
            |this, meta, _| this.meta = meta.ok(),
        );
        title.detach();
        if player.wanted.live {
            player.follow_day(cx);
        }
        player.wake(cx);
        player
    }

    fn set(&self, name: &str, value: impl ToString) {
        if let Some(video) = &self.video {
            video.set(name, value);
        }
    }

    /// Only KK changes it: what mpv would say comes late, and would undo what the hand does now.
    fn set_speed(&mut self, speed: f64) {
        self.speed = speed;
        self.set("speed", speed);
    }

    fn command(&self, words: &[&str]) {
        if let Some(video) = &self.video {
            video.command(words);
        }
    }

    /// mpv would answer nothing else until the file is there, which takes seconds.
    fn add_subtitles(&self, file: &[&str]) {
        self.command(&[&["async", "sub-add"], file].concat());
    }

    // ---- Finding and opening a version ----

    fn find(&mut self, by_itself: bool, cx: &mut Context<Self>) {
        self.phase = Phase::Finding;
        let request = PlayRequest {
            exclude: self.excluded.clone(),
            autoplay: by_itself,
            ..self.wanted.request()
        };
        self.search = Arc::default();
        let waits = Arc::downgrade(&self.search);
        self.asking = ask(
            cx,
            move |core| async move {
                let playback = core.play(&request).await?;
                if waits.upgrade().is_none() {
                    // The player was closed meanwhile: nothing goes on being received.
                    let _ = core.stop(&playback.session_id, None).await;
                }
                Ok(playback)
            },
            Self::found,
        );
        cx.notify();
    }

    fn found(&mut self, playback: Result<Playback>, cx: &mut Context<Self>) {
        let playback = match playback {
            Ok(playback) => playback,
            Err(error) if (1..CUTS).contains(&self.cuts) => return self.cut(&error.message, cx),
            // The one the user chose does not start: another as good, not a dead end.
            Err(_) if self.wanted.source_id.is_some() => {
                self.cuts = 0;
                self.excluded.extend(self.wanted.source_id.take());
                self.say("Trying another version", None, cx);
                return self.find(false, cx);
            }
            // Nothing speaks a language of the user: the first one after all.
            Err(_) if !self.foreign.is_empty() => {
                let first = self.foreign.remove(0);
                self.excluded.retain(|id| *id != first);
                self.wanted.source_id = Some(first);
                return self.find(false, cx);
            }
            Err(error) => {
                self.cuts = 0;
                self.phase = Phase::Failed(error);
                return self.look_for_check(cx);
            }
        };
        crate::mark("version found");
        let resume = playback.resume.clone();
        self.playback = Some(playback);
        // The list says which one is playing.
        self.versions = None;
        if self.panel == Some(Panel::Version) {
            self.show_versions(cx);
        }
        self.began = Instant::now();
        self.beats = 0;
        match (self.begin_at.take(), resume) {
            (Some(at), _) => self.open(at, cx),
            (None, Some(resume)) if resume.ask => self.phase = Phase::Asking(resume.position_ms),
            (None, resume) => self.open(resume.map_or(0, |resume| resume.position_ms), cx),
        }
    }

    /// Nothing plays: perhaps because an addon waits for the user to show that they are a person.
    fn look_for_check(&mut self, cx: &mut Context<Self>) {
        let (kind, video) = (self.wanted.kind.clone(), self.wanted.video_id.clone());
        self.asking_check = ask(
            cx,
            |core| async move { core.human_check(&kind, &video).await },
            |this, page, _| this.check = page.ok().flatten(),
        );
    }

    fn try_again(&mut self, cx: &mut Context<Self>) {
        self.excluded.clear();
        self.foreign.clear();
        self.wanted.source_id = None;
        (self.check, self.checking) = (None, false);
        self.forget_answers();
        self.find(false, cx);
    }

    /// The links of a match do not last: the addons are asked again.
    fn forget_answers(&self) {
        if self.wanted.kind == SPORT {
            let now = tokio::time::Instant::now();
            self.engine.core.forget_hunt(&self.wanted.request(), now);
        }
    }

    fn open(&mut self, at: u64, cx: &mut Context<Self>) {
        let Some(playback) = &self.playback else {
            return;
        };
        self.phase = Phase::Opening;
        self.seeing = Task::ready(());
        self.position = at;
        (self.chosen, self.listed) = (false, false);
        self.adding = None;
        let address = self.engine.address_of(&playback.url);
        // A test plays its own video, without waiting for anybody.
        #[cfg(feature = "driver")]
        let address = std::env::var("KK_VIDEO").unwrap_or(address);
        // Even zero would take a live video back to the oldest part the server keeps.
        let start = match at {
            0 => "start=none".to_owned(),
            at => format!("start={:.3}", at as f64 / 1000.),
        };
        if std::mem::take(&mut self.repeat) > 0 {
            self.set("ab-loop-a", "no");
            self.set("ab-loop-b", "no");
        }
        self.command(&["loadfile", &address, "replace", "-1", &start]);
        self.set("pause", "no");
        let live = self.wanted.live;
        // Live comes drop by drop: one longer wait rather than a stop every few seconds.
        self.set("cache-pause-wait", if live { 4 } else { 1 });
        // A film further back is read again from the disk, in a tenth of a second. Live is not on the
        // disk: a few minutes of it, to see a goal again.
        self.set(
            "demuxer-max-back-bytes",
            if live { "250MiB" } else { "50MiB" },
        );
        // Television still sends half pictures.
        self.set("deinterlace", if live { "auto" } else { "no" });
        let patience = match self.wanted.source_id {
            _ if live => LIVE_PATIENCE,
            Some(_) => CHOSEN_PATIENCE,
            None => PATIENCE,
        };
        self.opening = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(patience).await;
            let _ = this.update(cx, |this, cx| {
                if matches!(this.phase, Phase::Opening) {
                    this.broken("it does not start".to_owned(), cx);
                }
            });
        });
        if !self.wanted.live {
            self.load_subtitles(cx);
        }
        cx.notify();
    }

    /// The player cannot go on with this version.
    fn broken(&mut self, reason: String, cx: &mut Context<Self>) {
        // A link that never showed anything was not cut: another one.
        let was_live = self.wanted.live && matches!(self.phase, Phase::Playing);
        match was_live || self.cuts > 0 {
            true => self.cut(&reason, cx),
            false => self.unreadable(reason, cx),
        }
    }

    /// Asked at once: mpv tells about the new tracks after everything else, and says nothing when they
    /// look like those of the video before.
    fn list_tracks(&mut self, cx: &mut Context<Self>) {
        let Some(video) = &self.video else { return };
        let read = video.read(vec!["track-list"]);
        self.listing = cx.spawn(async move |this, cx| {
            let Ok(list) = read.await else { return };
            let _ = this.update(cx, |this, cx| {
                this.tracks = tracks::read(list.iter().flatten().next().map_or("", String::as_str));
                this.listed = true;
                this.choose_tracks(cx);
                cx.notify();
            });
        });
    }

    /// Something plays. A video with no picture, only its sound, would be a black screen that says
    /// nothing: the words stay until the first picture.
    fn wait_for_picture(&mut self, cx: &mut Context<Self>) {
        self.seeing = cx.spawn(async move |this, cx| {
            loop {
                let asked = this.update(cx, |this, cx| {
                    if this.listed && !this.tracks.iter().any(|t| t.kind == "video") {
                        this.broken("there is no picture, only sound".to_owned(), cx);
                        return None;
                    }
                    let video = this.video.as_ref()?;
                    // Read, and still wanted: mpv leaves a video that it cannot draw.
                    let names = vec!["video-params/h", "current-tracks/video/id"];
                    Some((video.read(names), this.listed))
                });
                let Ok(Some((answer, listed))) = asked else {
                    return;
                };
                if answer
                    .await
                    .is_ok_and(|both| listed && both.iter().all(Option::is_some))
                {
                    let _ = this.update(cx, Self::showing);
                    return;
                }
                cx.background_executor().timer(NO_PICTURE_YET).await;
            }
        });
    }

    fn showing(&mut self, cx: &mut Context<Self>) {
        if !matches!(self.phase, Phase::Opening) {
            return;
        }
        crate::mark("picture");
        self.phase = Phase::Playing;
        self.opening = Task::ready(());
        self.tell();
        if !self.wanted.live {
            self.load_next(cx);
        }
        cx.notify();
    }

    /// The link was cut, and often comes back: the same video again, at the same place.
    fn cut(&mut self, reason: &str, cx: &mut Context<Self>) {
        if self.cuts >= CUTS {
            self.cuts = 0;
            return self.unreadable(reason.to_owned(), cx);
        }
        self.cuts += 1;
        if self.cuts > 1 {
            self.forget_answers();
        }
        self.finish_playback();
        self.waiting = false;
        self.begin_at = (self.position > 0 && !self.wanted.live).then_some(self.position);
        self.say("Connecting again", None, cx);
        self.phase = Phase::Finding;
        let wait = if self.cuts > 1 { CUT } else { Duration::ZERO };
        self.asking = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(wait).await;
            let _ = this.update(cx, |this, cx| this.find(false, cx));
        });
    }

    /// Back to what happens now.
    fn go_live(&mut self, cx: &mut Context<Self>) {
        let now = self.ahead.saturating_sub(LIVE_EDGE) as f64 / 1000.;
        self.command(&["seek", &format!("{now:.3}"), "absolute"]);
        self.set("pause", "no");
        self.wake(cx);
    }

    /// Seconds behind what happens now. `None` when so close that nobody can tell.
    fn behind(&self) -> Option<u64> {
        let behind = self.ahead.saturating_sub(self.position);
        (behind > LIVE_EDGE * 4).then_some(behind / 1000)
    }

    /// This version does not play: the next best one, at the same place.
    fn unreadable(&mut self, reason: String, cx: &mut Context<Self>) {
        self.scout = None;
        let Some(playback) = self.playback.take() else {
            return;
        };
        self.leave(&playback.session_id);
        self.command(&["stop"]);
        self.excluded.push(playback.source.id.clone());
        self.wanted.source_id = None;
        if self.excluded.len() - self.foreign.len() >= TRIES {
            self.phase = Phase::Failed(Error::new(Code::AllSourcesFailed, reason));
            cx.notify();
            return;
        }
        self.begin_at = (self.position > 0 && !self.wanted.live).then_some(self.position);
        let says = match self.wanted.live {
            true => "Trying the next link",
            false => "Trying the next version",
        };
        self.say(says, None, cx);
        self.find(false, cx);
    }

    /// This version only speaks languages nobody asked for: another one.
    fn leave_foreign(&mut self, cx: &mut Context<Self>) {
        let Some(playback) = &self.playback else {
            return;
        };
        let id = playback.source.id.clone();
        self.foreign.push(id.clone());
        self.excluded.push(id);
        self.finish_playback();
        self.begin_at = (self.position > 0).then_some(self.position);
        self.say("Another language. Trying the next version", None, cx);
        self.find(false, cx);
    }

    /// Plays a version chosen by the user, without losing the place.
    fn change_version(&mut self, source_id: String, cx: &mut Context<Self>) {
        self.finish_playback();
        self.panel = None;
        self.versions = None;
        self.wanted.source_id = Some(source_id);
        self.begin_at = (self.position > 0 && !self.wanted.live).then_some(self.position);
        self.find(false, cx);
    }

    fn play_episode(
        &mut self,
        video_id: String,
        source_id: Option<String>,
        by_itself: bool,
        cx: &mut Context<Self>,
    ) {
        self.finish_playback();
        self.wanted.video_id = video_id;
        self.wanted.source_id = source_id;
        self.excluded.clear();
        self.foreign.clear();
        self.panel = None;
        self.versions = None;
        self.segments.clear();
        self.chapters.clear();
        self.part = None;
        self.kept.clear();
        self.next = None;
        self.offered = None;
        self.refused = false;
        self.subtitles = None;
        // What was asked for the episode before would come into this one.
        for asked in [
            &mut self.asking_subtitles,
            &mut self.asking_segments,
            &mut self.asking_next,
            &mut self.telling_chapters,
        ] {
            *asked = Task::ready(());
        }
        self.timings.clear();
        self.left = 0;
        self.sharing = None;
        self.tracks.clear();
        (self.position, self.duration, self.ahead) = (0, 0, 0);
        self.find(by_itself, cx);
    }

    fn finish_playback(&mut self) {
        self.scout = None;
        if let Some(playback) = self.playback.take() {
            self.leave(&playback.session_id);
        }
        self.command(&["stop"]);
    }

    /// Written even when the program is closing.
    fn leave(&mut self, session: &str) {
        let last = self.beat(PlayerState::Stopped);
        let (core, session) = (self.engine.core.clone(), session.to_owned());
        // A session the backend already closed: nothing to add.
        self.engine
            .write(async move { core.stop(&session, last.as_ref()).await });
    }

    // ---- What the backend must know ----

    /// `None` as long as nothing was shown.
    fn beat(&mut self, state: PlayerState) -> Option<Beat> {
        if self.duration == 0 || self.wanted.live {
            return None;
        }
        self.beats += 1;
        Some(Beat {
            n: self.beats,
            at_ms: self.began.elapsed().as_millis() as u64,
            position_ms: self.position,
            duration_ms: self.duration,
            state,
            speed: self.speed,
            touched: std::mem::take(&mut self.touched),
        })
    }

    fn tell(&mut self) {
        let state = match self.paused {
            true => PlayerState::Paused,
            false => PlayerState::Playing,
        };
        self.tell_state(state);
    }

    fn tell_state(&mut self, state: PlayerState) {
        let Some(beat) = self.beat(state) else { return };
        let Some(playback) = &self.playback else {
            return;
        };
        let (core, session) = (self.engine.core.clone(), playback.session_id.clone());
        // Each one holds the whole truth: one that is lost is made up for by the next.
        self.engine
            .write(async move { core.progress(&session, &beat).await });
    }

    // ---- What the player says ----

    fn happened(&mut self, event: Event, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            Event::Property(name, value) => self.property(&name, value, window, cx),
            Event::Loaded => {
                crate::mark("opened");
                if !self.wanted.live {
                    self.load_segments(cx);
                }
                self.list_tracks(cx);
            }
            Event::Restarted if matches!(self.phase, Phase::Opening) => self.wait_for_picture(cx),
            Event::Restarted => {
                crate::mark("picture");
                cx.notify();
            }
            Event::Finished | Event::Seeking => {}
            Event::Failed(reason) => self.broken(reason, cx),
        }
    }

    fn property(
        &mut self,
        name: &str,
        value: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let on = value.as_deref() == Some("yes");
        let number = value.as_deref().and_then(|v| v.parse::<f64>().ok());
        let ms = number.map(|seconds| (seconds.max(0.) * 1000.) as u64);
        match name {
            "time-pos" => {
                // Before the first picture, mpv still tells about the previous video.
                let (Some(ms), Phase::Playing) = (ms, &self.phase) else {
                    return;
                };
                let same_second = ms / 1000 == self.position / 1000;
                self.position = ms;
                let moved = self.reached(window, cx);
                if moved || (self.shows_controls() && !same_second) {
                    cx.notify();
                }
                return;
            }
            "duration" => {
                self.duration = ms.unwrap_or(self.duration);
                self.tell_chapters(cx);
            }
            "chapter-list" => {
                self.chapters = tracks::chapters(value.as_deref().unwrap_or_default());
                self.tell_chapters(cx);
            }
            "demuxer-cache-time" => {
                self.ahead = ms.unwrap_or_default();
                return;
            }
            "pause" => {
                if self.paused != on {
                    self.paused = on;
                    self.tell();
                }
            }
            "paused-for-cache" => {
                crate::mark(if on { "stall" } else { "flow" });
                if on && !self.waiting {
                    self.waits_since = Instant::now();
                    if let Some(session) = self.session() {
                        let core = self.engine.core.clone();
                        self.engine.spawn(async move { core.hurry(&session).await });
                    }
                }
                self.waiting = on;
            }
            "volume" => self.volume = number.unwrap_or(self.volume),
            "mute" => self.muted = on,
            "video-params/aspect" => self.ratio = number.unwrap_or(self.ratio),
            "video-params/gamma" => {
                let Some(gamma) = value else { return };
                self.hdr = matches!(&*gamma, "pq" | "hlg");
                self.screen_hdr = video::handle(window)
                    .and_then(Screen::of)
                    .and_then(Screen::hdr);
                // Never by itself for an ordinary video: the screen goes black for two seconds.
                let off = self.hdr && self.screen_hdr == Some(false);
                if off && prefs(cx).on(prefs::SCREEN_HDR) {
                    self.toggle_hdr(window, cx);
                }
                self.improve(cx);
            }
            "video-params/h" => {
                self.lines = number.unwrap_or_default() as u32;
                self.improve(cx);
            }
            "audio-delay" => self.delays[0] = number.unwrap_or_default(),
            "sub-delay" => self.delays[1] = number.unwrap_or_default(),
            "track-list" => {
                self.tracks = tracks::read(value.as_deref().unwrap_or_default());
                self.choose_tracks(cx);
                self.hear_timing(cx);
            }
            "eof-reached" if on && matches!(self.phase, Phase::Playing) => self.ended(window, cx),
            _ => return,
        }
        cx.notify();
    }

    /// What the NVIDIA card can do for this video, on this screen.
    fn improve(&mut self, cx: &App) {
        let prefs = prefs(cx);
        let sharpen = prefs.on(prefs::SHARPEN) && (1..SHARP).contains(&self.lines);
        let make_hdr = prefs.on(prefs::TRUE_HDR) && !self.hdr && self.screen_hdr == Some(true);
        let filter = nvidia(sharpen, make_hdr);
        if self.filter != filter {
            self.set("vf", filter);
            self.filter = filter;
        }
    }

    /// By the user: the next films do the same, until the user changes it again.
    fn choose_hdr(&mut self, window: &Window, cx: &mut Context<Self>) {
        let before = self.screen_hdr;
        self.toggle_hdr(window, cx);
        if let (true, Some(on)) = (self.screen_hdr != before, self.screen_hdr) {
            prefs::set(cx, prefs::SCREEN_HDR, Some(json!(on)));
            if !on {
                // Off for good: leaving the film does not turn it on again, which is a black screen.
                self.found = None;
            }
        }
    }

    fn toggle_hdr(&mut self, window: &Window, cx: &mut Context<Self>) {
        let screen = video::handle(window).and_then(Screen::of);
        let (Some(on), Some(screen)) = (self.screen_hdr, screen) else {
            return self.say("This screen has no HDR.", None, cx);
        };
        self.found.get_or_insert((screen, on));
        self.screen_hdr = Some(!on);
        self.improve(cx);
        let changed = screen.set(!on);
        if !self.paused {
            // Nothing is missed while the screen is black.
            self.set("pause", "yes");
            self.switching = cx.spawn(async move |this, cx| {
                let _ = changed.await;
                cx.background_executor().timer(BLACK).await;
                let _ = this.update(cx, |this, _| this.set("pause", "no"));
            });
        }
        self.say(if on { "HDR off" } else { "HDR on" }, None, cx);
    }

    /// The end of the video, by itself.
    fn ended(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.wanted.live {
            // A match that is over ends each time it is opened. A link that was cut does not.
            let before = self.ended_at.replace(Instant::now());
            if before.is_none_or(|before| before.elapsed() > OVER) {
                return self.cut("the live video was cut", cx);
            }
            self.finish_playback();
            let error = Error::new(Code::SessionGone, "the live video is over");
            self.phase = Phase::Failed(error);
            return cx.notify();
        }
        if self.duration.saturating_sub(self.position) > REAL_END {
            return self.cut("the video was cut", cx);
        }
        self.position = self.duration;
        self.tell_state(PlayerState::Ended);
        let next = self.next.as_ref();
        match next.filter(|next| next.episode.is_some()) {
            None => self.close(window, cx),
            Some(next) if next.countdown_ms.is_none() || self.refused => {
                // Only when the user asks: the card stays there.
                self.refused = false;
                self.offered.get_or_insert_with(Instant::now);
            }
            Some(_) => self.go_on(cx),
        }
    }

    /// Something to do at this position? `true` when what is on screen changes.
    fn reached(&mut self, _: &mut Window, cx: &mut Context<Self>) -> bool {
        let here = self
            .segment()
            .map(|part| (part.segment.start_ms, part.segment.end_ms, part.skip));
        let start = here.map(|(start, ..)| start);
        let entered = start != self.part.map(|(start, _)| start);
        if entered {
            self.part = start.map(|start| (start, Instant::now()));
        }
        if let Some((start, end, Skip::Automatic)) = here
            && !self.kept.contains(&start)
        {
            let what = self.segment().map(bar::segment_name).unwrap_or_default();
            self.kept.push(start);
            self.jump_to(end, cx);
            self.say(&format!("{what} skipped"), Some(start), cx);
            return true;
        }
        let shown = self.next.as_ref().and_then(|next| {
            next.episode.as_ref()?;
            next.show_at_ms
        });
        let due = shown.is_some_and(|at| self.position >= at) && !self.refused;
        if due != self.offered.is_some() {
            self.offered = due.then(Instant::now);
            return true;
        }
        entered
    }

    /// The part to skip we are in.
    fn segment(&self) -> Option<&ToSkip> {
        let at = self.position;
        self.segments.iter().find(|part| {
            let segment = &part.segment;
            // Credits in the first half are a mistake of whoever sent them.
            let real = segment.kind != SegmentKind::Credits || segment.start_ms > self.duration / 2;
            real && part.skip != Skip::Off && (segment.start_ms..segment.end_ms).contains(&at)
        })
    }

    /// Every second.
    fn tick(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        let watched = !self.paused && !matches!(self.phase, Phase::Failed(_) | Phase::Asking(_));
        self.awake_screen.set(watched);
        if self.playback.is_none() {
            return;
        }
        let playing = matches!(self.phase, Phase::Playing);
        let seconds = self.began.elapsed().as_secs();
        // It holds: older cuts do not count any more.
        if playing && seconds > 60 {
            self.cuts = 0;
        }
        if self.wanted.live {
            self.frozen = if playing && self.waiting {
                self.frozen + 1
            } else {
                0
            };
            if self.frozen >= FROZEN {
                self.frozen = 0;
                self.cut("the live video does not move", cx);
            }
            return;
        }
        // Paused too: the backend keeps the files of a video that somebody watches.
        if playing && seconds.is_multiple_of(BEAT.as_secs()) {
            self.tell();
        }
        if playing && self.duration.saturating_sub(self.position) < NEARLY {
            let ready = self
                .next
                .as_ref()
                .is_some_and(|n| n.ready || n.episode.is_none());
            if !ready && seconds.is_multiple_of(5) {
                self.load_next(cx);
            }
        }
        // The button that skips it goes away after a while.
        if self.part.is_some() {
            cx.notify();
        }
        // Nothing starts by itself behind an open panel.
        if self.offered.is_some() && self.panel.is_some() {
            self.offered = Some(Instant::now());
        }
        let countdown = self.next.as_ref().and_then(|next| next.countdown_ms);
        if let (Some(since), Some(countdown)) = (self.offered, countdown)
            && !self.paused
        {
            if since.elapsed().as_millis() as u64 >= countdown {
                self.go_on(cx);
            }
            cx.notify();
        }
        let torrent = self
            .playback
            .as_ref()
            .is_some_and(|playback| playback.source.kind == SourceKind::Torrent);
        if torrent && (self.waiting || !playing || self.panel == Some(Panel::Stats)) {
            self.load_sharing(cx);
        }
        if self.panel == Some(Panel::Stats) {
            self.load_stats(cx);
        }
    }

    /// The next episode starts by itself.
    fn go_on(&mut self, cx: &mut Context<Self>) {
        let next = self.next.as_ref().and_then(|next| next.episode.as_ref());
        if let Some(video) = next.map(|episode| episode.video_id.clone()) {
            self.play_episode(video, None, true, cx);
        }
    }

    // ---- What goes with the video ----

    /// Once for each video, as soon as both are known: its chapters say where the intro is.
    fn tell_chapters(&mut self, cx: &mut Context<Self>) {
        let Some(session) = self.session() else {
            return;
        };
        if self.duration == 0 || self.chapters.is_empty() || self.wanted.live {
            return;
        }
        let chapters = std::mem::take(&mut self.chapters);
        let duration = self.duration;
        self.telling_chapters = ask(
            cx,
            move |core| async move {
                core.set_chapters(&session, &chapters, duration);
                Ok(())
            },
            |this, _, cx| {
                this.load_segments(cx);
                this.load_next(cx);
            },
        );
    }

    fn load_segments(&mut self, cx: &mut Context<Self>) {
        let Some(session) = self.session() else {
            return;
        };
        self.asking_segments = ask(
            cx,
            move |core| async move { core.parts_to_skip(&session).await },
            |this, parts, _| this.segments = parts.unwrap_or_default(),
        );
    }

    fn load_next(&mut self, cx: &mut Context<Self>) {
        let Some(session) = self.session() else {
            return;
        };
        self.asking_next = ask(
            cx,
            move |core| async move { core.next(&session).await },
            |this, next, _| {
                this.next = next.ok().or(this.next.take());
                this.look_ahead();
            },
        );
    }

    /// Asks the addons about the next episode now: it is quicker when the user goes on early.
    fn look_ahead(&self) {
        let next = self.next.as_ref().and_then(|next| next.episode.as_ref());
        if let Some(episode) = next {
            let core = self.engine.core.clone();
            let (kind, video) = (self.wanted.kind.clone(), episode.video_id.clone());
            self.engine
                .spawn(async move { core.hunt(&kind, &video).await.map(|_| ()) });
        }
    }

    fn load_subtitles(&mut self, cx: &mut Context<Self>) {
        let Some(session) = self.session() else {
            return;
        };
        self.asking_subtitles = ask(
            cx,
            move |core| async move {
                let reads = core.settings().await?.list(SUBTITLE_LANGUAGES);
                Ok((reads, core.subtitles(&session).await?))
            },
            |this, found, cx| {
                if let Ok((reads, subtitles)) = found {
                    (this.reads, this.subtitles) = (reads, Some(subtitles));
                }
                this.choose_tracks(cx);
            },
        );
    }

    fn load_sharing(&mut self, cx: &mut Context<Self>) {
        let Some(session) = self.session() else {
            return;
        };
        self.asking_sharing = ask(
            cx,
            move |core| async move { core.sharing(&session).await },
            |this, sharing, _| this.sharing = sharing.ok(),
        );
    }

    fn load_stats(&mut self, cx: &mut Context<Self>) {
        let Some(video) = &self.video else { return };
        let read = video.read(panels::STATS.map(|(_, id)| id).to_vec());
        self.asking_stats = ask(
            cx,
            |_| async move {
                read.await
                    .map_err(|_| Error::new(Code::Internal, "no statistics"))
            },
            |this, stats, _| {
                let names = panels::STATS.map(|(name, _)| name).into_iter();
                let stats = names.zip(stats.unwrap_or_default());
                this.stats = stats
                    .filter_map(|(name, value)| Some((name, value.filter(|v| !v.is_empty())?)))
                    .collect();
                this.remember_speed();
            },
        );
    }

    fn remember_speed(&mut self) {
        let from_link = self.stats.iter().find(|(name, _)| *name == "Received");
        let from_link = from_link.and_then(|(_, bytes)| bytes.parse::<f32>().ok());
        let from_people = self
            .sharing
            .as_ref()
            .map(|sharing| sharing.bytes_per_second as f32);
        let bytes = from_people.or(from_link).unwrap_or_default();
        self.history.push_back(bytes / 1e6);
        while self.history.len() > panels::HISTORY {
            self.history.pop_front();
        }
    }

    fn session(&self) -> Option<String> {
        Some(self.playback.as_ref()?.session_id.clone())
    }

    /// The first voice and subtitles. Done once the video says what it holds; subtitles of the
    /// addons may come later.
    fn choose_tracks(&mut self, cx: &mut Context<Self>) {
        let Some(playback) = &self.playback else {
            return;
        };
        if !self.listed
            || self.tracks.is_empty()
            || (self.chosen && self.shown_subtitles().is_some())
        {
            return;
        }
        let wanted = playback.tracks.clone();
        if !self.chosen {
            match tracks::voice(&self.tracks, &playback.voices) {
                Voice::Found(id) => self.set("aid", id),
                Voice::Foreign
                    if self.wanted.source_id.is_none()
                        && !self.wanted.live
                        && self.foreign.len() < FOREIGN =>
                {
                    return self.leave_foreign(cx);
                }
                Voice::Foreign | Voice::Unknown => {}
            }
            let seconds = |ms: Option<i32>| f64::from(ms.unwrap_or_default()) / 1000.;
            self.set("audio-delay", seconds(wanted.audio_delay_ms));
            self.set("sub-delay", seconds(wanted.subtitles_delay_ms));
        }
        self.chosen = true;
        let language = wanted.subtitles.as_deref().unwrap_or("off");
        match tracks::start(&self.tracks, self.subtitles.as_ref(), language) {
            Start::Nothing => self.set("sid", "no"),
            Start::Inside(id) => self.set("sid", id),
            Start::Added(subtitle) => {
                let address = self.engine.address_of(&subtitle.url);
                // On its way, or it did not come: mpv tells about the tracks several times.
                if self.adding.as_ref() == Some(&address) {
                    return;
                }
                let name = subtitle.name.clone().unwrap_or_default();
                let language = subtitle.language.clone();
                self.add_subtitles(&[&address, "select", &name, &language]);
                self.adding = Some(address);
            }
        }
    }

    /// Once a file of subtitles is loaded. One made for another video leaves its place to the next of
    /// the same language, unless the user chose it.
    fn hear_timing(&mut self, cx: &mut Context<Self>) {
        let shown = self
            .shown_subtitles()
            .and_then(|track| track.address.clone());
        let Some(address) = shown.filter(|address| !self.timings.contains_key(address)) else {
            return;
        };
        let Some(timing) = self.session().and_then(|s| self.engine.core.timing(&s)) else {
            return;
        };
        self.timings.insert(address, timing);
        if timing == Timing::Strange && self.left < OTHERS {
            self.left += 1;
            // After the last try, the first one is back: it was the closest by its name.
            self.other_subtitles(self.left < OTHERS, cx);
        }
    }

    fn timing(&self) -> Option<Timing> {
        let address = self.shown_subtitles()?.address.as_ref()?;
        self.timings.get(address).copied()
    }

    fn shown_subtitles(&self) -> Option<&Track> {
        self.tracks.iter().find(|t| t.kind == "sub" && t.selected)
    }

    /// Kept for the whole series.
    fn keep_tracks(&mut self, audio: Option<String>, subtitles: Option<String>) {
        let Some(playback) = &mut self.playback else {
            return;
        };
        let before = playback.tracks.clone();
        playback.tracks = Tracks {
            audio: audio.or(before.audio),
            subtitles: subtitles.or(before.subtitles),
            audio_delay_ms: Some((self.delays[0] * 1000.).round() as i32).filter(|ms| *ms != 0),
            subtitles_delay_ms: Some((self.delays[1] * 1000.).round() as i32).filter(|ms| *ms != 0),
        };
        let (session, tracks) = (playback.session_id.clone(), playback.tracks.clone());
        let core = self.engine.core.clone();
        self.engine
            .write(async move { core.set_tracks(&session, &tracks).await });
    }

    // ---- What the user does ----

    /// Shows the controls for a moment.
    fn wake(&mut self, cx: &mut Context<Self>) {
        if !self.awake {
            self.awake = true;
            cx.notify();
        }
        self.quiet_mouse.set(false);
        self.sleeping = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(AWAKE).await;
            let _ = this.update(cx, |this, cx| {
                this.awake = false;
                this.quiet_mouse.set(!this.shows_controls());
                cx.notify();
            });
        });
    }

    fn shows_controls(&self) -> bool {
        self.awake || self.paused || self.panel.is_some() || !matches!(self.phase, Phase::Playing)
    }

    fn pause(&mut self, cx: &mut Context<Self>) {
        self.touched = true;
        self.set("pause", if self.paused { "no" } else { "yes" });
        self.wake(cx);
    }

    fn jump(&mut self, seconds: i64, cx: &mut Context<Self>) {
        if self.wanted.live {
            self.command(&["seek", &seconds.to_string(), "relative"]);
            return self.wake(cx);
        }
        let to = self.position as i64 + seconds * 1000;
        self.jump_to(to.max(0) as u64, cx);
    }

    /// The user points at this place: they want to see it, and may click there.
    fn look_at(&mut self, to: u64, cx: &mut Context<Self>) {
        if self.wanted.live || self.duration == 0 {
            return;
        }
        self.looking = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(POINTED).await;
            let _ = this.update(cx, |this, cx| this.send_scout(to, cx));
            cx.background_executor().timer(REST).await;
            let _ = this.update(cx, |this, _| this.scout = None);
        });
    }

    fn send_scout(&mut self, to: u64, cx: &mut Context<Self>) {
        let Some(playback) = &self.playback else {
            return;
        };
        // A link gives the second player what the first one does not get: the video comes first.
        let safe = (self.position + MARGIN).min(self.duration.saturating_sub(1000));
        if playback.source.kind != SourceKind::Torrent && self.ahead < safe {
            return;
        }
        let address = self.engine.address_of(&playback.url);
        let scout = self.scout.get_or_insert_with(|| {
            let scout = Scout::open(address);
            let mut news = scout.news();
            let drawing = cx.spawn(async move |this, cx| {
                while news.changed().await.is_ok() {
                    let _ = this.update(cx, |_, cx| cx.notify());
                }
            });
            drawing.detach();
            scout
        });
        scout.look_at(to);
    }

    fn is_at_hand(&self, to: u64) -> bool {
        (self.position.saturating_sub(BEHIND)..=self.ahead).contains(&to)
    }

    /// To where the user pointed on the bar. What is not there yet starts at the closest picture that
    /// stands alone: the exact one needs up to ten seconds of video before it.
    fn jump_near(&mut self, to: u64, cx: &mut Context<Self>) {
        let how = match self.is_at_hand(to) {
            true => "absolute",
            false => "absolute+keyframes",
        };
        self.jump_how(to, how, cx);
    }

    fn jump_to(&mut self, to: u64, cx: &mut Context<Self>) {
        self.jump_how(to, "absolute", cx);
    }

    fn jump_how(&mut self, to: u64, how: &str, cx: &mut Context<Self>) {
        if self.duration == 0 {
            return;
        }
        let to = to.min(self.duration.saturating_sub(1000));
        let back = to < self.position;
        crate::mark("jump");
        self.touched = true;
        // One message before, one after: what is jumped over does not count as watched.
        self.tell();
        self.position = to;
        self.tell();
        let seconds = format!("{:.3}", to as f64 / 1000.);
        self.command(&["seek", &seconds, how]);
        if back {
            // A part already skipped once is offered, not skipped by itself again.
            self.load_segments(cx);
            self.refused = false;
        }
        self.offered = None;
        self.wake(cx);
        cx.notify();
    }

    fn skip(&mut self, cx: &mut Context<Self>) {
        match self.onward() {
            Some(Onward::To(end, _)) => self.jump_to(end, cx),
            Some(Onward::Next) => self.play_next(cx),
            None => {}
        }
    }

    /// Where the button of the part we are in leads. After the credits there is a scene, or the next
    /// episode, or the end of the movie.
    fn onward(&self) -> Option<Onward> {
        let part = self.segment()?;
        let end = part.segment.end_ms;
        if part.segment.kind != SegmentKind::Credits {
            let name = bar::segment_name(part).to_lowercase();
            return Some(Onward::To(end, format!("Skip {name}")));
        }
        let scene = self.segments.iter().any(|other| {
            other.segment.kind == SegmentKind::AfterCredits && other.segment.start_ms == end
        });
        if scene {
            return Some(Onward::To(
                end,
                "Go to the scene after the credits".to_owned(),
            ));
        }
        let next = self.next.as_ref().and_then(|next| next.episode.as_ref());
        Some(match next {
            Some(_) => Onward::Next,
            None => Onward::To(end, "Skip credits".to_owned()),
        })
    }

    /// Pressed where a part begins, then where it ends, then to go on.
    fn repeat(&mut self, cx: &mut Context<Self>) {
        if self.wanted.live || !matches!(self.phase, Phase::Playing) {
            return;
        }
        // mpv goes through the same three steps, and knows the exact picture.
        self.command(&["ab-loop"]);
        self.repeat = (self.repeat + 1) % 3;
        let says = match self.repeat {
            1 => "Repeats from here. Press L at the end",
            2 => "Repeats. Press L to stop",
            _ => "Repeat off",
        };
        self.say(says, None, cx);
    }

    fn play_next(&mut self, cx: &mut Context<Self>) {
        let next = self.next.as_ref().and_then(|next| next.episode.clone());
        match next {
            Some(episode) => self.play_episode(episode.video_id, None, false, cx),
            None => self.say("There is no next episode.", None, cx),
        }
    }

    fn show_versions(&mut self, cx: &mut Context<Self>) {
        let playing = self.playback.as_ref();
        let request = PlayRequest {
            source_id: playing.map(|playback| playback.source.id.clone()),
            ..self.wanted.request()
        };
        let versions = cx.new(|cx| Versions::new(request, cx));
        let chosen = cx.subscribe(&versions, |this, _, chosen: &Chosen, cx| {
            this.change_version(chosen.0.clone(), cx);
        });
        self.versions = Some((versions, chosen));
    }

    /// Another episode was clicked: which version, while this one goes on.
    fn choose_episode(&mut self, video_id: String, cx: &mut Context<Self>) {
        let request = PlayRequest {
            source_id: None,
            video_id,
            ..self.wanted.request()
        };
        let versions = cx.new(|cx| Versions::new(request.clone(), cx));
        let chosen = cx.subscribe(&versions, move |_, _, chosen: &Chosen, cx| {
            let source_id = Some(chosen.0.clone());
            let request = request.clone();
            get_ready(
                PlayRequest {
                    source_id,
                    ..request
                },
                cx,
            );
        });
        self.versions = Some((versions, chosen));
        self.panel = Some(Panel::Version);
        self.panel_scroll.update(cx, |scroll, _| scroll.reset());
        cx.notify();
    }

    /// Of the video on screen, not of an episode about to be chosen.
    fn own_versions(&self, cx: &App) -> Option<&Entity<Versions>> {
        let (versions, _) = self.versions.as_ref()?;
        (versions.read(cx).video() == self.wanted.video_id).then_some(versions)
    }

    fn load_seen(&mut self, cx: &mut Context<Self>) {
        let (kind, id) = (self.wanted.kind.clone(), self.wanted.title_id.clone());
        ask(
            cx,
            |core| async move { core.title_state(&kind, &id).await },
            |this, state, _| {
                let Ok(state) = state else { return };
                let videos = state.videos.into_iter();
                let seen = videos.filter(|video| video.watched || video.resume_ms.is_some());
                this.seen = seen.map(|video| video.video_id).collect();
            },
        )
        .detach();
    }

    fn say(&mut self, text: &str, undo: Option<u64>, cx: &mut Context<Self>) {
        let gone = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(NOTE).await;
            let _ = this.update(cx, |this, cx| {
                this.note = None;
                cx.notify();
            });
        });
        self.note = Some(Note {
            text: text.to_owned(),
            undo,
            _gone: gone,
        });
        cx.notify();
    }

    /// Settings of the player that mpv can change while playing.
    fn apply_prefs(&mut self, cx: &mut Context<Self>) {
        let prefs = prefs(cx);
        for (name, value) in look(prefs) {
            self.set(name, value);
        }
        self.lifted = None;
        self.improve(cx);
        cx.notify();
    }

    fn title(&self) -> String {
        let name = self.meta.as_ref().map(|meta| &meta.title.name);
        name.unwrap_or(&self.wanted.name).clone()
    }

    /// `S1 E2 · That Day`
    fn episode(&self) -> Option<String> {
        let meta = self.meta.as_ref()?;
        let mut episodes = meta.episodes.iter();
        let episode = episodes.find(|e| e.video_id == self.wanted.video_id)?;
        let number = words::episode(episode.season, episode.episode);
        Some(format!("{number} · {}", episode.name))
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.finish_playback();
        self.quiet_mouse.set(false);
        self.awake_screen.set(false);
        if let Some((screen, was)) = self.found {
            drop(screen.set(was));
        }
    }
}

impl Focusable for Player {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

/// The filter that asks the NVIDIA card. Its driver has the last word: the same choices must be on in
/// the NVIDIA app, else the picture only gets its new size.
fn nvidia(sharpen: bool, make_hdr: bool) -> &'static str {
    match (sharpen, make_hdr) {
        (false, false) => "",
        (true, false) => "d3d11vpp=scale=2:scaling-mode=nvidia",
        (false, true) => {
            "d3d11vpp=format=x2bgr10:nvidia-true-hdr,format=x2bgr10:transfer=pq:primaries=bt.2020"
        }
        (true, true) => {
            "d3d11vpp=scale=2:scaling-mode=nvidia:format=x2bgr10:nvidia-true-hdr,\
             format=x2bgr10:transfer=pq:primaries=bt.2020"
        }
    }
}

/// How mpv starts. The first ones are those of Nuvio, for the best picture on Windows.
fn options<'a>(prefs: &Prefs) -> Vec<(&'static str, &'a str)> {
    // A script that drives the window makes no noise.
    let silent = std::env::var_os("GPUI_KIT_DRIVER").is_some();
    let ahead = match prefs.word(prefs::AHEAD) {
        "large" => "400MiB",
        "maximum" => "1000MiB",
        _ => "150MiB",
    };
    let asks_nvidia = prefs.on(prefs::SHARPEN) || prefs.on(prefs::TRUE_HDR);
    vec![
        ("config", "no"),
        ("load-scripts", "no"),
        ("ytdl", "no"),
        ("osc", "no"),
        ("osd-level", "0"),
        ("input-default-bindings", "no"),
        ("input-vo-keyboard", "no"),
        ("input-cursor", "no"),
        ("idle", "yes"),
        ("force-window", "yes"),
        ("keep-open", "yes"),
        ("vo", "gpu-next"),
        ("gpu-api", "d3d11"),
        ("hwdec-codecs", "all"),
        // With two cards, the other one cannot do it. Without NVIDIA, mpv takes the usual one.
        ("d3d11-adapter", if asks_nvidia { "NVIDIA" } else { "" }),
        ("target-colorspace-hint", "yes"),
        ("hr-seek", "yes"),
        ("volume-max", "200"),
        ("audio-client-name", "KK"),
        ("ao", if silent { "null" } else { "" }),
        ("sid", "no"),
        ("cache", "yes"),
        ("demuxer-max-bytes", ahead),
        ("demuxer-seekable-cache", "yes"),
        // The first picture as soon as it can be drawn.
        ("cache-pause-initial", "no"),
        ("demuxer-lavf-analyzeduration", "1"),
        #[cfg(feature = "driver")]
        ("log-file", option_env!("KK_MPV_LOG").unwrap_or("")),
    ]
}

/// What each setting of the interface means for mpv.
fn look(prefs: &Prefs) -> Vec<(&'static str, String)> {
    let yes = |on: bool| if on { "yes" } else { "no" }.to_owned();
    let (panscan, zoom, aspect) = match prefs.word(prefs::PICTURE) {
        "fill" => ("1", "0", "yes"),
        "zoom" => ("0", "0.25", "yes"),
        "stretch" => ("0", "0", "no"),
        _ => ("0", "0", "yes"),
    };
    let color = match prefs.word(prefs::SUB_COLOR) {
        "yellow" => "#FFE066",
        "blue" => "#9BE7FF",
        "green" => "#B8F5C6",
        _ => "#FFFFFF",
    };
    let (style, border, shadow) = match prefs.word(prefs::SUB_BACKGROUND) {
        "box" => ("background-box", "0", "4"),
        "none" => ("outline-and-shadow", "0", "0"),
        _ => ("outline-and-shadow", "1.65", "1"),
    };
    let night = match prefs.word(prefs::NIGHT) {
        "light" => "lavfi=[acompressor=threshold=-20dB:ratio=3:attack=5:release=250:makeup=2]",
        "strong" => "lavfi=[dynaudnorm=f=150:g=15]",
        _ => "",
    };
    let smooth = prefs.on(prefs::SMOOTH);
    vec![
        ("panscan", panscan.to_owned()),
        ("video-zoom", zoom.to_owned()),
        ("keepaspect", aspect.to_owned()),
        ("volume", prefs.number(prefs::VOLUME).to_string()),
        ("af", night.to_owned()),
        (
            "audio-channels",
            match prefs.word(prefs::SPEAKERS) {
                "stereo" => "stereo",
                "surround" => "7.1,5.1,stereo",
                _ => "auto-safe",
            }
            .to_owned(),
        ),
        (
            "audio-spdif",
            match prefs.on(prefs::AMPLIFIER) {
                true => "ac3,eac3,dts-hd,truehd",
                false => "",
            }
            .to_owned(),
        ),
        (
            "hwdec",
            match prefs.on(prefs::GRAPHICS_CARD) {
                true => "auto",
                false => "no",
            }
            .to_owned(),
        ),
        ("interpolation", yes(smooth)),
        (
            "video-sync",
            match smooth {
                true => "display-resample",
                false => "audio",
            }
            .to_owned(),
        ),
        ("deband", yes(prefs.on(prefs::COLOR_BANDS))),
        (
            "sub-scale",
            format!("{:.2}", f64::from(prefs.number(prefs::SUB_SIZE)) / 100.),
        ),
        ("sub-color", color.to_owned()),
        ("sub-border-style", style.to_owned()),
        ("sub-border-size", border.to_owned()),
        ("sub-shadow-offset", shadow.to_owned()),
        ("sub-back-color", "#A0000000".to_owned()),
        ("sub-font", prefs.word(prefs::SUB_FONT).to_owned()),
        (
            "sub-ass-override",
            match prefs.on(prefs::SUB_STYLE) {
                true => "scale",
                false => "force",
            }
            .to_owned(),
        ),
    ]
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    #[test]
    fn the_screen_stays_on_only_while_something_plays() {
        // Windows gives back what this thread asked before.
        // SAFETY: only tells Windows, for the thread of this test.
        let asked = || unsafe { SetThreadExecutionState(ES_CONTINUOUS) };
        let mut screen = AwakeScreen::default();
        screen.set(true);
        assert_eq!(asked() & ES_DISPLAY_REQUIRED, ES_DISPLAY_REQUIRED);
        screen.set(false);
        assert_eq!(asked() & ES_DISPLAY_REQUIRED, Default::default());
    }
}
