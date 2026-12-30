//! What opens above the buttons of the player: one page of glass for each, and the list of episodes on
//! the side.

use std::os::windows::process::CommandExt;
use std::sync::OnceLock;

use film_core::catalog::content::Episode;
use film_core::playback::subtitles::Subtitle;
use film_core::playback::timing::Timing;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use serde_json::{Value, json};
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1};

use super::tracks::Track;
use super::view::stop;
use super::{OTHERS, Player};
use crate::glass::{Choice, Choices, Glass, Slider, Switch, glass};
use crate::icons::{Icon, icon};
use crate::look;
use crate::pictures::{Finish, finished};
use crate::prefs::{self, prefs};
use crate::ui::{self, BAR, Line, pt, pts};
use crate::versions;
use crate::words;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum Panel {
    Subtitles,
    Voices,
    Speed,
    Version,
    Picture,
    Stats,
    Episodes,
}

/// Name on screen, property of mpv.
pub(super) const STATS: [(&str, &str); 12] = [
    ("In advance", "demuxer-cache-duration"),
    ("Received", "cache-speed"),
    ("Width", "video-params/w"),
    ("Height", "video-params/h"),
    ("Colors", "video-params/gamma"),
    ("Video", "video-codec"),
    ("Pictures per second", "estimated-vf-fps"),
    ("Late pictures", "frame-drop-count"),
    ("Pictures not read", "decoder-frame-drop-count"),
    ("Read by", "hwdec-current"),
    ("Sound", "audio-codec"),
    ("Speakers", "audio-params/hr-channels"),
];

const SPEEDS: [f64; 7] = [0.5, 0.75, 1., 1.25, 1.5, 1.75, 2.];
const COLORS: [(&str, &str, u32); 4] = [
    ("white", "White", 0xffffff),
    ("yellow", "Yellow", 0xffe066),
    ("blue", "Blue", 0x9be7ff),
    ("green", "Green", 0xb8f5c6),
];
const SIZES: [(&str, &str); 4] = [
    ("fit", "Fit"),
    ("fill", "Fill"),
    ("zoom", "Zoom"),
    ("stretch", "Stretch"),
];
const NIGHTS: [(&str, &str); 3] = [("off", "Off"), ("light", "Light"), ("strong", "Strong")];
/// Lines of the subtitles before the user asks for all of them, "Off" included.
const SHORT: usize = 6;
/// The languages scroll in this height: seven lines, in points.
const LONG: f32 = 7. * 44.;
/// The page of the subtitles: the languages, the files of one of them, how they look.
const SUBTITLES: f32 = 880.;
/// What was received in the last seconds, for the drawing.
pub(super) const HISTORY: usize = 40;

/// Subtitles in one language: those of the video, then those of the addons.
struct Spoken {
    language: String,
    ways: Vec<Way>,
}

#[derive(Clone)]
enum Way {
    Inside(i64),
    Added(Subtitle),
}

/// A line of a panel: a name, and what changes it.
fn line(name: impl Into<SharedString>, control: impl IntoElement) -> Div {
    div()
        .min_h(pt(46.))
        .px(pt(12.))
        .flex()
        .items_center()
        .justify_between()
        .gap(pt(16.))
        .font_weight(FontWeight::SEMIBOLD)
        .child(name.into())
        .child(control)
}

/// The same, with what it does.
fn told(name: &'static str, does: &'static str, control: impl IntoElement) -> Div {
    let words = div().min_w_0().child(name).child(
        ui::faint(does)
            .text_size(pt(13.))
            .font_weight(FontWeight::MEDIUM),
    );
    div()
        .min_h(pt(54.))
        .px(pt(12.))
        .flex()
        .items_center()
        .justify_between()
        .gap(pt(16.))
        .font_weight(FontWeight::SEMIBOLD)
        .child(words)
        .child(control)
}

/// Opens and closes what most people do not need.
fn more_button(id: &'static str, open: bool, cx: &App) -> Stateful<Div> {
    let (name, drawing) = match open {
        true => ("Show less", Icon::Up),
        false => ("Show more", Icon::Down),
    };
    ui::bare(id, name, cx)
        .mt(pt(4.))
        .h(pt(40.))
        .px(pt(12.))
        .gap(pt(6.))
        .rounded_full()
        .justify_start()
        .hover(|style| style.bg(look::fill()))
        .child(name)
        .child(icon(drawing, pt(18.)).opacity(0.7))
}

fn parted() -> Div {
    div()
        .mt(pt(8.))
        .pt(pt(8.))
        .border_t_1()
        .border_color(look::line())
}

/// A choice of the user, kept in the settings.
fn choose(id: &'static str) -> impl Fn(Value, &mut App) + Clone {
    move |value, cx| prefs::set(cx, id, Some(value))
}

fn switch(name: &'static str, id: &'static str, cx: &App) -> Switch {
    let change = choose(id);
    Switch::new(id, name, prefs(cx).on(id), move |on, _, cx| {
        change(json!(on), cx);
    })
}

fn words_of(id: &'static str, options: &'static [(&str, &str)], cx: &App) -> Choices {
    let now = prefs(cx).word(id);
    let chosen = options.iter().position(|(word, _)| *word == now);
    let change = choose(id);
    Choices::new(
        id,
        options.iter().map(|(_, name)| *name),
        chosen,
        move |n, _, cx| change(json!(options[n].0), cx),
    )
    .groove()
    .small()
}

fn percent(id: &'static str, by: i64, cx: &App) -> Div {
    let now = prefs(cx).number(id);
    let change = choose(id);
    ui::step(id, format!("{now} %"), cx, move |more, _, cx| {
        let to = i64::from(now) + if more { by } else { -by };
        change(json!(to.max(0)), cx);
    })
}

/// Whether the filters of NVIDIA can work here.
fn has_nvidia() -> bool {
    static FOUND: OnceLock<bool> = OnceLock::new();
    *FOUND.get_or_init(|| {
        // SAFETY: only lists the graphics cards.
        unsafe {
            let Ok(factory) = CreateDXGIFactory1::<IDXGIFactory1>() else {
                return false;
            };
            (0..8)
                .map_while(|n| factory.EnumAdapters1(n).ok())
                .filter_map(|card| card.GetDesc1().ok())
                .any(|card| card.VendorId == 0x10de)
        }
    })
}

/// What a voice is, after its language: `5.1 · Commentary`.
fn details(track: &Track) -> String {
    let channels = track.channels.map(|n| match n {
        1 => "Mono".to_owned(),
        2 => "Stereo".to_owned(),
        6 => "5.1".to_owned(),
        8 => "7.1".to_owned(),
        n => format!("{n} channels"),
    });
    let title = track.title.clone().filter(|title| title.len() < 40);
    let parts = [channels, title];
    parts.into_iter().flatten().collect::<Vec<_>>().join(" · ")
}

/// The languages shown at first, by their place in `all`: the one on screen, then those the user
/// reads, each one once.
fn short_list(all: &[&str], first: Option<&str>, reads: &[String]) -> Vec<usize> {
    let base = |code: &str| code.split('-').next().map(str::to_owned);
    let mut short: Vec<usize> = Vec::new();
    for wanted in first.into_iter().chain(reads.iter().map(String::as_str)) {
        let exact = all.iter().position(|code| *code == wanted);
        let close = || all.iter().position(|code| base(code) == base(wanted));
        if let Some(n) = exact.or_else(close)
            && !short
                .iter()
                .any(|m| *m == n || base(all[*m]) == base(all[n]))
        {
            short.push(n);
        }
    }
    short.truncate(SHORT - 1);
    short
}

impl Player {
    pub(super) fn toggle(&mut self, panel: Panel, cx: &mut Context<Self>) {
        // The small window has no room for a panel.
        self.leave_mini(cx);
        self.panel = (self.panel != Some(panel)).then_some(panel);
        if self.panel == Some(Panel::Version) && self.own_versions(cx).is_none() {
            self.show_versions(cx);
        }
        if self.panel == Some(Panel::Stats) {
            self.load_stats(cx);
        }
        if self.panel == Some(Panel::Episodes) && !self.wanted.live {
            self.load_seen(cx);
        }
        self.show_all_subtitles(false, cx);
        self.wake(cx);
        cx.notify();
    }

    /// All the languages, or the few that matter. Their order does not change under the mouse: the
    /// one on screen now stays the first until the next time.
    fn show_all_subtitles(&mut self, all: bool, cx: &mut Context<Self>) {
        self.all_subtitles = all;
        if !all {
            self.first_subtitles = self.shown_language();
        }
        self.list_scroll.update(cx, |scroll, _| scroll.reset());
        self.files_scroll.update(cx, |scroll, _| scroll.reset());
    }

    fn shown_language(&self) -> Option<String> {
        let all = self.spoken();
        let (n, _) = self.shown_way(&all)?;
        Some(all[n].language.clone())
    }

    /// The panel that is open, above its button.
    pub(super) fn panel(&self, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let panel = self.panel?;
        if panel == Panel::Episodes {
            return Some(self.episodes(window, cx).into_any_element());
        }
        let (width, content) = match panel {
            Panel::Subtitles => (SUBTITLES, self.subtitles_panel(window, cx)),
            Panel::Voices => (420., self.voices_panel(window, cx)),
            Panel::Speed => (520., self.speed_panel(cx)),
            Panel::Version => {
                let versions = self.versions.as_ref().map(|(versions, _)| versions.clone());
                let play = self.play_chosen(cx);
                (versions::WIDTH, div().children(versions).children(play))
            }
            Panel::Picture => (500., self.picture_panel(cx)),
            _ => (420., self.stats_panel(cx)),
        };
        let one = f32::from(pts(1., window));
        let room = window.viewport_size().map(|side| f32::from(side) / one);
        let button = self.places.borrow().get(&panel).copied();
        let middle = button.map_or(room.width / 2., |at| f32::from(at.center().x) / one);
        let bottom = button.map_or(96., |at| room.height - f32::from(at.top()) / one + 16.);
        let width = f32::min(width, room.width - 32.);
        let left = (middle - width / 2.).min(room.width - 48. - width).max(16.);
        let shown = ui::eased(("panel", panel as usize), 0., 1., 0.3, window, cx).clamp(0., 1.);
        let sides = if panel == Panel::Version { 0. } else { 10. };
        let content = ui::scrolling("panel-page", &self.panel_scroll, window, cx)
            .max_h(pt(room.height - bottom - 24.))
            .p(pt(sides))
            .child(content);
        Some(
            div()
                .id("panel")
                .role(Role::Dialog)
                .absolute()
                .left(pt(left))
                .bottom(pt(bottom - 12. * (1. - shown)))
                .w(pt(width))
                .opacity(shown)
                .on_mouse_down(MouseButton::Left, stop)
                .child(glass(pts(26., window), Glass::Panel))
                .child(content)
                .into_any_element(),
        )
    }

    /// Only under the versions of another episode: those of this one play as soon as they are chosen.
    fn play_chosen(&self, cx: &mut Context<Self>) -> Option<Div> {
        let (versions, _) = self.versions.as_ref()?;
        let versions = versions.clone();
        let video = versions.read(cx).video().to_owned();
        if video == self.wanted.video_id {
            return None;
        }
        let mut episodes = self.meta.iter().flat_map(|meta| &meta.episodes);
        let episode = episodes.find(|e| e.video_id == video)?;
        let says = format!("Play {}", words::episode(episode.season, episode.episode));
        let play = cx.listener(move |this, _: &ClickEvent, _, cx| {
            let source = versions.read(cx).wanted();
            this.play_episode(video.clone(), source, false, cx);
        });
        Some(versions::play_button(says, cx, play))
    }

    // ---- subtitles

    fn spoken(&self) -> Vec<Spoken> {
        let mut all: Vec<Spoken> = Vec::new();
        let mut add = |language: String, way: Way| match all
            .iter_mut()
            .find(|known| known.language == language)
        {
            Some(known) => known.ways.push(way),
            None => all.push(Spoken {
                language,
                ways: vec![way],
            }),
        };
        let tracks = self
            .tracks
            .iter()
            .filter(|t| t.kind == "sub" && !t.external);
        for track in tracks {
            let language = track.language().unwrap_or_else(|| "multi".to_owned());
            add(language, Way::Inside(track.id));
        }
        for group in self.subtitles.iter().flat_map(|found| &found.languages) {
            for one in &group.items {
                add(group.language.clone(), Way::Added(one.clone()));
            }
        }
        all
    }

    /// Which language and which of its subtitles are on screen.
    fn shown_way(&self, all: &[Spoken]) -> Option<(usize, usize)> {
        let track = self.shown_subtitles()?;
        let is_it = |way: &Way| match way {
            Way::Inside(id) => !track.external && *id == track.id,
            Way::Added(one) => track
                .address
                .as_ref()
                .is_some_and(|address| *address == self.engine.address_of(&one.url)),
        };
        all.iter().enumerate().find_map(|(n, one)| {
            let m = one.ways.iter().position(is_it)?;
            Some((n, m))
        })
    }

    fn show_way(&mut self, language: String, way: &Way, cx: &mut Context<Self>) {
        match way {
            Way::Inside(id) => self.set("sid", id),
            Way::Added(one) => {
                let address = self.engine.address_of(&one.url);
                let name = one.name.as_deref().unwrap_or_default();
                let known = self
                    .tracks
                    .iter()
                    .find(|t| t.address.as_ref() == Some(&address));
                match known {
                    Some(track) => self.set("sid", track.id),
                    None => self.command(&["sub-add", &address, "select", name, &language]),
                }
            }
        }
        self.keep_tracks(None, Some(language));
        cx.notify();
    }

    /// The next file of the language on screen, or its first one.
    pub(super) fn other_subtitles(&mut self, next: bool, cx: &mut Context<Self>) {
        let all = self.spoken();
        let Some((n, m)) = self.shown_way(&all) else {
            return;
        };
        let ways = &all[n].ways;
        let other = ways.get(m + 1).filter(|_| next).or(ways.first());
        if let Some(way) = other.cloned() {
            self.show_way(all[n].language.clone(), &way, cx);
        }
    }

    fn subtitles_panel(&self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let all = self.spoken();
        let shown = self.shown_way(&all);
        let on = self.shown_subtitles().is_some();
        let codes: Vec<&str> = all.iter().map(|one| &*one.language).collect();
        let now = shown.map(|(n, _)| codes[n]);
        let few = all.len() < SHORT;
        let mut order = short_list(&codes, self.first_subtitles.as_deref().or(now), &self.reads);
        if few || self.all_subtitles {
            let rest = (0..all.len()).filter(|n| !order.contains(n));
            order.extend(rest.collect::<Vec<_>>());
        }
        let names = words::languages(&codes);
        let mut lines = vec![Choice {
            name: "Off".into(),
            ..Choice::default()
        }];
        lines.extend(order.iter().map(|&n| Choice {
            name: names[n].clone().into(),
            flag: Some(codes[n].to_owned().into()),
            ..Choice::default()
        }));
        let chosen = match (on, shown) {
            (false, _) => Some(0),
            (true, Some((n, _))) => order.iter().position(|m| *m == n).map(|place| place + 1),
            // A file of the user.
            (true, None) => None,
        };
        let first: Vec<(String, Way)> = order
            .iter()
            .filter_map(|&n| Some((all[n].language.clone(), all[n].ways.first()?.clone())))
            .collect();
        let this = cx.weak_entity();
        let list = Choices::new("subtitle-languages", lines, chosen, move |n, _, cx| {
            let _ = this.update(cx, |this, cx| match n.checked_sub(1).map(|n| &first[n]) {
                Some((language, way)) => {
                    this.files_scroll.update(cx, |scroll, _| scroll.reset());
                    this.show_way(language.clone(), way, cx);
                }
                None => {
                    this.set("sid", "no");
                    this.keep_tracks(None, Some("off".to_owned()));
                    cx.notify();
                }
            });
        })
        .list();
        let files = shown.map(|(n, m)| self.files(&all[n], m, window, cx));
        let timing = match self.timing() {
            Some(Timing::Moved(ms)) => Some(format!(
                "Put on time by itself: {:+.1} s",
                ms as f64 / 1000.
            )),
            Some(Timing::Right) => Some("Already on time.".to_owned()),
            Some(Timing::Strange) => Some("Made for another video, it seems.".to_owned()),
            Some(Timing::Unknown) | None => None,
        };
        let look_of = div()
            .child(line("Timing", self.delay("sub-delay", 1, cx)))
            .children(timing.map(|says| ui::faint(says).px(pt(12.)).pb(pt(8.)).text_size(pt(13.))))
            .child(line("Size", percent(prefs::SUB_SIZE, 10, cx)))
            .child(line("Height", percent(prefs::SUB_HEIGHT, 2, cx)))
            .child(line("Color", self.colors(cx)))
            .child(
                parted().child(
                    ui::small("subtitle-file", "Open a subtitle file", cx)
                        .w_full()
                        .on_click(cx.listener(|this, _, _, cx| this.open_subtitles(cx))),
                ),
            );
        let right = match on {
            true => look_of,
            false => div()
                .child(ui::faint("Subtitles are off.").px(pt(12.)).py(pt(12.)))
                .child(
                    ui::small("subtitle-file", "Open a subtitle file", cx)
                        .on_click(cx.listener(|this, _, _, cx| this.open_subtitles(cx))),
                ),
        };
        let open = self.all_subtitles;
        let more = (!few).then(|| {
            more_button("more-subtitles", open, cx).on_click(cx.listener(move |this, _, _, cx| {
                this.show_all_subtitles(!open, cx);
                cx.notify();
            }))
        });
        let list = self.long_list("languages", list, window, cx);
        div()
            .flex()
            .items_start()
            .gap(pt(10.))
            .child(div().w(pt(210.)).flex_none().child(list).children(more))
            .children(files.map(|files| div().flex_1().min_w_0().child(files)))
            .child(div().w(pt(270.)).flex_none().child(right))
    }

    /// Every file in one language: the user takes the one they want.
    fn files(
        &self,
        one: &Spoken,
        chosen: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let lines = one.ways.iter().enumerate().map(|(n, way)| {
            let on = n == chosen;
            let (name, about) = self.words_of_way(n, way);
            let (language, way) = (one.language.clone(), way.clone());
            let words = div()
                .flex_1()
                .min_w_0()
                // Two copies differ by the end of their names.
                .child(
                    div()
                        .text_size(pt(14.5))
                        .line_height(relative(1.3))
                        .whitespace_normal()
                        .line_clamp(2)
                        .text_ellipsis()
                        .child(name.clone()),
                )
                .child(ui::faint(about).text_size(pt(13.)).truncate());
            ui::bare(("subtitle", n), name, cx)
                .aria_selected(on)
                .w_full()
                .min_h(pt(56.))
                .px(pt(12.))
                .py(pt(8.))
                .gap(pt(10.))
                .rounded(pt(14.))
                .when(on, |line| line.bg(look::fill_more()))
                .hover(|style| style.bg(look::fill()))
                .child(words)
                .child(icon(Icon::Check, pt(18.)).opacity(if on { 1. } else { 0. }))
                .on_click(cx.listener(move |this, _, _, cx| {
                    // The user chooses from now on.
                    this.left = OTHERS;
                    this.show_way(language.clone(), &way, cx);
                }))
        });
        let lines: Vec<_> = lines.collect();
        ui::scrolling("subtitle-files", &self.files_scroll, window, cx)
            .max_h(pt(LONG))
            .child(div().flex().flex_col().gap(pt(2.)).children(lines))
    }

    /// The name of a file of subtitles, and where it comes from.
    fn words_of_way(&self, n: usize, way: &Way) -> (String, String) {
        let usual = || format!("Subtitles {}", n + 1);
        match way {
            Way::Inside(id) => {
                let track = self.tracks.iter().find(|t| t.kind == "sub" && t.id == *id);
                let title = track.and_then(|track| track.title.clone());
                (title.unwrap_or_else(usual), "In the video".to_owned())
            }
            Way::Added(one) => {
                let about = [
                    one.addon_name.as_deref(),
                    one.matches_file.then_some("Same version"),
                    one.sound_descriptions.then_some("With sounds"),
                ];
                let about: Vec<&str> = about.into_iter().flatten().collect();
                (one.name.clone().unwrap_or_else(usual), about.join(" · "))
            }
        }
    }

    /// It scrolls by itself: the panel keeps its height.
    fn long_list(
        &self,
        id: &'static str,
        list: Choices,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        ui::scrolling(id, &self.list_scroll, window, cx)
            .max_h(pt(LONG))
            .child(list)
    }

    fn colors(&self, cx: &App) -> Div {
        let now = prefs(cx).word(prefs::SUB_COLOR);
        div()
            .flex()
            .gap(pt(8.))
            .children(COLORS.map(|(word, name, color)| {
                let on = word == now;
                ui::bare(word, name, cx)
                    .size(pt(28.))
                    .rounded_full()
                    .border(pt(2.5))
                    .border_color(if on {
                        look::accent(cx)
                    } else {
                        transparent_black()
                    })
                    .child(div().size(pt(20.)).rounded_full().bg(rgb(color)))
                    .on_click(move |_, _, cx| choose(prefs::SUB_COLOR)(json!(word), cx))
            }))
    }

    /// Earlier or later, by tenths of a second.
    fn delay(&self, property: &'static str, n: usize, cx: &mut Context<Self>) -> Div {
        let this = cx.weak_entity();
        let now = self.delays[n];
        ui::step(property, format!("{now:+.1} s"), cx, move |more, _, cx| {
            let _ = this.update(cx, |this, cx| {
                let step = if more { 0.1 } else { -0.1 };
                let new = ((this.delays[n] + step) * 10.).round() / 10.;
                this.delays[n] = new;
                this.set(property, new);
                this.keep_tracks(None, None);
                cx.notify();
            });
        })
    }

    fn open_subtitles(&mut self, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: None,
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = picked.await else {
                return;
            };
            let Some(path) = paths.first().and_then(|path| path.to_str()) else {
                return;
            };
            let _ = this.update(cx, |this, _| this.command(&["sub-add", path, "select"]));
        })
        .detach();
    }

    // ---- sound

    fn voices_panel(&self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let voices: Vec<&Track> = self.tracks.iter().filter(|t| t.kind == "audio").collect();
        let codes: Vec<Option<String>> = voices.iter().map(|track| track.language()).collect();
        let known: Vec<&str> = codes.iter().flatten().map(String::as_str).collect();
        let mut names = words::languages(&known).into_iter();
        let lines = voices.iter().zip(&codes).map(|(track, code)| Choice {
            name: code
                .as_ref()
                .and_then(|_| names.next())
                .unwrap_or_else(|| format!("Voice {}", track.id))
                .into(),
            flag: code.clone().map(Into::into),
            count: Some(details(track).into()),
            ..Choice::default()
        });
        let lines: Vec<Choice> = lines.collect();
        let chosen = voices.iter().position(|track| track.selected);
        let ids: Vec<(i64, Option<String>)> = voices
            .iter()
            .map(|track| (track.id, track.language()))
            .collect();
        let this = cx.weak_entity();
        let list = Choices::new("voices", lines, chosen, move |n, _, cx| {
            let (id, language) = ids[n].clone();
            let _ = this.update(cx, |this, cx| {
                this.set("aid", id);
                this.keep_tracks(language, None);
                cx.notify();
            });
        })
        .list();
        let list = self.long_list("voices-list", list, window, cx);
        div().child(list).child(
            parted()
                .child(line("Timing", self.delay("audio-delay", 0, cx)))
                .child(line("Night mode", words_of(prefs::NIGHT, &NIGHTS, cx))),
        )
    }

    // ---- speed

    fn speed_panel(&self, cx: &mut Context<Self>) -> Div {
        let names = SPEEDS.map(|speed| (format!("{speed}×"), None)).to_vec();
        let near = |speed: &f64| (speed - self.speed).abs() < 0.01;
        let this = cx.weak_entity();
        let ladder = ui::ladder(
            "speeds",
            "Speed",
            names,
            SPEEDS.iter().position(near),
            440.,
            move |n, _, cx| {
                let _ = this.update(cx, |this, cx| {
                    if !near_enough(this.speed, SPEEDS[n]) {
                        this.set_speed(SPEEDS[n]);
                        this.touched = true;
                        cx.notify();
                    }
                });
            },
        );
        let says = match self.repeat {
            0 => "From here",
            1 => "To here",
            _ => "Stop",
        };
        div()
            .pt(pt(10.))
            .child(div().flex().justify_center().child(ladder))
            .when(!self.wanted.live, |page| {
                page.child(
                    parted().child(line(
                        "Repeat",
                        ui::small("repeat", says, cx)
                            .gap(pt(7.))
                            .child(icon(Icon::Loop, pt(18.)))
                            .on_click(cx.listener(|this, _, _, cx| this.repeat(cx))),
                    )),
                )
            })
    }

    // ---- the picture

    fn picture_panel(&self, cx: &mut Context<Self>) -> Div {
        let fits = prefs(cx).word(prefs::PICTURE) == "fit";
        let light = switch("Light around the film", prefs::FILM_LIGHT, cx);
        let this = cx.weak_entity();
        let hdr = match self.screen_hdr {
            Some(on) => {
                let this = this.clone();
                let switch = Switch::new("hdr", "HDR", on, move |_, window, cx| {
                    let _ = this.update(cx, |this, cx| this.choose_hdr(window, cx));
                });
                let does = match self.hdr {
                    true => "This video is HDR",
                    false => "This video is not HDR",
                };
                told("HDR", does, switch)
            }
            None => line("HDR", ui::faint("Not on this screen").pr(pt(4.))),
        };
        let open = self.all_picture;
        let mut advanced = vec![
            (prefs::GRAPHICS_CARD, "Fast video"),
            (prefs::SMOOTH, "Smoother movement"),
            (prefs::COLOR_BANDS, "Cleaner skies"),
        ];
        if has_nvidia() {
            advanced.extend([
                (prefs::SHARPEN, "Sharper picture"),
                (prefs::TRUE_HDR, "HDR colors everywhere"),
            ]);
        }
        let colors = [
            ("Brightness", "brightness", 0),
            ("Contrast", "contrast", 1),
            ("Color", "saturation", 2),
        ];
        let colors = colors.map(|(name, property, n)| {
            let now = self.colors[n];
            let this = this.clone();
            // From -50 to 50, five at a time.
            let slider = Slider::new(
                property,
                name,
                (now + 50) as f32 / 100.,
                move |to, _, cx| {
                    let to = (to * 20.).round() as i32 * 5 - 50;
                    let _ = this.update(cx, |this, cx| {
                        if this.colors[n] != to {
                            this.colors[n] = to;
                            this.set(property, to);
                            cx.notify();
                        }
                    });
                },
            )
            .centered()
            .steps(21);
            line(
                name,
                div()
                    .flex()
                    .items_center()
                    .gap(pt(12.))
                    .child(div().w(pt(200.)).child(slider))
                    .child(div().w(pt(36.)).text_right().child(format!("{now:+}"))),
            )
        });
        let changed = self.colors.iter().any(|color| *color != 0);
        let buttons =
            div()
                .px(pt(12.))
                .pt(pt(10.))
                .flex()
                .gap(pt(8.))
                .when(changed, |buttons| {
                    buttons.child(ui::small("usual-colours", "Usual colors", cx).on_click(
                        cx.listener(|this, _, _, cx| {
                            this.colors = [0; 3];
                            for property in ["brightness", "contrast", "saturation"] {
                                this.set(property, 0);
                            }
                            cx.notify();
                        }),
                    ))
                });
        div()
            .child(line("Size", words_of(prefs::PICTURE, &SIZES, cx)))
            .when(fits, |page| {
                page.child(line("Light around the film", light))
            })
            .child(hdr)
            .child(parted().children(colors).child(buttons))
            .child(
                parted()
                    .when(open, |page| {
                        let lines = advanced.into_iter();
                        page.children(lines.map(|(id, name)| line(name, switch(name, id, cx))))
                    })
                    .child(more_button("more-picture", open, cx).on_click(cx.listener(
                        move |this, _, _, cx| {
                            this.all_picture = !open;
                            cx.notify();
                        },
                    ))),
            )
    }

    // ---- statistics

    fn stat(&self, name: &str) -> Option<&str> {
        let mut found = self.stats.iter().filter(|(known, _)| *known == name);
        found.next().map(|(_, value)| value.as_str())
    }

    fn stats_panel(&self, cx: &mut Context<Self>) -> Div {
        let people = self.sharing.as_ref().map(|sharing| sharing.people);
        let source = self.playback.as_ref().map(|playback| &playback.source);
        let people = people.or(source.and_then(|source| source.seeders));
        let speed = self.history.back().copied().unwrap_or_default();
        let loaded = match self.duration {
            0 => 0,
            whole => (self.ahead.max(self.position) * 100 / whole).min(100),
        };
        let fact = |value: String, name: &'static str| {
            div()
                .flex_1()
                .child(
                    div()
                        .text_size(pt(24.))
                        .line_height(relative(1.2))
                        .font_weight(FontWeight::BOLD)
                        .child(value),
                )
                .child(ui::faint(name).text_size(pt(14.)))
        };
        let shape = self.stat("Width").zip(self.stat("Height"));
        let shape = shape.map(|(width, height)| format!("{width} × {height}"));
        let colours = self.stat("Colors").map(|gamma| match gamma {
            "pq" | "hlg" => "HDR",
            _ => "Ordinary",
        });
        let reader = self.stat("Read by").map(|by| match by {
            "no" => "Processor",
            _ => "Graphics card",
        });
        let codec = |name: &str| self.stat(name).map(|codec| short_codec(codec).to_owned());
        let sound = [codec("Sound"), self.stat("Speakers").map(str::to_owned)];
        let sound: Vec<String> = sound.into_iter().flatten().collect();
        let video = [shape, codec("Video"), colours.map(str::to_owned)];
        let video: Vec<String> = video.into_iter().flatten().collect();
        let late = self.stat("Late pictures").unwrap_or("0");
        let lines = [
            ("Video", video.join(", ")),
            ("Sound", sound.join(", ")),
            ("Read by", reader.unwrap_or_default().to_owned()),
            ("Late pictures", late.to_owned()),
            (
                "Comes from",
                source.map(|s| s.addon_name.clone()).unwrap_or_default(),
            ),
        ];
        let lines = lines.into_iter().filter(|(_, value)| !value.is_empty());
        let file = source.and_then(|source| source.filename.clone());
        let history: Vec<f32> = self.history.iter().copied().collect();
        let color = look::accent(cx);
        let graph = canvas(
            |_, _, _| {},
            move |bounds, (), window, _| paint_history(&history, bounds, color, window),
        );
        let top = self.on_top;
        let actions = div()
            .flex()
            .flex_wrap()
            .gap(pt(8.))
            .child(
                ui::small("copy-link", "Copy the link", cx)
                    .on_click(cx.listener(|this, _, _, cx| this.copy_link(cx))),
            )
            .child(
                ui::small("vlc", "Open in VLC", cx)
                    .on_click(cx.listener(|this, _, _, cx| this.open_in_vlc(cx))),
            )
            .child(
                ui::small("reload", "Load again", cx).on_click(cx.listener(|this, _, _, cx| {
                    let at = this.position;
                    this.open(at, cx);
                })),
            )
            .child(
                ui::small("on-top", if top { "Above: on" } else { "Keep above" }, cx)
                    .aria_label("Keep the window above the others")
                    .tooltip(ui::tip("Keep the window above the others"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.keep_on_top(!this.on_top, window);
                        cx.notify();
                    })),
            );
        div()
            .p(pt(8.))
            .child(
                div()
                    .flex()
                    .children(people.map(|people| fact(people.to_string(), "people")))
                    .child(fact(format!("{speed:.1}"), "MB/s"))
                    .child(fact(format!("{loaded} %"), "loaded")),
            )
            .child(graph.w_full().h(pt(64.)).my(pt(12.)))
            .children(lines.map(|(name, value)| {
                div()
                    .h(pt(28.))
                    .flex()
                    .gap(pt(12.))
                    .text_size(pt(14.))
                    .child(ui::faint(name).w(pt(110.)).flex_none())
                    .child(div().flex_1().min_w_0().truncate().child(value))
            }))
            .children(file.map(|file| {
                ui::faint(file)
                    .pt(pt(4.))
                    .pb(pt(12.))
                    .text_size(pt(13.))
                    .truncate()
            }))
            .child(actions)
    }

    fn address(&self) -> Option<String> {
        let playback = self.playback.as_ref()?;
        Some(self.engine.address_of(&playback.url))
    }

    fn copy_link(&mut self, cx: &mut Context<Self>) {
        if let Some(address) = self.address() {
            cx.write_to_clipboard(ClipboardItem::new_string(address));
            self.say("Link copied. It works while KK is open.", None, cx);
        }
    }

    fn open_in_vlc(&mut self, cx: &mut Context<Self>) {
        let Some(address) = self.address() else {
            return;
        };
        let folders = ["ProgramFiles", "ProgramFiles(x86)"];
        let folders = folders.iter().filter_map(std::env::var_os);
        let mut places = folders.map(|f| std::path::Path::new(&f).join("VideoLAN/VLC/vlc.exe"));
        let started = places.find(|place| place.exists()).is_some_and(|vlc| {
            let from = format!("--start-time={}", self.position / 1000);
            let mut vlc = std::process::Command::new(vlc);
            // Its own process: closing KK does not wait for it.
            vlc.args([&from, &address])
                .creation_flags(0x0000_0008)
                .spawn()
                .is_ok()
        });
        if started {
            self.set("pause", "yes");
        } else {
            self.say("VLC is not installed.", None, cx);
        }
    }

    // ---- episodes

    /// On the side: the whole season, without leaving the video.
    fn episodes(&self, window: &mut Window, cx: &mut Context<Self>) -> Stateful<Div> {
        let shown = ui::eased("episodes-side", 0., 1., 0.42, window, cx).clamp(0., 1.);
        let one = f32::from(pts(1., window));
        let room = f32::from(window.viewport_size().width) / one;
        let width = f32::min(400., room - 40.);
        let content = match self.meta.clone() {
            _ if self.wanted.live => self.other_matches(window, cx).into_any_element(),
            None => ui::faint("On its way…").into_any_element(),
            Some(meta) => {
                let playing = meta
                    .episodes
                    .iter()
                    .find(|e| e.video_id == self.wanted.video_id);
                let season = self.season.or(playing.and_then(|e| e.season));
                let numbers: Vec<u32> = meta.seasons.iter().map(|one| one.number).collect();
                let names = numbers.iter().map(|number| match number {
                    0 => Line::from("Specials"),
                    number => Line::from(format!("Season {number}")),
                });
                let chosen = numbers.iter().position(|number| Some(*number) == season);
                let this = cx.weak_entity();
                let several = numbers.len() > 1;
                let seasons = ui::select(
                    "side-season",
                    "Season",
                    names.collect(),
                    chosen,
                    cx,
                    move |n, _, cx| {
                        let number = numbers.get(n).copied();
                        let _ = this.update(cx, |this, cx| {
                            this.season = number;
                            cx.notify();
                        });
                    },
                );
                let episodes = meta.episodes.iter().filter(|e| e.season == season);
                let lines: Vec<_> = episodes
                    .map(|episode| self.episode_line(episode, window, cx))
                    .collect();
                div()
                    .when(several, |list| list.child(div().pb(pt(12.)).child(seasons)))
                    .when(!several, |list| {
                        list.child(ui::subheading("Episodes", cx).px(pt(10.)).pb(pt(12.)))
                    })
                    .children(lines)
                    .into_any_element()
            }
        };
        let page = ui::scrolling("side-page", &self.panel_scroll, window, cx)
            .size_full()
            .p(pt(12.))
            .pt(pt(16.))
            .child(content);
        div()
            .id("side")
            .role(Role::Dialog)
            .aria_label("Episodes")
            .absolute()
            .right(pt(20. - 60. * (1. - shown)))
            .top(pt(BAR + 58.))
            .bottom(pt(20.))
            .w(pt(width))
            .opacity(shown)
            .on_mouse_down(MouseButton::Left, stop)
            .child(glass(pts(26., window), Glass::Panel))
            .child(page)
    }

    fn episode_line(
        &self,
        episode: &Episode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let here = episode.video_id == self.wanted.video_id;
        let video = episode.video_id.clone();
        let number = episode
            .episode
            .map(|n| format!("{n}. "))
            .unwrap_or_default();
        let name = format!("{number}{}", episode.name);
        let still = episode.thumbnail.as_deref();
        // What was not watched may say too much.
        let hide = prefs(cx).on(prefs::HIDE_UNSEEN) && !here && !self.seen.contains(&video);
        let finish = if hide { Finish::Hidden } else { Finish::Plain };
        let still = still.and_then(|url| finished(url, pts(128., window), finish, window, cx));
        let note = match here {
            true => "Playing".to_owned(),
            false => episode.released_at.map(words::date).unwrap_or_default(),
        };
        ui::bare(SharedString::from(format!("go-{video}")), name.clone(), cx)
            .w_full()
            .p(pt(8.))
            .gap(pt(14.))
            .rounded(pt(16.))
            .when(here, |line| line.bg(look::fill_more()))
            .hover(|style| style.bg(look::fill()))
            .child(
                div()
                    .relative()
                    .flex_none()
                    .w(pt(128.))
                    .h(pt(72.))
                    .rounded(pt(10.))
                    .bg(look::fill())
                    .children(still.map(|still| ui::cover(still, pts(10., window)))),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .line_clamp(2)
                            .text_ellipsis()
                            .whitespace_normal()
                            .child(name),
                    )
                    .child(
                        ui::faint(note)
                            .text_size(pt(13.))
                            .font_weight(FontWeight::MEDIUM),
                    ),
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                if this.wanted.video_id != video {
                    this.choose_episode(video.clone(), cx);
                }
            }))
    }

    // ---- the buttons

    /// The buttons at the right: two of them say their value instead of hiding it behind a drawing.
    pub(super) fn group(&self, cx: &mut Context<Self>) -> Div {
        let quality = self
            .own_versions(cx)
            .and_then(|versions| versions.read(cx).label().map(|(quality, _)| quality));
        let quality = quality.or_else(|| match self.lines {
            0 => None,
            // A wide film has fewer lines than its name says.
            lines => Some(quality_of(lines, self.ratio, self.hdr)),
        });
        let live = self.wanted.live;
        // All the links of a match show the same picture.
        let version = if live { "Links" } else { "Version" };
        let button =
            |panel: Panel, name: &'static str, face: AnyElement, cx: &mut Context<Self>| {
                let on = self.panel == Some(panel);
                let places = self.places.clone();
                let place = canvas(
                    move |bounds, _, _| {
                        places.borrow_mut().insert(panel, bounds);
                    },
                    |_, (), _, _| {},
                );
                ui::bare(name, name, cx)
                    .aria_expanded(on)
                    .relative()
                    .h(pt(40.))
                    .min_w(pt(48.))
                    .px(pt(12.))
                    .rounded_full()
                    .when(on, |button| button.bg(look::fill_more()))
                    .hover(|style| style.bg(white().opacity(0.13)))
                    .child(place.absolute().inset_0().size_full())
                    .child(face)
                    .when(!on, |button| button.tooltip(ui::tip(name)))
                    .on_click(cx.listener(move |this, _, _, cx| this.toggle(panel, cx)))
            };
        let drawn = |which: Icon| icon(which, pt(24.)).into_any_element();
        // As wide as the longest thing it may say: the buttons beside it never move.
        let words = |text: String, all: Vec<String>| {
            let hidden = |text| div().h_0().invisible().child(text);
            div()
                .flex()
                .flex_col()
                .items_center()
                .whitespace_nowrap()
                .text_size(pt(15.))
                .font_weight(FontWeight::BOLD)
                .child(text)
                .children(all.into_iter().map(hidden))
                .into_any_element()
        };
        let speeds = SPEEDS.map(|speed| format!("{speed}×")).to_vec();
        let speed = words(format!("{}×", self.speed), speeds);
        let known = versions::STEPS.iter().map(|(_, name)| *name);
        let qualities = known
            .chain(["1440p HDR", "No details", version])
            .map(str::to_owned);
        div()
            .relative()
            .h(pt(48.))
            .px(pt(4.))
            .flex()
            .items_center()
            .child(glass(px(999.), Glass::Bar))
            .when(!live, |group| {
                group
                    .child(button(
                        Panel::Subtitles,
                        "Subtitles",
                        drawn(Icon::Subtitles),
                        cx,
                    ))
                    .child(button(Panel::Voices, "Voices", drawn(Icon::Voices), cx))
                    .child(button(Panel::Speed, "Speed", speed, cx))
            })
            .child(button(
                Panel::Version,
                version,
                words(
                    quality.unwrap_or_else(|| version.to_owned()),
                    qualities.collect(),
                ),
                cx,
            ))
            .child(button(Panel::Picture, "Picture", drawn(Icon::Tune), cx))
            .child(button(Panel::Stats, "Statistics", drawn(Icon::Stats), cx))
    }
}

fn near_enough(a: f64, b: f64) -> bool {
    (a - b).abs() < 0.01
}

/// `H.264 / AVC / MPEG-4 AVC` gives `H.264`.
fn short_codec(codec: &str) -> &str {
    let name = codec.split(['/', '(']).next().unwrap_or(codec).trim();
    match name.to_lowercase().as_str() {
        "h264" => "H.264",
        "hevc" | "h.265" => "HEVC",
        "av1" => "AV1",
        "eac3" => "Dolby Digital+",
        "ac3" => "Dolby Digital",
        "truehd" => "Dolby TrueHD",
        "aac" => "AAC",
        _ => name,
    }
}

/// What people call the size of a picture. A film in cinema shape has fewer lines than its name.
fn quality_of(lines: u32, ratio: f64, hdr: bool) -> String {
    let wide = f64::from(lines) * ratio.max(16. / 9.);
    let name = match wide as u32 {
        3000.. => "4K",
        2200.. => "1440p",
        1600.. => "1080p",
        1100.. => "720p",
        _ => "SD",
    };
    match hdr {
        true => format!("{name} HDR"),
        false => name.to_owned(),
    }
}

/// What came in each second: a line, and its shade under it.
fn paint_history(history: &[f32], bounds: Bounds<Pixels>, color: Hsla, window: &mut Window) {
    if history.len() < 2 {
        return;
    }
    let most = history.iter().copied().fold(1., f32::max);
    let step = bounds.size.width / (HISTORY - 1) as f32;
    let room = bounds.size.height - px(3.);
    let first = HISTORY - history.len().min(HISTORY);
    let at = |n: usize| {
        let high = room * (history[n] / most);
        point(
            bounds.left() + step * (first + n) as f32,
            bounds.bottom() - px(1.5) - high,
        )
    };
    let mut under = PathBuilder::fill();
    under.move_to(point(at(0).x, bounds.bottom()));
    let mut line = PathBuilder::stroke(px(2.2));
    line.move_to(at(0));
    under.line_to(at(0));
    for n in 1..history.len() {
        line.line_to(at(n));
        under.line_to(at(n));
    }
    under.line_to(point(at(history.len() - 1).x, bounds.bottom()));
    under.close();
    if let Ok(under) = under.build() {
        window.paint_path(under, color.opacity(0.2));
    }
    if let Ok(line) = line.build() {
        window.paint_path(line, color);
    }
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    #[test]
    fn the_languages_that_matter_come_first() {
        let all = [
            "en", "bg-BG", "en-GB", "fr-CA", "fr-FR", "de", "es", "it", "ja",
        ];
        let reads = |codes: &[&str]| {
            codes
                .iter()
                .map(|&code| code.to_owned())
                .collect::<Vec<_>>()
        };
        let short = |first, codes: &[&str]| short_list(&all, first, &reads(codes));
        assert_eq!(short(Some("bg-BG"), &["fr-FR", "en"]), [1, 4, 0]);
        assert_eq!(short(Some("en"), &["en", "fr"]), [0, 3], "each one once");
        assert_eq!(short(None, &["ko"]), [0; 0]);
        let many = short(Some("bg-BG"), &["en", "fr", "de", "es", "it", "ja"]);
        assert_eq!(many.len(), SHORT - 1);
    }

    #[test]
    fn a_picture_has_the_name_people_give_it() {
        assert_eq!(quality_of(1080, 16. / 9., false), "1080p");
        assert_eq!(quality_of(804, 2.39, false), "1080p");
        assert_eq!(quality_of(1600, 2.4, true), "4K HDR");
        assert_eq!(quality_of(1080, 4. / 3., false), "1080p");
        assert_eq!(quality_of(480, 4. / 3., false), "SD");
        assert_eq!(short_codec("H.264 / AVC / MPEG-4 AVC"), "H.264");
        assert_eq!(short_codec("eac3 (ATSC A/52B)"), "Dolby Digital+");
    }
}
