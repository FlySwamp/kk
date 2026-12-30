//! Pictures and titles: a card, a row that moves sideways, a grid. Only what is on screen is drawn.

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;

use film_core::catalog::content::Title;
use film_core::watching::lists::{Action, Feedback};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

use crate::engine::{get_ready, tell};
use crate::glass::{Clock, glass_button, still};
use crate::icons::{Icon, icon};
use crate::look;
use crate::pictures::{Finish, finished, picture};
use crate::player::Ask;
use crate::prefs::{self, prefs};
use crate::shell::{self, Origin, Route};
use crate::ui::{
    EDGE, Scroll, arrived, corners, faint, gap, pt, pts, ring, small, subheading, veil,
    wanted_on_screen,
};
use crate::words;

// ---- pictures

/// Paints a picture over the whole of `bounds`: what is too much is cut.
pub fn paint_cover(
    bounds: Bounds<Pixels>,
    picture: &Arc<RenderImage>,
    corner: Pixels,
    window: &mut Window,
) {
    let real = picture.size(0);
    let ratio = real.width.0 as f32 / (real.height.0 as f32).max(1.);
    let width = bounds.size.width.max(bounds.size.height * ratio);
    let whole = size(width, width / ratio);
    // The top of a picture matters more: faces are there.
    let origin = point(
        bounds.center().x - whole.width / 2.,
        bounds.origin.y + (bounds.size.height - whole.height) * 0.3,
    );
    let round = corner.min(bounds.size.height / 2.).max(px(0.));
    // One that cannot be drawn leaves its place empty.
    let _ = window.paint_image(
        bounds,
        Bounds::new(origin, whole),
        Corners::all(round),
        picture.clone(),
        0,
        false,
    );
}

/// A picture that fills its parent.
pub fn cover(picture: Arc<RenderImage>, corner: Pixels) -> impl IntoElement {
    canvas(
        |_, _, _| {},
        move |bounds, (), window, _| paint_cover(bounds, &picture, corner, window),
    )
    .absolute()
    .inset_0()
    .size_full()
}

/// A logo in white, at most `width` × `height` points. `None` while it is not there.
pub fn logo(
    url: Option<&str>,
    width: f32,
    height: f32,
    window: &mut Window,
    cx: &mut App,
) -> Option<Div> {
    let picture = finished(url?, pts(width, window), Finish::White, window, cx)?;
    let real = picture.size(0);
    let ratio = real.width.0 as f32 / (real.height.0 as f32).max(1.);
    let (wide, high) = match width / ratio <= height {
        true => (width, width / ratio),
        false => (height * ratio, height),
    };
    Some(
        div()
            .flex_none()
            .child(img(picture).w(pt(wide)).h(pt(high))),
    )
}

fn soft_shadow(strength: f32) -> Vec<BoxShadow> {
    vec![BoxShadow {
        color: black().opacity(0.45 * strength),
        offset: point(px(0.), px(18.)),
        blur_radius: px(40.),
        spread_radius: px(0.),
        inset: false,
    }]
}

// ---- titles

/// A title in a row or a grid.
#[derive(Clone)]
pub struct Card {
    pub title: Title,
    /// What a click plays. Without it, a click opens the page of the title.
    pub action: Option<Action>,
    pub note: Option<String>,
    /// Asks whether the user likes it, instead of the note.
    pub asks: bool,
    /// Its place in a top ten.
    pub rank: Option<usize>,
    /// A cross takes it out of "Continue watching".
    pub leaves: bool,
}

impl From<Title> for Card {
    fn from(title: Title) -> Self {
        Self {
            title,
            action: None,
            note: None,
            asks: false,
            rank: None,
            leaves: false,
        }
    }
}

/// The usual poster, in points.
pub fn poster(cx: &App) -> (f32, f32) {
    let width = prefs(cx).number(prefs::POSTER_WIDTH) as f32;
    match prefs(cx).word(prefs::SHAPE) {
        "wide" => wide(cx),
        "square" => (width, width),
        _ => (width, width * 1.5),
    }
}

/// A scene, in points.
pub fn wide(cx: &App) -> (f32, f32) {
    let width = prefs(cx).number(prefs::POSTER_WIDTH) as f32 * 1.72;
    (width, width * 9. / 16.)
}

/// What a group of cards shows: a row has one shape, and one begun is enough for scenes.
fn face(cards: &[Card], cx: &App) -> (f32, f32) {
    match cards.iter().any(|card| card.action.is_some()) {
        true => wide(cx),
        false => poster(cx),
    }
}

/// The words under a group of cards, in points.
fn caption(cards: &[Card], cx: &App) -> f32 {
    let reasons = |card: &Card| card.action.is_none() && card.note.is_some();
    let names = prefs(cx).on(prefs::NAMES);
    if cards.iter().any(|card| card.asks) {
        return 90.;
    }
    match (names, cards.iter().any(reasons)) {
        // Two lines for the name: the movies of a saga differ by the end of theirs.
        (true, _) => 68.,
        (false, true) => 31.,
        (false, false) => 0.,
    }
}

/// What a title is, in a few words: `4 seasons · 2013-2023`, or `1 h 57 · 2020` for a movie.
fn about(title: &Title) -> Option<String> {
    let seasons = title
        .season_count
        .map(|count| words::seasons(count as usize));
    let movie = title.r#type == "movie";
    let length = title.runtime_ms.filter(|ms| movie && *ms > 0);
    let years = title.release_info.as_deref().unwrap_or_default();
    let years = years.trim_end_matches(['-', '–']).to_owned();
    let parts = [seasons.or(length.map(words::length)), Some(years)];
    let parts: Vec<String> = parts.into_iter().flatten().collect();
    let text = parts.into_iter().filter(|part| !part.is_empty());
    Some(text.collect::<Vec<_>>().join(" · ")).filter(|text| !text.is_empty())
}

/// How much something grew under the mouse, from 0 to 1.
#[derive(Default)]
pub struct Hover {
    grown: SpringState,
    clock: Clock,
    /// Where it is, for the page that opens from it.
    pub at: Option<Bounds<Pixels>>,
}

/// Follows the mouse over an area: a child that fills it.
pub fn follow_mouse(hover: &Entity<Hover>) -> impl IntoElement + use<> {
    let hover = hover.clone();
    canvas(
        |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
        move |bounds, hitbox, window, cx| {
            let wanted = if hitbox.is_hovered(window) { 1. } else { 0. };
            let (beat, calm) = (window.refresh_interval(cx), cx.reduce_motion());
            // It comes a little faster than it goes.
            let spring = look::motion(if wanted > 0. { 0.4 } else { 0.52 }, cx);
            let more = hover.update(cx, |hover, _| {
                hover.at = Some(bounds);
                if calm || spring.is_settled(hover.grown, wanted, 0.004) {
                    let more = hover.grown.position != wanted;
                    hover.grown = still(wanted);
                    hover.clock.stop();
                    return more;
                }
                let past = hover.clock.tick(beat);
                hover.grown = spring.step(hover.grown, wanted, past);
                true
            });
            if more {
                window.request_animation_frame();
            }
        },
    )
    .absolute()
    .inset_0()
    .size_full()
}

/// The frame of anything that grows under the mouse: `width` × `height` points. `content` puts in it
/// what it shows. `share`: how much larger it gets, 0.09 for a poster.
pub fn growing(
    hover: &Entity<Hover>,
    (width, height): (f32, f32),
    share: f32,
    content: impl FnOnce(Div) -> Div,
    cx: &App,
) -> Div {
    let grown = hover.read(cx).grown.position;
    let (across, along, up) = match prefs(cx).word(prefs::HOVER) {
        "grow" => (width * share / 2. * grown, height * share / 2. * grown, 0.),
        "lift" => (0., 0., 8. * grown),
        _ => (0., 0., 0.),
    };
    let shown = grown.clamp(0., 1.);
    let frame = div()
        .absolute()
        .left(pt(-across))
        .right(pt(-across))
        .top(pt(-along - up))
        .bottom(pt(-along + up))
        .rounded(pt(corners(cx)))
        .bg(look::fill())
        .when(shown > 0.01, |frame| frame.shadow(soft_shadow(shown)));
    div()
        .relative()
        .flex_none()
        .w(pt(width))
        .h(pt(height))
        .child(content(frame))
        .child(follow_mouse(hover))
}

/// A thin light around a picture, so that a dark one does not melt into the page.
pub fn rim(cx: &App) -> Div {
    div()
        .absolute()
        .inset_0()
        .rounded(pt(corners(cx)))
        .border_1()
        .border_color(white().opacity(0.1))
}

/// Dark at the bottom, for the words on a picture. `share`: how much of its height.
pub fn shade(share: f32, strength: f32, cx: &App) -> Div {
    div()
        .absolute()
        .left_0()
        .right_0()
        .bottom_0()
        .h(relative(share))
        .rounded_b(pt(corners(cx)))
        .bg(linear_gradient(
            0.,
            linear_color_stop(black().opacity(strength), 0.),
            linear_color_stop(black().opacity(0.), 1.),
        ))
}

pub fn route(title: &Title) -> Route {
    Route::Title {
        kind: title.r#type.clone(),
        id: title.id.clone(),
        known: Some(Arc::new(title.clone())),
    }
}

/// How much was watched, from 0 to 1.
pub fn watched(action: &Action) -> Option<f32> {
    let (at, of) = (action.position_ms?, action.duration_ms?);
    (of > 0).then(|| (at as f32 / of as f32).clamp(0., 1.))
}

pub fn bar(done: f32, cx: &App) -> Div {
    div()
        .h(pt(4.))
        .rounded_full()
        .bg(white().opacity(0.34))
        .child(
            div()
                .h_full()
                .w(relative(done))
                .rounded_full()
                .bg(look::accent(cx)),
        )
}

/// On the picture of something begun: play, how far, what is left.
fn begun(action: &Action, cx: &App) -> Div {
    let done = watched(action).filter(|done| *done > 0.);
    let full = prefs(cx).word(prefs::PROGRESS) == "full";
    let left = done.and(action.duration_ms.zip(action.position_ms));
    let left = left.map(|(of, at)| format!("{} left", words::length(of.saturating_sub(at))));
    let episode = Some(words::episode(action.season, action.episode)).filter(|e| !e.is_empty());
    let text: Vec<String> = [episode, left].into_iter().flatten().collect();
    div()
        .absolute()
        .left(pt(14.))
        .right(pt(14.))
        .bottom(pt(12.))
        .flex()
        .flex_wrap()
        .items_center()
        .gap(pt(8.))
        .text_size(pt(13.))
        .font_weight(FontWeight::SEMIBOLD)
        .child(icon(Icon::PlayFull, pt(12.)))
        .when(!full, |line| {
            line.children(done.map(|done| bar(done, cx).w(pt(44.))))
        })
        .child(text.join(" · "))
        .when(full, |line| {
            line.children(done.map(|done| bar(done, cx).w_full()))
        })
}

/// What a card shows, in its frame.
fn drawing(
    id: &ElementId,
    frame: Div,
    card: &Card,
    shape: (f32, f32),
    scene: bool,
    window: &mut Window,
    cx: &mut App,
) -> Div {
    let title = &card.title;
    let url = match scene {
        true => title.background.as_deref().or(title.poster.as_deref()),
        false => title.poster.as_deref(),
    };
    let shown = url.and_then(|url| picture(url, pts(shape.0 * 1.09, window), window, cx));
    let named = scene.then(|| logo(title.logo.as_deref(), shape.0 * 0.5, 40., window, cx));
    let named = named.flatten();
    // Without its picture, or without its logo on a scene: its name.
    let missing = shown.is_none() || (scene && named.is_none());
    let corner = pts(corners(cx), window);
    let rank = card.rank.map(|rank| {
        div()
            .absolute()
            .left(pt(12.))
            .top(pt(2.))
            .font_family(look::display(cx))
            .text_size(pt(40.))
            .font_weight(FontWeight::EXTRA_BOLD)
            .child(rank.to_string())
    });
    let seen = arrived((id.clone(), "picture"), shown.is_some(), window, cx);
    frame
        .children(shown.map(|picture| {
            let place = div().absolute().inset_0().size_full();
            place.opacity(seen).child(cover(picture, corner))
        }))
        .when(scene, |frame| frame.child(shade(0.62, 0.86, cx)))
        .when(card.rank.is_some(), |frame| {
            // The number is read on any poster.
            frame.child(
                div()
                    .absolute()
                    .inset_0()
                    .rounded(pt(corners(cx)))
                    .bg(linear_gradient(
                        150.,
                        linear_color_stop(black().opacity(0.62), 0.),
                        linear_color_stop(black().opacity(0.), 0.36),
                    )),
            )
        })
        .children(named.map(|logo| logo.absolute().left(pt(14.)).top(pt(13.))))
        .when(missing, |frame| {
            let begun = card.action.is_some();
            let name = div()
                .absolute()
                .left(pt(14.))
                .right(pt(14.))
                .text_size(pt(15.))
                .line_height(relative(1.25))
                .font_weight(FontWeight::SEMIBOLD)
                .line_clamp(3)
                .text_ellipsis()
                .child(title.name.clone());
            // What is begun has its progress at the bottom.
            frame.child(match begun {
                true => name.top(pt(13.)),
                false => name.bottom(pt(14.)),
            })
        })
        .children(rank)
        .children(card.action.as_ref().map(|action| begun(action, cx)))
        .child(rim(cx))
}

/// A small button at the top of a card, `right` points from its side: there under the mouse, or when
/// the keyboard is on it.
fn on_card(id: ElementId, name: &'static str, which: Icon, right: f32, cx: &App) -> Stateful<Div> {
    let ring = ring(cx);
    div()
        .id(id)
        .role(Role::Button)
        .aria_label(name)
        .tab_index(0)
        .absolute()
        .right(pt(right))
        .top(pt(8.))
        .size(pt(34.))
        .rounded_full()
        .flex()
        .items_center()
        .justify_center()
        .bg(black().opacity(0.5))
        .opacity(0.)
        .group_hover("card", |style| style.opacity(1.))
        .hover(|style| style.bg(black().opacity(0.75)))
        .focus_visible(move |style| ring(style).opacity(1.))
        .child(icon(which, pt(19.)))
}

/// One title, `shape` points large.
pub fn card(
    id: ElementId,
    card: &Card,
    shape: (f32, f32),
    window: &mut Window,
    cx: &mut App,
) -> Div {
    let title = &card.title;
    let scene = shape.0 > shape.1;
    let hover = window.use_keyed_state((id.clone(), "hover"), cx, |_, _| Hover::default());
    let inside = drawing(&id, div(), card, shape, scene, window, cx);
    let share = if scene { 0.05 } else { 0.09 };
    let face = growing(
        &hover,
        shape,
        share,
        |frame| frame.child(inside.size_full().absolute().inset_0()),
        cx,
    );
    let url = match scene {
        true => title.background.as_ref().or(title.poster.as_ref()),
        false => title.poster.as_ref(),
    };
    let origin = Origin {
        at: None,
        picture: url.map(SharedString::from),
    };
    let says = match &card.action {
        Some(action) => format!("{} {}", words::action(action), title.name),
        None => title.name.clone(),
    };
    let play = card.action.as_ref().map(|action| Ask {
        kind: title.r#type.clone(),
        title_id: title.id.clone(),
        video_id: action.video_id.clone(),
        source_id: None,
        live: false,
        name: title.name.clone(),
    });
    let ready = play.as_ref().map(Ask::request);
    let (place, to, page) = (hover.clone(), route(title), route(title));
    let began = card.action.is_some();
    let leaves = card
        .leaves
        .then(|| (title.r#type.clone(), title.id.clone()));
    let names = prefs(cx).on(prefs::NAMES) || card.asks;
    let note = card.note.clone().filter(|_| !began);
    let note = note.or_else(|| about(title).filter(|_| names && !card.asks));
    div()
        .flex_none()
        .w(pt(shape.0))
        .child(
            div()
                .id(id.clone())
                .relative()
                .role(Role::Button)
                .aria_label(says)
                .tab_index(0)
                .cursor_pointer()
                .rounded(pt(corners(cx)))
                .hover(|style| style)
                .focus_visible(ring(cx))
                .child(face)
                .when_some(ready, |card, request| {
                    // Under the mouse, it may be played next.
                    card.on_hover(move |over, _, cx| {
                        if *over {
                            get_ready(request.clone(), cx);
                        }
                    })
                })
                .on_click(move |_, window, cx| match &play {
                    Some(ask) => shell::play(ask.clone(), window, cx),
                    None => {
                        let at = place.read(cx).at;
                        let origin = Origin {
                            at,
                            ..origin.clone()
                        };
                        shell::go_from(to.clone(), origin, window, cx);
                    }
                })
                .when(began, |card| {
                    // A click plays: its page is one icon away.
                    let right = if leaves.is_some() { 48. } else { 8. };
                    let open = (id.clone(), "page").into();
                    card.child(
                        on_card(open, "Open its page", Icon::Info, right, cx).on_click(
                            move |_, window, cx| {
                                cx.stop_propagation();
                                shell::go(page.clone(), window, cx);
                            },
                        ),
                    )
                })
                .when_some(leaves, |card, (kind, title)| {
                    let remove = (id.clone(), "remove").into();
                    card.child(on_card(remove, "Remove", Icon::Close, 8., cx).on_click(
                        move |event, _, cx| {
                            cx.stop_propagation();
                            // The next card comes under the mouse: a double click is for this one.
                            if event.click_count() > 1 {
                                return;
                            }
                            let (kind, title) = (kind.clone(), title.clone());
                            tell(cx, |core| async move { core.dismiss(&kind, &title).await });
                            shell::say(cx, "Removed");
                        },
                    ))
                })
                .group("card"),
        )
        .when(names, |under| {
            under.child(
                div()
                    .mt(pt(12.))
                    .text_size(pt(14.))
                    .line_height(relative(1.3))
                    .font_weight(FontWeight::SEMIBOLD)
                    .line_clamp(2)
                    .text_ellipsis()
                    .child(title.name.clone()),
            )
        })
        .children(note.map(|note| {
            faint(note)
                .mt(pt(if names { 2. } else { 12. }))
                .text_size(pt(13.5))
                .line_height(relative(1.3))
                .truncate()
        }))
        .when(card.asks, |under| {
            under.child(like((id, "like").into(), title, cx))
        })
}

fn like(id: ElementId, title: &Title, cx: &App) -> Stateful<Div> {
    let (kind, title) = (title.r#type.clone(), title.id.clone());
    small(id, "I like it", cx)
        .self_start()
        .w(pt(92.))
        .mt(pt(9.))
        .h(pt(32.))
        .px(pt(12.))
        .text_size(pt(13.5))
        .on_click(move |_, _, cx| {
            let (kind, title) = (kind.clone(), title.clone());
            tell(cx, |core| async move {
                core.set_feedback(&kind, &title, Some(Feedback::Like)).await
            });
        })
}

// ---- rows

/// Which ones of `count` are on screen, and one more on each side.
pub fn on_screen(offset: f32, room: f32, one: f32, count: usize) -> Range<usize> {
    if one <= 0. {
        return 0..count;
    }
    let first = ((offset / one).floor().max(0.) as usize).saturating_sub(1);
    let last = ((offset + room) / one).ceil().max(0.) as usize + 1;
    first.min(count)..last.min(count)
}

/// Above and under the cards of a row: they grow, and have a shadow.
const ABOVE: f32 = 18.;
const UNDER: f32 = 26.;
/// The name of a row.
const NAME: f32 = 26.;
/// Between the name and the cards.
const SPACE: f32 = 14.;
/// Between two rows.
const AFTER: f32 = 12.;
/// The round buttons at the ends of a row.
const ARROW: f32 = 52.;

/// Where each row was left: a page that comes back shows what it showed.
#[derive(Default)]
struct Rails(HashMap<ElementId, Entity<Rail>>);
impl Global for Rails {}

/// Something that moves sideways.
#[derive(Default)]
struct Rail {
    /// The tile it begins at, until it is drawn once.
    first: Option<usize>,
    now: SpringState,
    wanted: f32,
    room: f32,
    clock: Clock,
    over: bool,
    /// The arrow just pressed: it stays there at the end of the row, or the next press would open the
    /// card under it.
    pressed: Option<bool>,
}

impl Rail {
    /// Moves on to the next picture. Says whether something changed.
    fn advance(
        &mut self,
        over: bool,
        room: f32,
        whole: f32,
        beat: Option<std::time::Duration>,
        calm: bool,
    ) -> bool {
        let changed = self.over != over || self.room != room;
        self.over = over;
        self.pressed = self.pressed.filter(|_| over);
        self.room = room;
        self.wanted = self.wanted.clamp(0., (whole - room).max(0.));
        let spring = crate::glass::spring(0.5, 1.);
        if calm || spring.is_settled(self.now, self.wanted, 0.3) {
            let moved = self.now.position != self.wanted;
            self.now = still(self.wanted);
            self.clock.stop();
            return changed || moved;
        }
        let past = self.clock.tick(beat);
        self.now = spring.step(self.now, self.wanted, past);
        true
    }
}

/// The first time this row is drawn, it begins at tile `first`.
pub fn start_rail(id: impl Into<ElementId>, first: usize, cx: &mut App) {
    let id = id.into();
    if !cx.default_global::<Rails>().0.contains_key(&id) {
        let rail = cx.new(|_| Rail {
            first: Some(first),
            ..Rail::default()
        });
        cx.global_mut::<Rails>().0.insert(id, rail);
    }
}

/// `count` tiles on a line, from one side of the window to the other. `shape` is one of them with its
/// words, in points, and `words` is how much of its height they take.
pub fn rail(
    id: impl Into<ElementId>,
    count: usize,
    shape: (f32, f32),
    words: f32,
    mut tile: impl FnMut(usize, &mut Window, &mut App) -> AnyElement,
    window: &mut Window,
    cx: &mut App,
) -> Stateful<Div> {
    let id = id.into();
    let known = cx.default_global::<Rails>().0.get(&id).cloned();
    let state = known.unwrap_or_else(|| {
        let rail = cx.new(|_| Rail::default());
        cx.global_mut::<Rails>().0.insert(id.clone(), rail.clone());
        rail
    });
    let one = f32::from(pts(1., window));
    let (space, edge) = (gap(cx) * one, EDGE * one);
    let step = shape.0 * one + space;
    let whole = step * count as f32 - space + edge * 2.;
    let (now, room, over, pressed) = state.update(cx, |state, _| {
        if let Some(first) = state.first.take() {
            let window = f32::from(window.viewport_size().width);
            state.wanted = (step * first as f32).clamp(0., (whole - window).max(0.));
            state.now = still(state.wanted);
        }
        (state.now.position, state.room, state.over, state.pressed)
    });
    let room = match room > 0. {
        true => room,
        false => f32::from(window.viewport_size().width),
    };
    let furthest = (whole - room).max(0.);
    let tiles: Vec<_> = on_screen(now - edge, room, step, count)
        .map(|n| {
            div()
                .absolute()
                .top(pt(ABOVE))
                .left(px(edge + step * n as f32 - now))
                .child(tile(n, window, cx))
        })
        .collect();
    let (wheel, moving) = (state.clone(), state.clone());
    let track = canvas(
        |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
        move |bounds, hitbox, window, cx| {
            // Over an arrow too: it would leave from under the mouse.
            let over = hitbox.should_handle_scroll(window);
            let (beat, calm) = (window.refresh_interval(cx), cx.reduce_motion());
            let room = f32::from(bounds.size.width);
            let focused = wanted_on_screen(window, cx);
            let focused = focused.filter(|at| {
                let middle = at.center().y;
                bounds.top() < middle && middle < bounds.bottom()
            });
            if moving.update(cx, |rail, _| {
                if let Some(at) = focused {
                    let (left, right) = (f32::from(at.left()), f32::from(at.right()));
                    if left < edge {
                        rail.wanted -= edge - left;
                    } else if right > room - edge {
                        rail.wanted += right - (room - edge);
                    }
                }
                rail.advance(over, room, whole, beat, calm)
            }) {
                window.request_animation_frame();
            }
        },
    );
    // Whole tiles: none is cut in the middle.
    let page = (((room - edge * 2. + space) / step).floor().max(1.)) * step;
    let arrow = |forward: bool, window: &mut Window, cx: &mut App| {
        let state = state.clone();
        let (drawing, name) = match forward {
            true => (Icon::Right, "Scroll right"),
            false => (Icon::Left, "Scroll left"),
        };
        let button = glass_button((id.clone(), name), window, cx)
            .aria_label(name)
            .size(pt(ARROW))
            .bg(look::night().opacity(0.72))
            .rounded_full()
            .child(icon(drawing, pt(26.)))
            .on_click(move |_, window, cx| {
                state.update(cx, |rail, cx| {
                    let to = rail.wanted + if forward { page } else { -page };
                    rail.wanted = to.clamp(0., furthest);
                    rail.pressed = Some(forward);
                    cx.notify();
                });
                window.refresh();
            });
        let place = div()
            .absolute()
            .block_mouse_except_scroll()
            .top(pt(ABOVE + (shape.1 - words - ARROW) / 2.))
            .child(button);
        // What goes on is darker there: the arrow is seen on any picture.
        let shade = |angle: f32| {
            div().absolute().top_0().h_full().w(pt(130.)).child(veil(
                angle,
                (black().opacity(0.6), 0.),
                (black().opacity(0.), 1.),
            ))
        };
        let side = div().absolute().inset_0();
        match forward {
            true => side
                .child(shade(270.).right_0())
                .child(place.right(pt(EDGE / 2.))),
            false => side
                .child(shade(90.).left_0())
                .child(place.left(pt(EDGE / 2.))),
        }
    };
    let mut end = |forward: bool, more: bool| {
        let stays = over && (more || pressed == Some(forward));
        stays.then(|| arrow(forward, window, cx).opacity(if more { 1. } else { 0.35 }))
    };
    let left = end(false, now > 2.);
    let right = end(true, now < furthest - 2.);
    div()
        .id(id.clone())
        .relative()
        .w_full()
        .h(pt(shape.1 + ABOVE + UNDER))
        .overflow_hidden()
        .hover(|style| style)
        .on_scroll(move |event, window, cx| {
            let shift = event.modifiers.shift;
            let delta = event.delta.pixel_delta(px(step * 0.6));
            let along = if shift && delta.x == px(0.) {
                delta.y
            } else {
                delta.x
            };
            if along == px(0.) || (!shift && along.abs() < delta.y.abs()) {
                return;
            }
            cx.stop_propagation();
            wheel.update(cx, |rail, cx| {
                rail.wanted = (rail.wanted - f32::from(along)).clamp(0., furthest);
                if event.delta.precise() {
                    rail.now = still(rail.wanted);
                }
                cx.notify();
            });
            window.refresh();
        })
        .child(track.absolute().inset_0().size_full())
        .children(tiles)
        .children(left)
        .children(right)
}

/// How high a row is with its name, in points. `height` is that of a tile with its words.
pub fn row_height(height: f32) -> f32 {
    NAME + SPACE + height + UNDER + AFTER
}

/// A row with its name. `more` is where the rest is.
pub fn row(
    id: impl Into<ElementId>,
    name: impl Into<SharedString>,
    more: Option<Route>,
    rail: impl IntoElement,
    cx: &App,
) -> Div {
    let name = name.into();
    let title = div()
        .id(id.into())
        .ml(pt(EDGE))
        .h(pt(NAME))
        .flex()
        .items_center()
        .self_start()
        .gap(pt(4.))
        .child(subheading(name.clone(), cx));
    let title = match more {
        Some(more) => title
            .role(Role::Link)
            .aria_label(format!("{name}, see all"))
            .tab_index(0)
            .rounded(pt(8.))
            .cursor_pointer()
            .focus_visible(ring(cx))
            .child(icon(Icon::Right, pt(20.)).opacity(0.5))
            .on_click(move |_, window, cx| shell::go(more.clone(), window, cx)),
        None => title,
    };
    div()
        .flex_none()
        .w_full()
        .flex()
        .flex_col()
        .child(title)
        // The room above the cards is under the name.
        .child(div().mt(pt(SPACE - ABOVE)).w_full().child(rail))
}

/// A row of titles.
#[derive(Clone)]
pub struct Shelf {
    pub id: SharedString,
    pub name: SharedString,
    pub cards: Rc<Vec<Card>>,
    pub more: Option<Route>,
    shape: Option<(f32, f32)>,
}

impl Shelf {
    pub fn new(
        id: impl Into<SharedString>,
        name: impl Into<SharedString>,
        cards: Vec<Card>,
        more: Option<Route>,
    ) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            cards: Rc::new(cards),
            more,
            shape: None,
        }
    }

    /// Scenes instead of posters, `shape` points large.
    pub fn scenes(mut self, shape: (f32, f32)) -> Self {
        self.shape = Some(shape);
        self
    }

    fn shape(&self, cx: &App) -> (f32, f32) {
        self.shape.unwrap_or_else(|| face(&self.cards, cx))
    }

    /// In points, for a page that only draws the rows on screen.
    pub fn height(&self, cx: &App) -> f32 {
        row_height(self.shape(cx).1 + caption(&self.cards, cx))
    }

    pub fn draw(&self, window: &mut Window, cx: &mut App) -> Div {
        let shape = self.shape(cx);
        let whole = (shape.0, shape.1 + caption(&self.cards, cx));
        let named = |what: &str| ElementId::from(SharedString::from(format!("{what}-{}", self.id)));
        let tile = |n: usize, window: &mut Window, cx: &mut App| {
            let id = ElementId::from(SharedString::from(format!("{}-{n}", self.id)));
            card(id, &self.cards[n], shape, window, cx).into_any_element()
        };
        let words = whole.1 - shape.1;
        let rail = rail(
            named("rail"),
            self.cards.len(),
            whole,
            words,
            tile,
            window,
            cx,
        );
        row(named("row"), self.name.clone(), self.more.clone(), rail, cx)
    }
}

// ---- grids

/// Said when the last titles come on screen.
pub struct NearEnd;

/// Titles on several lines, as many as the window can hold.
pub struct Grid {
    cards: Rc<Vec<Card>>,
}

impl EventEmitter<NearEnd> for Grid {}

impl Grid {
    pub fn new() -> Self {
        Self {
            cards: Rc::default(),
        }
    }

    pub fn set(&mut self, cards: Vec<Card>, cx: &mut Context<Self>) {
        self.cards = Rc::new(cards);
        cx.notify();
    }

    pub fn add(&mut self, cards: Vec<Card>, cx: &mut Context<Self>) {
        // The seasons of an anime are on several pages of an addon: it is there once.
        let known: HashSet<String> = self.cards.iter().map(|c| c.title.id.clone()).collect();
        let new = cards.into_iter().filter(|c| !known.contains(&c.title.id));
        Rc::make_mut(&mut self.cards).extend(new);
        cx.notify();
    }
}

/// The lines of a grid, in a page that scrolls with `scroll`. `before`: how many points are above
/// them in the page.
pub fn grid(
    grid: &Entity<Grid>,
    scroll: &Entity<Scroll>,
    before: f32,
    window: &mut Window,
    cx: &mut App,
) -> Div {
    let one = f32::from(pts(1., window));
    let view = window.viewport_size().map(|side| f32::from(side) / one);
    let all = grid.read(cx).cards.clone();
    let (shape, count) = (face(&all, cx), all.len());
    let tall = shape.1 + caption(&all, cx) + gap(cx).max(12.) + 12.;
    let space = gap(cx);
    let columns = (((view.width - EDGE * 2. + space) / (shape.0 + space)) as usize).max(1);
    // They share what is left, so that the last one is at the edge.
    let wide = ((view.width - EDGE * 2. + space) / columns as f32 - space).min(shape.0 * 1.35);
    let tall = tall + shape.1 * (wide / shape.0 - 1.);
    let shape = (wide, shape.1 * wide / shape.0);
    let lines = count.div_ceil(columns);
    let offset = scroll.read(cx).offset() / one - before;
    let shown = on_screen(offset, view.height, tall, lines);
    if shown.end >= lines && count > 0 {
        grid.update(cx, |_, cx| cx.emit(NearEnd));
    }
    let rows: Vec<_> = shown
        .map(|line| {
            let first = line * columns;
            let last = (first + columns).min(count);
            let cards: Vec<_> = all[first..last]
                .iter()
                .enumerate()
                .map(|(n, one)| card(("card", first + n).into(), one, shape, window, cx))
                .collect();
            div()
                .absolute()
                .top(pt(tall * line as f32))
                .left_0()
                .flex()
                .gap(pt(space))
                .children(cards)
        })
        .collect();
    div()
        .relative()
        .flex_none()
        .w_full()
        .h(pt(tall * lines as f32))
        .children(rows)
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::on_screen;

    #[test]
    fn only_what_is_seen_is_drawn() {
        assert_eq!(on_screen(0., 1000., 200., 50), 0..6);
        assert_eq!(on_screen(1000., 1000., 200., 50), 4..11);
        assert_eq!(on_screen(9900., 1000., 200., 50), 48..50);
        assert_eq!(on_screen(-300., 100., 200., 50), 0..1);
        assert_eq!(on_screen(0., 1000., 200., 0), 0..0);
    }
}
