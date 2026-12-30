//! The pieces every page is made of. Lengths are in points: one is a pixel in a window of
//! 1440 × 900, and everything grows with the window.

use std::rc::Rc;
use std::sync::OnceLock;
use std::time::Instant;

use film_core::catalog::content::Title;
use film_core::error::Error;
use gpui_kit::component::Sizable;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

pub use crate::cards::*;
use crate::glass::{Clock, Glass, SLIDER_THUMB, Slider, glass, glass_button, still};
use crate::icons::{Icon, icon};
use crate::look;
use crate::prefs::{self, prefs};
use crate::shell::Back;
use crate::words;

/// Between the sides of the window and what is in it.
pub const EDGE: f32 = 48.;
/// Where the bar at the top begins: above it is the strip of the window.
pub const BAR: f32 = 40.;
/// Under the bar.
pub const TOP: f32 = BAR + 88.;

pub const fn pt(points: f32) -> Rems {
    rems(points / 16.)
}

pub fn pts(points: f32, window: &Window) -> Pixels {
    window.rem_size() * (points / 16.)
}

pub fn gap(cx: &App) -> f32 {
    prefs(cx).number(prefs::SPACE) as f32
}

pub fn corners(cx: &App) -> f32 {
    prefs(cx).number(prefs::CORNERS) as f32
}

/// Around what the keyboard is on.
pub fn ring(cx: &App) -> impl FnOnce(StyleRefinement) -> StyleRefinement + use<> {
    let color = look::accent(cx);
    move |style| {
        style.shadow(vec![BoxShadow {
            color,
            offset: point(px(0.), px(0.)),
            blur_radius: px(0.),
            spread_radius: px(2.5),
            inset: false,
        }])
    }
}

// ---- words

/// The name of a page.
pub fn heading(name: impl Into<SharedString>, cx: &App) -> Div {
    div()
        .font_family(look::display(cx))
        .text_size(pt(38.))
        .line_height(relative(1.15))
        .font_weight(FontWeight::BOLD)
        .child(name.into())
}

/// The name of a row.
pub fn subheading(name: impl Into<SharedString>, cx: &App) -> Div {
    div()
        .font_family(look::display(cx))
        .text_size(pt(21.))
        .line_height(relative(1.2))
        .font_weight(look::titles(cx))
        .child(name.into())
}

/// Less important words.
pub fn faint(text: impl Into<SharedString>) -> Div {
    div().text_color(look::dim()).child(text.into())
}

/// A value that goes smoothly to `wanted`. It is remembered under `id` while it is drawn, and starts
/// from `first`.
pub fn eased(
    id: impl Into<ElementId>,
    first: f32,
    wanted: f32,
    seconds: f32,
    window: &mut Window,
    cx: &mut App,
) -> f32 {
    let state = window.use_keyed_state(id, cx, |_, _| (still(first), Clock::default()));
    let (beat, calm) = (window.refresh_interval(cx), cx.reduce_motion());
    let spring = look::motion(seconds, cx);
    let (now, moving) = state.update(cx, |(now, clock), _| {
        if calm || spring.is_settled(*now, wanted, 0.002) {
            *now = still(wanted);
            clock.stop();
            return (wanted, false);
        }
        *now = spring.step(*now, wanted, clock.tick(beat));
        (now.position, true)
    });
    if moving {
        window.request_animation_frame();
    }
    now
}

/// The large picture behind a page. Another one comes over it, softly, once it is there.
#[derive(Default)]
pub struct Backdrop {
    before: Option<SharedString>,
    now: Option<SharedString>,
    shown: SpringState,
    clock: Clock,
}

impl Backdrop {
    /// Fills its parent.
    pub fn draw(&mut self, url: Option<&str>, window: &mut Window, cx: &mut App) -> Div {
        if self.now.as_deref() != url {
            if self.shown.position > 0.5 {
                self.before = self.now.take();
            }
            self.now = url.map(SharedString::from);
            self.shown = still(0.);
            self.clock.stop();
        }
        let width = window.viewport_size().width;
        let mut here = |url: &Option<SharedString>, cx: &mut App| {
            crate::pictures::picture(url.as_deref()?, width, window, cx)
        };
        let new = here(&self.now, cx);
        let done = self.shown.position >= 1.;
        let old = if done { None } else { here(&self.before, cx) };
        if new.is_some() && !done {
            let spring = look::motion(0.6, cx);
            if cx.reduce_motion() || spring.is_settled(self.shown, 1., 0.004) {
                self.shown = still(1.);
                self.clock.stop();
            } else {
                let past = self.clock.tick(window.refresh_interval(cx));
                self.shown = spring.step(self.shown, 1., past);
            }
            window.request_animation_frame();
        }
        let shown = self.shown.position.clamp(0., 1.);
        let layer = || div().absolute().inset_0().size_full();
        layer()
            .children(old.map(|picture| layer().child(cover(picture, px(0.)))))
            .children(new.map(|picture| layer().opacity(shown).child(cover(picture, px(0.)))))
    }
}

/// The page goes away under the bar once it has moved: two texts are never read one through the other.
pub fn top_edge(offset: f32, window: &Window, cx: &App) -> Div {
    let share = (offset / f32::from(pts(90., window))).clamp(0., 1.);
    let page = look::page(cx);
    let height = BAR + 100.;
    // Nothing is seen behind the words of the bar, which is 44 high.
    let whole = (BAR + 44.) / height;
    div()
        .absolute()
        .top_0()
        .left_0()
        .w_full()
        .h(pt(height))
        .opacity(share)
        .bg(linear_gradient(
            180.,
            linear_color_stop(page, whole),
            linear_color_stop(page.opacity(0.), 1.),
        ))
}

/// The year, how long, how good, what kind: on one line.
pub fn facts(title: &Title, seasons: Option<usize>, cx: &App) -> Div {
    let strong = |text: String| div().text_color(look::ink()).child(text);
    let year = title.release_info.as_deref().map(|years| {
        // `2023-` is still going on.
        years.trim_end_matches(['-', '–']).to_owned()
    });
    let seasons = seasons.map(words::seasons);
    let length = title.runtime_ms.filter(|ms| *ms > 0).map(words::length);
    let rating = title.rating.filter(|rating| *rating > 0.);
    let genres: Vec<&str> = title.genres.iter().take(3).map(String::as_str).collect();
    div()
        .flex()
        .items_center()
        .gap(pt(12.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(look::dim())
        .children(year.filter(|year| !year.is_empty()).map(strong))
        .children(seasons.or(length).map(strong))
        .children(rating.map(|rating| {
            div()
                .flex()
                .items_center()
                .gap(pt(5.))
                .text_color(look::ink())
                .child(icon(Icon::Star, pt(13.)).text_color(look::accent(cx)))
                .child(format!("{rating:.1}"))
        }))
        .when(!genres.is_empty(), |line| line.child(genres.join(", ")))
}

// ---- states

/// One light crosses the whole window, over everything that is on its way: in this many seconds.
const SWEEP: f32 = 1.7;

/// Where something will be. The light that passes says that it is coming.
pub fn blank(width: impl Into<Length>, height: impl Into<Length>, cx: &App) -> Div {
    let calm = cx.reduce_motion();
    let corner = corners(cx);
    let light = canvas(
        |_, _, _| {},
        move |bounds, (), window, _| {
            let round = pts(corner, window).min(bounds.size.height / 2.);
            window.paint_quad(fill(bounds, look::fill()).corner_radii(round));
            if !calm {
                paint_light(bounds, round, window);
                window.request_animation_frame();
            }
        },
    );
    div()
        .relative()
        .flex_none()
        .w(width.into())
        .h(height.into())
        .child(light.absolute().inset_0().size_full())
}

/// The part of the passing light that is over `bounds`: all of them share the same one.
fn paint_light(bounds: Bounds<Pixels>, round: Pixels, window: &mut Window) {
    static BEGAN: OnceLock<Instant> = OnceLock::new();
    let passed = BEGAN.get_or_init(Instant::now).elapsed().as_secs_f32();
    let room = window.viewport_size().width;
    let wide = room * 0.34;
    let middle = (room + wide * 2.) * ((passed / SWEEP).fract()) - wide;
    // Two halves: a gradient has two colours.
    for (from, to, rising) in [
        (middle - wide, middle, true),
        (middle, middle + wide, false),
    ] {
        let (left, right) = (from.max(bounds.left()), to.min(bounds.right()));
        if right - left < px(1.) {
            continue;
        }
        let share = |x: Pixels| {
            let share = (x - from) / wide;
            if rising { share } else { 1. - share }
        };
        let light = |x: Pixels| white().opacity(0.085 * share(x).clamp(0., 1.));
        let part = Bounds::from_corners(point(left, bounds.top()), point(right, bounds.bottom()));
        let mut corners = Corners::default();
        if left <= bounds.left() + px(0.5) {
            (corners.top_left, corners.bottom_left) = (round, round);
        }
        if right >= bounds.right() - px(0.5) {
            (corners.top_right, corners.bottom_right) = (round, round);
        }
        let shade = linear_gradient(
            90.,
            linear_color_stop(light(left), 0.),
            linear_color_stop(light(right), 1.),
        );
        window.paint_quad(fill(part, shade).corner_radii(corners));
    }
}

/// KK, which fills with light once, slower and slower: a whole page is on its way.
pub fn coming(window: &mut Window, cx: &mut App) -> Div {
    let began = window.use_keyed_state("coming", cx, |_, _| Instant::now());
    let passed = began.read(cx).elapsed().as_secs_f32();
    let share = 1. - (-passed / 1.1).exp();
    if share < 0.995 {
        window.request_animation_frame();
    }
    let logo = || icon(Icon::Logo, pt(56.)).w(pt(157.)).h(pt(56.));
    div()
        .relative()
        .flex_none()
        .child(logo().opacity(0.16))
        .child(
            div()
                .absolute()
                .top_0()
                .left_0()
                .h_full()
                .w(relative(share))
                .overflow_hidden()
                .child(logo()),
        )
}

/// How much of a picture is seen: it comes softly when it was not there at first, and is there at
/// once when it was.
pub fn arrived(id: impl Into<ElementId>, here: bool, window: &mut Window, cx: &mut App) -> f32 {
    let now = if here { 1. } else { 0. };
    eased(id, now, now, 0.35, window, cx).clamp(0., 1.)
}

/// A row on its way.
pub fn blank_shelf(cx: &App) -> Div {
    let (width, height) = poster(cx);
    div()
        .flex_none()
        .px(pt(EDGE))
        .pb(pt(36.))
        .child(blank(pt(190.), pt(20.), cx).mb(pt(18.)))
        .child(
            div()
                .flex()
                .gap(pt(gap(cx)))
                .overflow_hidden()
                .children((0..12).map(|_| blank(pt(width), pt(height), cx))),
        )
}

pub fn waiting(cx: &App) -> AnyElement {
    let (width, height) = poster(cx);
    div()
        .flex()
        .flex_wrap()
        .gap(pt(gap(cx)))
        .children((0..14).map(|_| blank(pt(width), pt(height), cx)))
        .into_any_element()
}

pub fn failed(
    error: &Error,
    again: impl Fn(&mut Window, &mut App) + 'static,
    cx: &App,
) -> AnyElement {
    div()
        .flex()
        .flex_col()
        .items_start()
        .gap(pt(14.))
        .child(faint(words::error(error)).max_w(pt(520.)))
        .child(small("try-again", "Try again", cx).on_click(move |_, window, cx| again(window, cx)))
        .into_any_element()
}

// ---- buttons

/// A button without any look: a name for those who do not see it, and the keyboard.
pub fn bare(id: impl Into<ElementId>, name: impl Into<SharedString>, cx: &App) -> Stateful<Div> {
    div()
        .id(id.into())
        .role(Role::Button)
        .aria_label(name)
        .tab_index(0)
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .whitespace_nowrap()
        .font_weight(FontWeight::SEMIBOLD)
        .focus_visible(ring(cx))
}

/// The main button of a page. There is one.
pub fn go(
    id: impl Into<ElementId>,
    drawing: Icon,
    name: impl Into<SharedString>,
    cx: &App,
) -> Stateful<Div> {
    let name = name.into();
    bare(id, name.clone(), cx)
        .h(pt(48.))
        .px(pt(22.))
        .gap(pt(9.))
        .rounded_full()
        .bg(look::ink())
        .text_color(look::night())
        .text_size(pt(16.))
        .hover(|style| style.bg(look::ink().opacity(0.88)))
        .active(|style| style.bg(look::ink().opacity(0.74)))
        .child(icon(drawing, pt(18.)).text_color(look::night()))
        .child(name)
}

/// A button of glass with words.
pub fn pill(
    id: impl Into<ElementId>,
    name: impl Into<SharedString>,
    window: &mut Window,
    cx: &mut App,
) -> Stateful<Div> {
    let name = name.into();
    glass_button(id, window, cx)
        .aria_label(name.clone())
        .h(pt(48.))
        .px(pt(22.))
        .gap(pt(9.))
        .text_size(pt(16.))
        .font_weight(FontWeight::SEMIBOLD)
        .whitespace_nowrap()
        .child(name)
}

/// A round button of glass with an icon. The name is said under the mouse.
pub fn round(
    id: impl Into<ElementId>,
    drawing: Icon,
    name: impl Into<SharedString>,
    window: &mut Window,
    cx: &mut App,
) -> Stateful<Div> {
    let name = name.into();
    glass_button(id, window, cx)
        .aria_label(name.clone())
        .size(pt(48.))
        .child(icon(drawing, pt(20.)))
        .tooltip(tip(name))
}

/// A small button on a surface.
pub fn small(id: impl Into<ElementId>, name: impl Into<SharedString>, cx: &App) -> Stateful<Div> {
    let name = name.into();
    bare(id, name.clone(), cx)
        .h(pt(38.))
        .px(pt(17.))
        .rounded_full()
        .bg(look::fill_more())
        .text_size(pt(15.))
        .hover(|style| style.bg(white().opacity(0.24)))
        .active(|style| style.bg(white().opacity(0.32)))
        .child(name)
}

/// An icon alone, without a surface. The name is said under the mouse.
pub fn tool(
    id: impl Into<ElementId>,
    drawing: Icon,
    name: impl Into<SharedString>,
    size: f32,
    cx: &App,
) -> Stateful<Div> {
    let name = name.into();
    bare(id, name.clone(), cx)
        .relative()
        .size(pt(44.))
        .rounded_full()
        .opacity(0.86)
        .hover(|style| style.opacity(1.))
        .active(|style| style.opacity(0.6))
        .child(icon(drawing, pt(size)))
        .tooltip(tip(name))
}

struct Tip(SharedString);

impl Render for Tip {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .mt(pt(6.))
            .h(pt(32.))
            .px(pt(12.))
            .relative()
            .flex()
            .items_center()
            .font_family(look::font(cx))
            .text_size(pt(14.))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(look::ink())
            .child(glass(px(999.), Glass::Panel))
            .child(self.0.clone())
    }
}

/// What a button does, under the mouse.
pub fn tip(name: impl Into<SharedString>) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    let name = name.into();
    move |_, cx| cx.new(|_| Tip(name.clone())).into()
}

struct About(SharedString);

impl Render for About {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .mt(pt(6.))
            .w(pt(340.))
            .px(pt(18.))
            .py(pt(14.))
            .relative()
            .font_family(look::font(cx))
            .text_size(pt(14.5))
            .line_height(relative(1.45))
            .font_weight(FontWeight::MEDIUM)
            .text_color(look::ink())
            .child(glass(pts(18., window), Glass::Panel))
            .child(div().line_clamp(8).text_ellipsis().child(self.0.clone()))
    }
}

/// A few lines about something, under the mouse.
pub fn tip_about(
    text: impl Into<SharedString>,
) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    let text = text.into();
    move |_, cx| cx.new(|_| About(text.clone())).into()
}

/// Less, a value, more.
pub fn step(
    id: &'static str,
    value: impl Into<SharedString>,
    cx: &App,
    change: impl Fn(bool, &mut Window, &mut App) + 'static,
) -> Div {
    let change = Rc::new(change);
    let button = |name: &'static str, drawing: Icon, more: bool| {
        let change = change.clone();
        bare((id, usize::from(more)), name, cx)
            .size(pt(36.))
            .rounded_full()
            .hover(|style| style.bg(look::fill_more()))
            .child(icon(drawing, pt(18.)))
            .on_click(move |_, window, cx| change(more, window, cx))
    };
    div()
        .flex_none()
        .flex()
        .items_center()
        .h(pt(36.))
        .rounded_full()
        .bg(look::fill())
        .child(button("Less", Icon::Minus, false))
        .child(
            div()
                .min_w(pt(62.))
                .text_center()
                .font_weight(FontWeight::SEMIBOLD)
                .child(value.into()),
        )
        .child(button("More", Icon::Plus, true))
}

/// A slider with a name under each of its places, and a detail. `width` is in points.
pub fn ladder(
    id: &'static str,
    name: &'static str,
    places: Vec<(String, Option<String>)>,
    chosen: Option<usize>,
    width: f32,
    picked: impl Fn(usize, &mut Window, &mut App) + 'static,
) -> Div {
    let count = places.len();
    let share = move |n: usize| match count {
        0 | 1 => 0.5,
        _ => n as f32 / (count - 1) as f32,
    };
    // The thumb stays inside its track: the words are under its middle.
    let way = width - SLIDER_THUMB.width;
    let names = places.into_iter().enumerate().map(|(n, (place, detail))| {
        let on = chosen == Some(n);
        div()
            .absolute()
            .top_0()
            .left(pt(SLIDER_THUMB.width / 2. + way * share(n) - 60.))
            .w(pt(120.))
            .text_center()
            .text_size(pt(14.))
            .line_height(relative(1.3))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(if on { look::ink() } else { look::dim() })
            .child(place)
            .children(detail.map(|detail| {
                div()
                    .text_size(pt(13.))
                    .font_weight(FontWeight::MEDIUM)
                    .child(detail)
            }))
    });
    let names: Vec<_> = names.collect();
    let slider = Slider::new(id, name, chosen.map_or(0., share), move |to, window, cx| {
        picked((to * (count - 1) as f32).round() as usize, window, cx);
    })
    .steps(count);
    div()
        .w(pt(width))
        .when(count > 1, |ladder| ladder.child(slider))
        .child(div().relative().w_full().h(pt(42.)).children(names))
}

/// Where the user writes.
pub fn field(input: &Entity<InputState>, id: &'static str, search: bool) -> Div {
    div()
        .relative()
        .w_full()
        .h(pt(46.))
        .flex()
        .items_center()
        .gap(pt(10.))
        .px(pt(18.))
        .rounded_full()
        .bg(look::fill())
        .font_weight(FontWeight::SEMIBOLD)
        .when(search, |field| {
            field.child(icon(Icon::Search, pt(18.)).opacity(0.7))
        })
        .child(
            div().flex_1().min_w_0().child(
                Input::new(input)
                    .id(id)
                    .large()
                    .appearance(false)
                    .bordered(false)
                    .focus_bordered(false),
            ),
        )
}

// ---- lists of choices

/// One line of a menu.
#[derive(Clone, Default)]
pub struct Line {
    pub name: SharedString,
    pub flag: Option<SharedString>,
    pub icon: Option<Icon>,
    pub count: Option<SharedString>,
}

impl<T: Into<SharedString>> From<T> for Line {
    fn from(name: T) -> Self {
        Self {
            name: name.into(),
            ..Self::default()
        }
    }
}

#[derive(Default)]
struct Opened {
    open: bool,
    at: Option<Bounds<Pixels>>,
    grown: SpringState,
    clock: Clock,
    scroll: Option<Entity<Scroll>>,
    /// The list has the keyboard while it is open, then gives it back.
    focus: Option<FocusHandle>,
    before: Option<FocusHandle>,
}

type Picked = Rc<dyn Fn(usize, &mut Window, &mut App)>;

/// A button that opens a list of glass under it. `face` is what the button shows.
#[derive(IntoElement)]
pub struct Menu {
    id: ElementId,
    face: Stateful<Div>,
    lines: Vec<Line>,
    chosen: Option<usize>,
    picked: Picked,
}

impl Menu {
    pub fn new(
        id: impl Into<ElementId>,
        face: Stateful<Div>,
        lines: impl IntoIterator<Item = impl Into<Line>>,
        chosen: Option<usize>,
        picked: impl Fn(usize, &mut Window, &mut App) + 'static,
    ) -> Self {
        Self {
            id: id.into(),
            face,
            lines: lines.into_iter().map(Into::into).collect(),
            chosen,
            picked: Rc::new(picked),
        }
    }
}

/// The usual button of a list: what is chosen, and an arrow.
pub fn select(
    id: impl Into<ElementId>,
    name: impl Into<SharedString>,
    lines: Vec<Line>,
    chosen: Option<usize>,
    cx: &App,
    picked: impl Fn(usize, &mut Window, &mut App) + 'static,
) -> Menu {
    let id = id.into();
    let now = chosen
        .and_then(|n| lines.get(n))
        .cloned()
        .unwrap_or_default();
    let face = bare((id.clone(), "face"), name, cx)
        .h(pt(44.))
        .min_w(pt(196.))
        .pl(pt(18.))
        .pr(pt(14.))
        .gap(pt(9.))
        .rounded_full()
        .bg(look::fill())
        .text_size(pt(15.5))
        .hover(|style| style.bg(look::fill_more()))
        .children(now.flag.map(|code| crate::icons::flag(&code, 22.)))
        .child(div().flex_1().child(now.name))
        .child(icon(Icon::Down, pt(18.)).opacity(0.65));
    Menu::new(id, face, lines, chosen, picked)
}

impl RenderOnce for Menu {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let state = window.use_keyed_state(self.id.clone(), cx, |_, _| Opened::default());
        let (place, toggle) = (state.clone(), state.clone());
        let (open, at) = {
            let state = state.read(cx);
            (state.open, state.at)
        };
        let track = canvas(
            move |bounds, _, cx| place.update(cx, |state, _| state.at = Some(bounds)),
            |_, (), _, _| {},
        );
        let Self {
            id,
            face,
            lines,
            chosen,
            picked,
        } = self;
        let list = at.filter(|_| open).map(|at| {
            let list = List {
                id,
                state,
                at,
                lines,
                chosen,
                picked,
            };
            list.draw(window, cx)
        });
        div()
            .relative()
            .flex_none()
            .child(face.on_click(move |_, window, cx| {
                if toggle.read(cx).open {
                    return close(&toggle, window, cx);
                }
                let before = window.focused(cx);
                let focus = cx.focus_handle();
                focus.focus(window, cx);
                toggle.update(cx, |state, cx| {
                    state.open = true;
                    state.grown = still(0.);
                    state.clock.stop();
                    state.focus = Some(focus);
                    state.before = before;
                    cx.notify();
                });
                window.refresh();
            }))
            .child(track.absolute().inset_0().size_full())
            .children(list)
    }
}

fn close(state: &Entity<Opened>, window: &mut Window, cx: &mut App) {
    let before = state.update(cx, |state, cx| {
        state.open = false;
        state.focus = None;
        cx.notify();
        state.before.take()
    });
    if let Some(before) = before {
        before.focus(window, cx);
    }
    window.refresh();
}

/// An open list.
struct List {
    id: ElementId,
    state: Entity<Opened>,
    at: Bounds<Pixels>,
    lines: Vec<Line>,
    chosen: Option<usize>,
    picked: Picked,
}

impl List {
    fn scroll(&self, cx: &mut App) -> Entity<Scroll> {
        if let Some(scroll) = self.state.read(cx).scroll.clone() {
            return scroll;
        }
        let scroll = cx.new(|_| Scroll::default());
        self.state
            .update(cx, |state, _| state.scroll = Some(scroll.clone()));
        scroll
    }

    fn row(&self, n: usize, line: &Line, cx: &App) -> Stateful<Div> {
        let on = self.chosen == Some(n);
        let (picked, state) = (self.picked.clone(), self.state.clone());
        let id = ElementId::from((self.id.clone(), format!("line-{n}")));
        bare(id, line.name.clone(), cx)
            .role(Role::ListBoxOption)
            .aria_selected(on)
            .w_full()
            .h(pt(42.))
            .pl(pt(12.))
            .pr(pt(10.))
            .gap(pt(11.))
            .rounded(pt(14.))
            .text_size(pt(15.))
            .hover(|style| style.bg(look::fill_more()))
            .children(line.flag.clone().map(|code| crate::icons::flag(&code, 22.)))
            .children(line.icon.map(|which| icon(which, pt(20.)).flex_none()))
            .child(div().flex_1().min_w_0().truncate().child(line.name.clone()))
            .children(line.count.clone().map(faint))
            .child(icon(Icon::Check, pt(18.)).opacity(if on { 1. } else { 0. }))
            .on_click(move |_, window, cx| {
                close(&state, window, cx);
                picked(n, window, cx);
            })
    }

    /// One more picture of its opening.
    fn tick(&self) -> impl IntoElement + use<> {
        let state = self.state.clone();
        canvas(
            |_, _, _| {},
            move |_, (), window, cx| {
                let beat = window.refresh_interval(cx);
                let spring = look::motion(0.34, cx);
                let calm = cx.reduce_motion();
                let more = state.update(cx, |state, _| {
                    if calm || spring.is_settled(state.grown, 1., 0.004) {
                        state.grown = still(1.);
                        state.clock.stop();
                        return false;
                    }
                    let past = state.clock.tick(beat);
                    state.grown = spring.step(state.grown, 1., past);
                    true
                });
                if more {
                    window.request_animation_frame();
                }
            },
        )
        .absolute()
        .size_0()
    }

    fn draw(self, window: &mut Window, cx: &mut App) -> impl IntoElement + use<> {
        let scroll = self.scroll(cx);
        let one = pts(1., window);
        let room = window.viewport_size();
        let at = self.at;
        let height = (one * (self.lines.len().max(1) as f32 * 42. + 12.)).min(one * 420.);
        // Under the button, or above it when there is no room.
        let above = at.bottom() + one * 8. + height > room.height && at.top() > height;
        // Wide enough for its longest line, with what is on both sides of the words.
        let longest = self
            .lines
            .iter()
            .map(|line| line.name.chars().count())
            .max();
        let wanted = one * (longest.unwrap_or(0) as f32 * 8.2 + 98.);
        let widest = room.width - one * 32.;
        let width = at.size.width.max(one * 256.).max(wanted).min(widest);
        let left = (at.right() - width).max(one * 16.);
        let top = match above {
            true => at.top() - one * 8. - height,
            false => (at.bottom() + one * 8.).min(room.height - height - one * 8.),
        };
        let grown = self.state.read(cx).grown.position.clamp(0., 1.);
        let slide = one * 8. * (1. - grown) * if above { 1. } else { -1. };
        let rows: Vec<_> = self
            .lines
            .iter()
            .enumerate()
            .map(|(n, line)| self.row(n, line, cx))
            .collect();
        let (out, escape) = (self.state.clone(), self.state.clone());
        let empty = self.lines.is_empty();
        let content = scrolling((self.id.clone(), "lines"), &scroll, window, cx)
            .size_full()
            .p(pt(6.))
            .children(rows)
            .when(empty, |list| list.child(faint("Nothing here").p(pt(12.))));
        let list = div()
            .id((self.id.clone(), "list"))
            .role(Role::ListBox)
            .occlude()
            .w(width)
            .h(height)
            .relative()
            .opacity(grown)
            .font_family(look::font(cx))
            .text_color(look::ink())
            .on_mouse_down_out(move |event, window, cx| {
                // On its own button: the click that follows closes it.
                if !at.contains(&event.position) {
                    close(&out, window, cx);
                }
            })
            .when_some(self.state.read(cx).focus.clone(), |list, focus| {
                list.track_focus(&focus)
            })
            .on_action(move |_: &Back, window, cx| close(&escape, window, cx))
            .on_key_down(|event, window, cx| match event.keystroke.key.as_str() {
                "down" => window.focus_next(cx),
                "up" => window.focus_prev(cx),
                _ => {}
            })
            .child(glass(pts(20., window), Glass::Panel))
            .child(content)
            .child(self.tick());
        deferred(anchored().position(point(left, top + slide)).child(list)).with_priority(4)
    }
}

// ---- scrolling

/// The keyboard moved to another control: what scrolls brings it on screen. Where it is, is only
/// known once it is painted: one picture later.
#[derive(Default)]
struct Seek(u8);
impl Global for Seek {}

pub fn seek(cx: &mut App) {
    cx.default_global::<Seek>().0 = 2;
}

/// Told once for each picture, after the page. Says whether another picture is needed.
pub fn sought(cx: &mut App) -> bool {
    let seek = cx.default_global::<Seek>();
    seek.0 = seek.0.saturating_sub(1);
    seek.0 > 0
}

/// Where the control to bring on screen is.
pub fn wanted_on_screen(window: &Window, cx: &App) -> Option<Bounds<Pixels>> {
    let now = cx.try_global::<Seek>().is_some_and(|seek| seek.0 == 1);
    window.focused_at().filter(|_| now)
}

/// Moves smoothly to where the wheel sends it, whatever the wheel.
#[derive(Default)]
pub struct Scroll {
    handle: ScrollHandle,
    now: SpringState,
    /// Where it goes. Positive, from the top.
    wanted: f32,
    clock: Clock,
}

impl Scroll {
    pub fn offset(&self) -> f32 {
        self.now.position
    }

    /// The top, at once: for another content.
    pub fn reset(&mut self) {
        self.wanted = 0.;
        self.now = still(0.);
        self.handle.set_offset(Point::default());
    }

    /// Smoothly, in pixels from the top.
    pub fn go(&mut self, to: f32) {
        self.wanted = to.max(0.);
    }

    fn furthest(&self) -> f32 {
        f32::from(self.handle.max_offset().y).abs()
    }

    /// Goes as far as needed to show something of this page.
    fn show(&mut self, at: Bounds<Pixels>, (above, under): (Pixels, Pixels)) {
        let room = self.handle.bounds();
        if at.right() < room.left() || at.left() > room.right() {
            return;
        }
        // Only a page that begins at the top of the window is under the bar.
        let above = if room.top() < px(1.) { above } else { px(8.) };
        let under = under.min(room.size.height / 8.);
        let too_high = room.top() + above - at.top();
        let too_low = at.bottom() - (room.bottom() - under);
        if too_high > px(0.) {
            self.wanted = (self.wanted - f32::from(too_high)).max(0.);
        } else if too_low > px(0.) {
            self.wanted += f32::from(too_low);
        }
    }

    /// Moves on to the next picture. Says whether something still moves.
    fn advance(&mut self, beat: Option<std::time::Duration>, calm: bool) -> bool {
        self.wanted = self.wanted.min(self.furthest());
        let spring = crate::glass::spring(0.32, 1.);
        if calm || spring.is_settled(self.now, self.wanted, 0.3) {
            self.now = still(self.wanted);
            self.clock.stop();
        } else {
            let past = self.clock.tick(beat);
            self.now = spring.step(self.now, self.wanted, past);
        }
        let offset = point(px(0.), px(-self.now.position));
        let moved = self.handle.offset() != offset;
        self.handle.set_offset(offset);
        moved || self.now.velocity != 0.
    }
}

/// An area that scrolls up and down. Its content goes in it.
pub fn scrolling(
    id: impl Into<ElementId>,
    scroll: &Entity<Scroll>,
    window: &mut Window,
    cx: &mut App,
) -> Stateful<Div> {
    let (wheel, moving) = (scroll.clone(), scroll.clone());
    let handle = scroll.read(cx).handle.clone();
    let line = pts(44., window);
    div()
        .id(id.into())
        .overflow_hidden()
        .track_scroll(&handle)
        .on_scroll(move |event, window, cx| {
            // Sideways is for the rows.
            let delta = event.delta.pixel_delta(line);
            if delta.y.abs() <= delta.x.abs() || event.modifiers.shift {
                return;
            }
            cx.stop_propagation();
            let precise = event.delta.precise();
            wheel.update(cx, |scroll, cx| {
                let furthest = scroll.furthest();
                scroll.wanted = (scroll.wanted - f32::from(delta.y)).clamp(0., furthest);
                if precise {
                    scroll.now = still(scroll.wanted);
                }
                cx.notify();
            });
            window.refresh();
        })
        .child(
            canvas(
                |_, _, _| {},
                move |_, (), window, cx| {
                    let (beat, calm) = (window.refresh_interval(cx), cx.reduce_motion());
                    let focused = wanted_on_screen(window, cx);
                    // Not under the bar at the top, nor against the bottom.
                    let edges = (pts(BAR + 76., window), pts(40., window));
                    if moving.update(cx, |scroll, _| {
                        if let Some(focused) = focused {
                            scroll.show(focused, edges);
                        }
                        scroll.advance(beat, calm)
                    }) {
                        window.request_animation_frame();
                    }
                },
            )
            .absolute()
            .size_0(),
        )
}

/// A dark plate over the whole page, under what is written on a picture. `angle` as in a gradient.
pub fn veil(angle: f32, from: (Hsla, f32), to: (Hsla, f32)) -> Div {
    div().absolute().inset_0().bg(linear_gradient(
        angle,
        linear_color_stop(from.0, from.1),
        linear_color_stop(to.0, to.1),
    ))
}
