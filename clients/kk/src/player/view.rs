//! What the player draws over the video, and its keys. The panels are in `panels`, the bar of the time
//! in `bar`.

use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use chrono::{Local, TimeDelta};
use film_core::error::Code;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use serde_json::json;
use windows::Win32::UI::WindowsAndMessaging::{
    HWND_NOTOPMOST, HWND_TOPMOST, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SetWindowPos, ShowCursor,
};

use super::panels::Panel;
use super::{Onward, Phase, Player};
use crate::glass::{Glass, Slider, glass, glass_button};
use crate::icons::{Icon, icon};
use crate::look;
use crate::pictures::{Finish, finished, picture};
use crate::prefs::{self, prefs};
use crate::shell;
use crate::ui::{self, BAR, EDGE, pt, pts};
use crate::words;

/// The page of the shortcuts, in the settings, shows them too.
pub const KEYS: [(&str, &str); 18] = [
    ("Space", "Play or pause"),
    ("← →", "Back, forward"),
    ("↑ ↓", "Volume"),
    ("M", "Mute"),
    ("S, Enter", "Skip the recap, the intro or the credits"),
    ("N", "Next episode"),
    ("E", "Episodes"),
    ("C", "Subtitles"),
    ("V", "Voices"),
    ("O", "Picture"),
    ("I", "Statistics"),
    ("F", "Full screen"),
    ("H", "HDR of the screen, on or off"),
    ("R", "Hear the last line again"),
    ("P", "Small window"),
    (", .", "One picture back, one picture forward"),
    ("L", "Repeat a part: its start, its end, stop"),
    ("Esc", "Close"),
];

/// The button to skip a part goes away after this, when nothing else is on screen.
const SKIP_SHOWN: Duration = Duration::from_secs(10);
/// Received before a video starts, more or less, in bytes.
const TO_START: f32 = 9e6;

/// Hides the pointer over the video. Windows counts the calls: never twice the same.
#[derive(Default)]
pub(super) struct QuietMouse(Cell<bool>);

impl QuietMouse {
    pub(super) fn set(&self, hidden: bool) {
        if self.0.replace(hidden) != hidden {
            // SAFETY: only changes the pointer.
            unsafe { ShowCursor(!hidden) };
        }
    }
}

/// For what lies over the picture: a click there is not a click on the picture. The player still
/// hears about the mouse, unlike with `occlude`.
pub(super) fn stop(_: &MouseDownEvent, _: &mut Window, cx: &mut App) {
    cx.stop_propagation();
}

/// A name and the size of its letters, `usual` or smaller, to stay inside the window.
fn on_one_line(name: &str, usual: f32, room: f32) -> (String, f32) {
    const LONGEST: f32 = 64.;
    // Of an average letter, for letters one high. Those of Asia are twice as wide.
    let wide = |c: char| if (c as u32) < 0x1100 { 0.58 } else { 1.1 };
    let mut width = 0.;
    let mut kept: String = name
        .chars()
        .take_while(|c| {
            width += wide(*c);
            width < LONGEST * 0.58
        })
        .collect();
    if kept.len() < name.len() {
        kept.push('…');
    }
    (kept, usual.min(room / width.max(1.)))
}

/// Remembers where its parent is.
fn measured(place: &Rc<Cell<Bounds<Pixels>>>) -> impl IntoElement + use<> {
    let place = place.clone();
    canvas(move |bounds, _, _| place.set(bounds), |_, (), _, _| {})
        .absolute()
        .inset_0()
        .size_full()
}

impl Player {
    fn change_volume(&mut self, by: i32, cx: &mut Context<Self>) {
        self.set_volume(self.volume.round() as i32 + by, cx);
    }

    fn set_volume(&mut self, to: i32, cx: &mut Context<Self>) {
        let volume = to.clamp(0, 200);
        self.set("mute", "no");
        // Kept for the next video. The player hears about it like any other setting.
        cx.defer(move |cx| prefs::set(cx, prefs::VOLUME, Some(json!(volume))));
        self.wake(cx);
    }

    fn mute(&mut self) {
        self.set("mute", if self.muted { "no" } else { "yes" });
    }

    fn key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let modifiers = event.keystroke.modifiers;
        if modifiers.control || modifiers.alt || modifiers.platform {
            return;
        }
        let jump = i64::from(prefs(cx).number(prefs::JUMP));
        match &*event.keystroke.key {
            "space" => self.pause(cx),
            "left" => self.jump(-jump, cx),
            "right" => self.jump(jump, cx),
            "up" => self.change_volume(5, cx),
            "down" => self.change_volume(-5, cx),
            "m" => self.mute(),
            "s" | "enter" => self.skip(cx),
            "n" => self.play_next(cx),
            "e" => self.toggle(Panel::Episodes, cx),
            "c" => self.toggle(Panel::Subtitles, cx),
            "v" => self.toggle(Panel::Voices, cx),
            "o" => self.toggle(Panel::Picture, cx),
            "i" => self.toggle(Panel::Stats, cx),
            "f" => self.full_screen(window, cx),
            "p" => self.toggle_mini(window, cx),
            "," => self.command(&["frame-back-step"]),
            "." => self.command(&["frame-step"]),
            "l" => self.repeat(cx),
            "h" => self.toggle_hdr(window, cx),
            "r" => self.command(&["sub-seek", "0"]),
            _ => return,
        }
        cx.stop_propagation();
    }

    /// What is open first, then the player.
    pub fn escape(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.panel.take().is_some() {
            cx.notify();
        } else if self.is_mini() {
            self.leave_mini(cx);
        } else if window.is_fullscreen() {
            window.toggle_fullscreen();
        } else {
            self.close(window, cx);
        }
    }

    /// The small window comes back to what it was first.
    fn full_screen(&mut self, window: &Window, cx: &mut Context<Self>) {
        if self.is_mini() {
            self.leave_mini(cx);
        } else {
            window.toggle_fullscreen();
        }
    }

    pub(super) fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.keep_on_top(false, window);
        self.leave_mini(cx);
        if window.is_fullscreen() {
            window.toggle_fullscreen();
        }
        cx.defer_in(window, |_, window, cx| shell::close_player(window, cx));
    }

    pub(super) fn keep_on_top(&mut self, on: bool, window: &Window) {
        if self.on_top == on {
            return;
        }
        self.on_top = on;
        let Some(handle) = super::video::handle(window) else {
            return;
        };
        let place = if on { HWND_TOPMOST } else { HWND_NOTOPMOST };
        let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE;
        // SAFETY: our own window.
        let _ = unsafe { SetWindowPos(handle, Some(place), 0, 0, 0, 0, flags) };
    }

    // ---- where the picture is

    /// The picture alone, without black sides: they are for the light of the film.
    fn picture_place(&self, window: &Window, cx: &App) -> Bounds<Pixels> {
        let room = window.viewport_size();
        let whole = Bounds::new(Point::default(), room);
        if self.is_mini() || prefs(cx).word(prefs::PICTURE) != "fit" || self.ratio <= 0. {
            return whole;
        }
        let ratio = self.ratio as f32;
        let width = room.width.min(room.height * ratio);
        Bounds::centered_at(whole.center(), size(width, width / ratio))
    }

    // ---- while it comes

    /// How much of what is needed to start is there, from 0 to 1.
    fn coming(&self) -> f32 {
        match &self.phase {
            Phase::Finding => 0.22,
            Phase::Opening => {
                let received = self
                    .sharing
                    .as_ref()
                    .map(|sharing| sharing.downloaded_bytes);
                let share = match received {
                    Some(bytes) => (bytes as f32 / TO_START).min(1.),
                    // A link says nothing: it is a matter of seconds.
                    None => 1. - (-self.began.elapsed().as_secs_f32() / 2.5).exp(),
                };
                0.25 + 0.7 * share
            }
            _ => 1.,
        }
    }

    /// The logo of the title, which fills with light as the video comes.
    fn filling(&self, wide: f32, share: f32, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let logo = self.meta.as_ref().and_then(|meta| meta.title.logo.clone());
        let room = window.viewport_size().width / pts(1., window);
        let (title, letters) = on_one_line(&self.title(), wide * 0.1, room * 0.9);
        let face = |window: &mut Window, cx: &mut App| {
            let logo = ui::logo(logo.as_deref(), wide, wide * 0.4, window, cx);
            logo.unwrap_or_else(|| {
                div()
                    .flex_none()
                    .font_family(look::display(cx))
                    .text_size(pt(letters))
                    .line_height(relative(1.1))
                    .font_weight(FontWeight::EXTRA_BOLD)
                    .whitespace_nowrap()
                    .child(title.clone())
            })
        };
        let (below, above) = (face(window, cx), face(window, cx));
        div()
            .relative()
            .flex_none()
            .child(below.opacity(0.22))
            .child(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .h_full()
                    .w(relative(share))
                    .overflow_hidden()
                    .child(above),
            )
    }

    /// What is under the words before the first picture: the title, out of focus.
    fn curtain(&self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let url = self.meta.as_ref().and_then(|meta| {
            let title = &meta.title;
            title.background_small.clone().or(title.background.clone())
        });
        let width = window.viewport_size().width;
        let soft = url.and_then(|url| finished(&url, width, Finish::Soft, window, cx));
        div()
            .absolute()
            .inset_0()
            .size_full()
            .bg(look::night())
            .children(soft.map(|soft| ui::cover(soft, px(0.))))
            .child(div().absolute().inset_0().bg(black().opacity(0.62)))
    }

    fn loader(&self, window: &mut Window, cx: &mut Context<Self>) -> Option<Div> {
        let covered = !matches!(self.phase, Phase::Playing);
        let wanted = if covered { 1. } else { 0. };
        let shown = ui::eased("curtain", 1., wanted, 0.55, window, cx).clamp(0., 1.);
        if shown < 0.01 {
            return None;
        }
        let curtain = self.curtain(window, cx).opacity(shown);
        let content = self.waiting_words(window, cx);
        // The picture is above the window, Windows would show it through.
        Some(
            div().absolute().inset_0().child(curtain).child(
                div()
                    .absolute()
                    .inset_0()
                    .opacity(shown)
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(pt(24.))
                    .px(pt(EDGE))
                    .child(content),
            ),
        )
    }

    fn waiting_words(&self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let column = || div().flex().flex_col().items_center().gap(pt(24.));
        let share = ui::eased("coming", 0., self.coming(), 1.1, window, cx).clamp(0., 1.);
        let said = |text: String| {
            ui::faint(text)
                .text_size(pt(16.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_center()
        };
        match &self.phase {
            Phase::Asking(at) => {
                let at = *at;
                column().child(self.filling(520., share, window, cx)).child(
                    div()
                        .flex()
                        .gap(pt(10.))
                        .on_mouse_down(MouseButton::Left, stop)
                        .child(
                            ui::go(
                                "resume",
                                Icon::PlayFull,
                                format!("Resume at {}", words::clock(at)),
                                cx,
                            )
                            .on_click(cx.listener(move |this, _, _, cx| this.open(at, cx))),
                        )
                        .child(
                            ui::pill("from-start", "From the beginning", window, cx)
                                .on_click(cx.listener(|this, _, _, cx| this.open(0, cx))),
                        ),
                )
            }
            Phase::Failed(_) if self.check.is_some() => column()
                .child(
                    ui::heading(self.title(), cx)
                        .max_w(pt(900.))
                        .line_clamp(2)
                        .text_center(),
                )
                .child(
                    said("The addon asks for a check in your browser".to_owned()).max_w(pt(520.)),
                )
                .child(
                    div()
                        .flex()
                        .gap(pt(10.))
                        .on_mouse_down(MouseButton::Left, stop)
                        .child(ui::go("check", Icon::Check, "Do the check", cx).on_click(
                            cx.listener(|this, _, _, cx| {
                                if let Some(page) = this.check.clone() {
                                    this.checking = true;
                                    crate::pages::outside(move |cx| cx.open_url(&page), cx);
                                }
                            }),
                        ))
                        .child(
                            ui::pill("again", "Try again", window, cx)
                                .on_click(cx.listener(|this, _, _, cx| this.try_again(cx))),
                        ),
                ),
            Phase::Failed(error) => {
                let says = match (self.wanted.live, error.code) {
                    (true, Code::SessionGone) => "This is over".to_owned(),
                    (true, Code::AllSourcesFailed) => "No link works right now".to_owned(),
                    _ => words::error(error),
                };
                let choose = match self.wanted.live {
                    true => "Choose a link",
                    false => "Choose a version",
                };
                column()
                    .child(
                        ui::heading(self.title(), cx)
                            .max_w(pt(900.))
                            .line_clamp(2)
                            .text_center(),
                    )
                    .child(said(says).max_w(pt(520.)))
                    .child(
                        div()
                            .flex()
                            .gap(pt(10.))
                            .on_mouse_down(MouseButton::Left, stop)
                            .child(
                                ui::go("again", Icon::Refresh, "Try again", cx)
                                    .on_click(cx.listener(|this, _, _, cx| this.try_again(cx))),
                            )
                            .child(ui::pill("other-version", choose, window, cx).on_click(
                                cx.listener(|this, _, _, cx| this.toggle(Panel::Version, cx)),
                            )),
                    )
            }
            _ => {
                let what = match self.phase {
                    Phase::Finding if self.wanted.live => "Connecting",
                    Phase::Finding => "Looking for the best version",
                    _ => "Starting",
                };
                let sharing = self.sharing.as_ref().map(|sharing| {
                    let speed = sharing.bytes_per_second as f64 / 1e6;
                    format!(" · {} people · {speed:.1} MB/s", sharing.people)
                });
                // What is received moves by itself.
                window.request_animation_frame();
                column()
                    .child(self.filling(520., share, window, cx))
                    // What was just tried, for a moment: on the same line, nothing moves.
                    .child(said(match &self.note {
                        Some(note) => note.text.clone(),
                        None => format!("{what}{}", sharing.unwrap_or_default()),
                    }))
            }
        }
    }

    /// The video waits for its next part.
    fn pausing(&self, window: &mut Window, cx: &mut Context<Self>) -> Option<Div> {
        let waits = matches!(self.phase, Phase::Playing) && self.waiting;
        let shown = ui::eased("pausing", 0., if waits { 1. } else { 0. }, 0.9, window, cx);
        if shown < 0.12 {
            return None;
        }
        let sharing = self.sharing.as_ref().map(|sharing| {
            let speed = sharing.bytes_per_second as f64 / 1e6;
            ui::faint(format!("{} people · {speed:.1} MB/s", sharing.people))
                .font_weight(FontWeight::SEMIBOLD)
        });
        window.request_animation_frame();
        // Again from the start of the logo each time it waits.
        let share = 1. - (-self.waits_since.elapsed().as_secs_f32() / 4.).exp();
        Some(
            div()
                .absolute()
                .inset_0()
                .opacity(shown.clamp(0., 1.))
                .bg(black().opacity(0.35))
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(pt(18.))
                .child(self.filling(260., share, window, cx))
                .children(sharing),
        )
    }

    // ---- the buttons

    fn volume_button(&self, window: &mut Window, cx: &mut Context<Self>) -> Stateful<Div> {
        let over = window.use_keyed_state("volume-over", cx, |_, _| false);
        let wanted = if *over.read(cx) { 1. } else { 0. };
        let open = ui::eased("volume-open", 0., wanted, 0.35, window, cx).clamp(0., 1.);
        let this = cx.weak_entity();
        let now = if self.muted { 0. } else { self.volume };
        let slider = Slider::new("volume", "Volume", (now / 100.) as f32, move |to, _, cx| {
            let to = (to * 20.).round() as i32 * 5;
            let _ = this.update(cx, |this, cx| {
                if this.muted || this.volume.round() as i32 != to {
                    this.volume = f64::from(to);
                    this.set("volume", to);
                    this.set_volume(to, cx);
                }
            });
        })
        .color(look::ink());
        let says = match self.muted {
            true => "Muted".to_owned(),
            false => format!("{} %", self.volume.round()),
        };
        let drawing = if self.muted || self.volume < 1. {
            icon(Icon::Volume, pt(24.)).opacity(0.45)
        } else {
            icon(Icon::Volume, pt(24.))
        };
        div()
            .id("volume-area")
            .flex()
            .items_center()
            .on_hover(move |inside, window, cx| {
                over.update(cx, |over, _| *over = *inside);
                window.refresh();
            })
            .child(
                ui::bare("mute", if self.muted { "Sound on" } else { "Mute" }, cx)
                    .size(pt(48.))
                    .rounded_full()
                    .opacity(0.9)
                    .hover(|style| style.opacity(1.))
                    .child(drawing)
                    .on_click(cx.listener(|this, _, _, _| this.mute())),
            )
            .when(open > 0.02, |area| {
                area.child(
                    div()
                        .w(pt(176. * open))
                        .opacity(open)
                        .overflow_hidden()
                        .flex()
                        .items_center()
                        .gap(pt(10.))
                        .child(div().w(pt(110.)).flex_none().child(slider))
                        .child(
                            ui::faint(says)
                                .flex_none()
                                .text_size(pt(14.))
                                .font_weight(FontWeight::SEMIBOLD),
                        ),
                )
            })
    }

    fn jump_button(&self, forward: bool, cx: &mut Context<Self>) -> Stateful<Div> {
        let by = i64::from(prefs(cx).number(prefs::JUMP));
        let (id, drawing, name) = match forward {
            true => ("forward", Icon::Forward10, format!("Forward {by} seconds")),
            false => ("backward", Icon::Back10, format!("Back {by} seconds")),
        };
        // The drawing says ten. Another choice of the user is written under the mouse.
        ui::tool(id, drawing, name, 26., cx)
            .size(pt(48.))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.jump(if forward { by } else { -by }, cx);
            }))
    }

    pub(super) fn pause_button(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let (drawing, name) = match self.paused {
            true => (Icon::PlayFull, "Play"),
            false => (Icon::Pause, "Pause"),
        };
        glass_button("pause", window, cx)
            .aria_label(name)
            .size(pt(48.))
            .child(icon(drawing, pt(22.)))
            .on_click(cx.listener(|this, _, _, cx| this.pause(cx)))
    }

    /// In the bottom left: what is playing. Then the time, then the buttons.
    fn controls(&self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let left = self.duration.saturating_sub(self.position);
        let shows_left = prefs(cx).on(prefs::TIME_LEFT);
        let time = match shows_left {
            true => format!("−{}", words::clock(left)),
            false => words::clock(self.duration),
        };
        let real_left = left as f64 / self.speed.max(0.1);
        let end = Local::now() + TimeDelta::milliseconds(real_left as i64);
        let live = self.wanted.live;
        let full = window.is_fullscreen();
        let above = self.episode().or_else(|| {
            let meta = self.meta.as_ref()?;
            meta.title.release_info.clone()
        });
        let small = |text: String| {
            div()
                .text_size(pt(14.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(look::dim())
                .child(text)
        };
        let times = div()
            .flex()
            .justify_between()
            .child(small(words::clock(self.position)))
            .child(
                div()
                    .flex()
                    .gap(pt(14.))
                    .child(small(format!("Ends at {}", end.format("%H:%M"))).opacity(0.75))
                    .child(
                        ui::bare("time-left", "Time left or whole time", cx)
                            .child(small(time))
                            .on_click(move |_, _, cx| {
                                prefs::set(cx, prefs::TIME_LEFT, Some(json!(!shows_left)));
                            }),
                    ),
            );
        let buttons = div()
            .mt(pt(10.))
            .flex()
            .items_center()
            .gap(pt(8.))
            .child(self.pause_button(window, cx))
            .child(self.jump_button(false, cx))
            .child(self.jump_button(true, cx))
            .child(self.volume_button(window, cx))
            .when(live, |line| line.child(self.live_button(cx)))
            .child(div().flex_1())
            .child(self.group(cx))
            .child(
                ui::round("mini", Icon::SmallWindow, "Small window", window, cx)
                    .on_click(cx.listener(|this, _, window, cx| this.toggle_mini(window, cx))),
            )
            .child(
                ui::round(
                    "full-screen",
                    Icon::FullScreen,
                    if full {
                        "Leave full screen"
                    } else {
                        "Full screen"
                    },
                    window,
                    cx,
                )
                .on_click(cx.listener(|this, _, window, cx| this.full_screen(window, cx))),
            );
        // A panel takes the place of the time and of the title. The episodes push everything aside.
        let open = self.panel.filter(|panel| *panel != Panel::Episodes);
        let wanted = if open.is_some() { 0. } else { 1. };
        let time_shown = ui::eased("time-shown", 1., wanted, 0.25, window, cx).clamp(0., 1.);
        let wanted = if self.panel == Some(Panel::Episodes) {
            1.
        } else {
            0.
        };
        let aside = ui::eased("aside", 0., wanted, 0.42, window, cx);
        let room = window.viewport_size().width / pts(1., window);
        // In a small window, the episodes are over the buttons.
        let aside = if room > 1000. { aside * 392. } else { 0. };
        div()
            .absolute()
            .left(pt(EDGE))
            .right(pt(EDGE + aside))
            .bottom(pt(32.))
            .on_mouse_down(MouseButton::Left, stop)
            .when(!live, |controls| {
                let about = div()
                    .relative()
                    .min_w_0()
                    .child(measured(&self.title_at))
                    .children(above.map(|text| {
                        ui::faint(text)
                            .mb(pt(4.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .truncate()
                    }))
                    .child(
                        div()
                            .font_family(look::display(cx))
                            .text_size(pt(34.))
                            // Less would cut the foot of a `y`.
                            .line_height(relative(1.25))
                            .font_weight(FontWeight::BOLD)
                            .truncate()
                            .child(self.title()),
                    );
                controls.child(
                    div()
                        .opacity(time_shown)
                        // As wide as its words.
                        .child(div().flex().child(about))
                        .child(self.timeline(window, cx).mt(pt(14.)))
                        .child(times),
                )
            })
            .child(buttons.relative().child(measured(&self.buttons_at)))
    }

    /// Back, and the window: at the top.
    fn top(&self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        div()
            .absolute()
            .top_0()
            .left_0()
            .w_full()
            .child(shell::drag_area())
            .child(
                div()
                    .absolute()
                    .left(pt(EDGE))
                    .top(pt(BAR))
                    .occlude()
                    .child(
                        ui::round("close-player", Icon::Back, "Back", window, cx)
                            .size(pt(44.))
                            .on_click(cx.listener(|this, _, window, cx| this.close(window, cx))),
                    ),
            )
            .children(shell::window_buttons(window))
    }

    /// The episodes, or the other matches, are one click away at the right.
    fn ear(&self, window: &mut Window, cx: &mut Context<Self>) -> Option<Div> {
        let series = self
            .meta
            .as_ref()
            .is_some_and(|meta| !meta.episodes.is_empty());
        // A panel would cover half of it.
        let taken = self.panel.is_some() || self.offered.is_some();
        if taken || !(series || self.has_other_matches()) {
            return None;
        }
        let name = if series { "Episodes" } else { "Other matches" };
        Some(
            div()
                .absolute()
                .right(pt(20.))
                .top(relative(0.5))
                .mt(pt(-38.))
                .on_mouse_down(MouseButton::Left, stop)
                .child(
                    glass_button("ear", window, cx)
                        .aria_label(name)
                        .w(pt(48.))
                        .h(pt(76.))
                        .child(icon(Icon::Left, pt(24.)))
                        .on_click(cx.listener(|this, _, _, cx| this.toggle(Panel::Episodes, cx))),
                ),
        )
    }

    // ---- what is offered

    /// Skip, the next episode, and what was just done: above the buttons.
    fn offers(&self, shown: f32, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let onward = self.onward().filter(|_| self.offered.is_none());
        let says = onward.map(|onward| match onward {
            Onward::To(_, says) => says,
            Onward::Next => "Next episode".to_owned(),
        });
        // It is there again with the other buttons.
        let fresh = self
            .part
            .is_some_and(|(_, since)| since.elapsed() < SKIP_SHOWN);
        let wanted = says.is_some() && (fresh || shown > 0.5);
        let there = ui::eased(
            "skip-shown",
            0.,
            if wanted { 1. } else { 0. },
            0.3,
            window,
            cx,
        );
        let skip = says.filter(|_| there > 0.01).map(|says| {
            ui::go("skip", Icon::Next, says, cx)
                .opacity(there.clamp(0., 1.))
                .on_click(cx.listener(|this, _, _, cx| this.skip(cx)))
        });
        let card = self.next_card(window, cx);
        let note = self.note.as_ref().map(|note| {
            let undo = note.undo;
            div()
                .relative()
                .min_h(pt(48.))
                .px(pt(20.))
                .py(pt(10.))
                .max_w(pt(460.))
                .flex()
                .items_center()
                .gap(pt(14.))
                .font_weight(FontWeight::SEMIBOLD)
                .on_mouse_down(MouseButton::Left, stop)
                .child(glass(pts(24., window), Glass::Panel))
                .child(note.text.clone())
                .children(undo.map(|at| {
                    ui::small("undo", "Undo", cx).on_click(cx.listener(move |this, _, _, cx| {
                        this.note = None;
                        this.jump_to(at, cx);
                    }))
                }))
        });
        // They go down when the buttons are away.
        let bottom = 56. + 150. * shown;
        div()
            .absolute()
            .bottom(pt(bottom))
            .left_0()
            .w_full()
            .px(pt(EDGE))
            .flex()
            .items_end()
            .justify_between()
            .child(div().children(note))
            .child(
                div()
                    .on_mouse_down(MouseButton::Left, stop)
                    .children(skip)
                    .children(card),
            )
    }

    fn next_card(&self, window: &mut Window, cx: &mut Context<Self>) -> Option<Div> {
        let since = self.offered?;
        let next = self.next.as_ref()?;
        let episode = next.episode.as_ref()?;
        let left = next.countdown_ms.map(|countdown| {
            let passed = since.elapsed().as_millis() as u64;
            countdown.saturating_sub(passed).div_ceil(1000)
        });
        let says = match left {
            Some(left) => format!("Next episode in {left} s"),
            None => "Next episode".to_owned(),
        };
        let name = format!(
            "{} · {}",
            words::episode(episode.season, episode.episode),
            episode.name
        );
        let still = episode.thumbnail.as_deref();
        let still = still.and_then(|url| picture(url, pts(320., window), window, cx));
        let hidden = prefs(cx).on(prefs::HIDE_UNSEEN);
        let still = still.filter(|_| !hidden);
        Some(
            div()
                .relative()
                .w(pt(344.))
                .p(pt(12.))
                .child(glass(pts(26., window), Glass::Panel))
                .children(still.map(|still| {
                    div()
                        .relative()
                        .w_full()
                        .h(pt(180.))
                        .mb(pt(12.))
                        .rounded(pt(16.))
                        .child(ui::cover(still, pts(16., window)))
                }))
                .child(
                    div()
                        .px(pt(6.))
                        .child(ui::faint(says).font_weight(FontWeight::SEMIBOLD))
                        .child(
                            div()
                                .text_size(pt(17.))
                                .font_weight(FontWeight::BOLD)
                                .truncate()
                                .child(name),
                        ),
                )
                .child(
                    div()
                        .mt(pt(12.))
                        .flex()
                        .gap(pt(8.))
                        .child(
                            ui::go("play-next", Icon::PlayFull, "Play now", cx)
                                .flex_1()
                                .h(pt(44.))
                                .on_click(cx.listener(|this, _, _, cx| this.play_next(cx))),
                        )
                        .child(
                            ui::small("watch-credits", "Watch the credits", cx)
                                .h(pt(44.))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.refused = true;
                                    this.offered = None;
                                    cx.notify();
                                })),
                        ),
                ),
        )
    }

    /// Paused: what this episode is about.
    fn pause_info(&self, window: &mut Window, cx: &mut Context<Self>) -> Option<Div> {
        let playing = matches!(self.phase, Phase::Playing);
        let hidden = self.panel.is_some() || self.is_mini() || self.wanted.live;
        let wanted = self.paused && playing && !hidden && prefs(cx).on(prefs::PAUSE_INFO);
        let shown = ui::eased(
            "pause-info",
            0.,
            if wanted { 1. } else { 0. },
            0.5,
            window,
            cx,
        );
        if shown < 0.01 {
            return None;
        }
        let meta = self.meta.clone()?;
        let mut episodes = meta.episodes.iter();
        let episode = episodes.find(|e| e.video_id == self.wanted.video_id);
        let text = match episode {
            Some(episode) => episode.overview.clone(),
            None => meta.title.description.clone(),
        };
        Some(
            div()
                .absolute()
                .left(pt(EDGE))
                .top(pt(BAR + 80.))
                .w(pt(460.))
                .opacity(shown.clamp(0., 1.))
                .children(episode.map(|episode| {
                    let number = words::episode(episode.season, episode.episode);
                    div()
                        .text_size(pt(18.))
                        .font_weight(FontWeight::BOLD)
                        .child(format!("{number} · {}", episode.name))
                }))
                .children(text.map(|text| {
                    div()
                        .mt(pt(8.))
                        .text_size(pt(16.))
                        .line_height(relative(1.5))
                        .line_clamp(6)
                        .text_ellipsis()
                        .child(text)
                })),
        )
    }

    /// Dark enough behind the words, and nothing else.
    fn shades(&self, shown: f32) -> Div {
        let shade = |angle: f32, strength: f32, until: f32| {
            ui::veil(
                angle,
                (black().opacity(strength), 0.),
                (black().opacity(0.), until),
            )
        };
        let paused = self.paused && matches!(self.phase, Phase::Playing);
        div()
            .absolute()
            .inset_0()
            .opacity(shown)
            .child(shade(0., 0.84, 0.42))
            .child(shade(180., 0.5, 0.2))
            .when(paused, |shades| shades.child(shade(90., 0.6, 0.55)))
    }

    /// Subtitles go up only when they would touch the buttons, and only as much as needed.
    fn lift_subtitles(&mut self, up: bool, window: &mut Window, cx: &mut Context<Self>) {
        let usual = prefs(cx).number(prefs::SUB_HEIGHT).min(40) as f32;
        let place = self.picture_place(window, cx);
        let floor = up.then(|| self.floor(place, window, cx));
        let wanted = subtitles_at(place, floor, usual);
        let at = ui::eased("subtitles-at", wanted, wanted, 0.3, window, cx);
        if self.lifted.is_none_or(|known| (known - at).abs() > 0.03) {
            self.lifted = Some(at);
            self.set("sub-pos", format!("{at:.2}"));
        }
    }

    /// What the subtitles must stay above.
    fn floor(&self, place: Bounds<Pixels>, window: &Window, cx: &App) -> Pixels {
        let gap = pts(SUB_GAP, window);
        // A panel hides the title and the time.
        if self.panel.is_some_and(|panel| panel != Panel::Episodes) {
            return self.buttons_at.get().top() - gap;
        }
        let title = self.title_at.get();
        let size = prefs(cx).number(prefs::SUB_SIZE) as f32 / 100.;
        let widest = place.size.height * (SUB_WIDTH * size);
        let beside = title.right() + gap < place.center().x - widest / 2.;
        let top = if beside {
            self.timeline.top()
        } else {
            title.top()
        };
        top - gap
    }
}

/// Between the subtitles and what is under them, in points.
const SUB_GAP: f32 = 16.;
/// A long line of subtitles, 42 letters, for a picture one high.
const SUB_WIDTH: f32 = 0.92;
/// What mpv leaves under the subtitles at the lowest: 34 lines of 720.
const SUB_MARGIN: f32 = 34. / 720.;

/// Where mpv writes the subtitles, in hundredths of the picture from its top: at their `usual` height,
/// or just above the `floor`.
fn subtitles_at(picture: Bounds<Pixels>, floor: Option<Pixels>, usual: f32) -> f32 {
    let usual = 100. - usual;
    let room = picture.size.height * (1. - SUB_MARGIN);
    if room <= px(0.) {
        return usual;
    }
    let highest = floor.map_or(usual, |floor| (floor - picture.top()) / room * 100.);
    usual.min(highest).max(0.)
}

impl Render for Player {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        look::follow(None, cx);
        let mini = self.is_mini();
        let playing = matches!(self.phase, Phase::Playing);
        let shows = self.shows_controls() && !mini;
        self.lift_subtitles(shows && playing && !self.wanted.live, window, cx);
        let wanted = if shows && playing { 1. } else { 0. };
        let shown = ui::eased("controls-shown", 0., wanted, 0.3, window, cx).clamp(0., 1.);
        let wanted = if shows { 1. } else { 0. };
        let top_shown = ui::eased("top-shown", 1., wanted, 0.3, window, cx).clamp(0., 1.);
        let focus = self.focus.clone();
        let place = self.picture_place(window, cx);
        let light = prefs(cx).on(prefs::FILM_LIGHT) && !mini;
        let loader = self.loader(window, cx);
        let pausing = self.pausing(window, cx);
        let pause_info = self.pause_info(window, cx);
        // A panel takes their place.
        let offers =
            (playing && !mini && self.panel.is_none()).then(|| self.offers(shown, window, cx));
        let top = (top_shown > 0.01).then(|| self.top(window, cx).opacity(top_shown));
        let controls = (shown > 0.01).then(|| self.controls(window, cx).opacity(shown));
        let ear = (shown > 0.01).then(|| self.ear(window, cx)).flatten();
        let score = (self.wanted.live && !mini)
            .then(|| self.score(window, cx))
            .flatten();
        let panel = self.panel(window, cx);
        let small = mini.then(|| self.mini_controls(window, cx));
        let faster = self.faster(window, cx);
        div()
            .id("player")
            .size_full()
            .relative()
            .track_focus(&self.focus)
            .key_context("Player")
            .text_color(look::ink())
            .on_action(cx.listener(|this, _: &shell::Back, window, cx| this.escape(window, cx)))
            .on_key_down(cx.listener(Self::key))
            .on_mouse_move(cx.listener(|this, _, _, cx| this.wake(cx)))
            .capture_any_mouse_up(cx.listener(move |this, _, window, cx| {
                this.let_go(cx);
                this.touched = true;
                // A button that was clicked would keep the keys for itself.
                focus.focus(window, cx);
            }))
            .children(self.video.as_ref().map(|video| video.layer(place, light)))
            .child(
                div()
                    .id("picture")
                    .absolute()
                    .size_full()
                    .on_mouse_down(MouseButton::Left, cx.listener(Self::press))
                    .on_click(cx.listener(|this, event: &ClickEvent, window, cx| {
                        if this.press.used {
                            return;
                        }
                        if event.click_count() == 2 {
                            this.full_screen(window, cx);
                        }
                        if this.panel.take().is_none() {
                            this.pause(cx);
                        }
                        cx.notify();
                    })),
            )
            .child(self.held_mouse(cx))
            .when(shown > 0.01, |player| player.child(self.shades(shown)))
            .children(pause_info)
            .children(loader)
            .children(pausing)
            .children(offers)
            .children(controls)
            .children(ear)
            .children(top)
            .children(score)
            .children(small)
            .children(panel)
            .children(faster)
    }
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    #[test]
    fn a_long_name_stays_in_the_window() {
        assert_eq!(on_one_line("Dune", 52., 1300.), ("Dune".to_owned(), 52.));
        let (name, letters) = on_one_line(&"Long ".repeat(40), 52., 1300.);
        assert!(name.ends_with('…') && name.len() < 70, "{name}");
        assert!((25. ..40.).contains(&letters), "{letters}");
        assert_eq!(on_one_line("", 52., 1300.).0, "");
    }

    #[test]
    fn subtitles_only_go_up_when_they_touch_the_buttons() {
        // A window of 1440 × 900, whose line of the time is at 776.
        let floor = Some(px(760.));
        let shown = |ratio: f32| {
            let height = f32::min(900., 1440. / ratio);
            let place = Bounds::new(
                point(px(0.), px((900. - height) / 2.)),
                size(px(1440.), px(height)),
            );
            (
                subtitles_at(place, None, 6.),
                subtitles_at(place, floor, 6.),
                place,
            )
        };
        let (alone, lifted, _) = shown(2.39);
        assert_eq!((alone, lifted), (94., 94.), "far above the buttons already");
        for ratio in [16. / 9., 4. / 3.] {
            let (alone, lifted, place) = shown(ratio);
            assert_eq!(alone, 94.);
            assert!(lifted < alone && lifted > 80., "{ratio}: {lifted}");
            // Their last line ends exactly at the floor.
            let end = place.top() + place.size.height * (1. - SUB_MARGIN) * (lifted / 100.);
            assert!((end - px(760.)).abs() < px(0.1));
        }
    }
}
