//! The small posters of an event, for a row here or on Home. And the colours of the sports.

use std::sync::Arc;

use film_core::sport::{Race, Shape, SportEvent, Status, Team};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

use super::{day_of, hour, span, when};
use crate::icons::{Icon, icon, nation};
use crate::look;
use crate::pictures::picture;
use crate::ui::{self, Hover, pt, pts};

/// The words under the picture, in points.
pub const WORDS: f32 = 50.;

/// A tile with its words, for `ui::rail`, in points.
pub fn shape(cx: &App) -> (f32, f32) {
    let (width, height) = ui::wide(cx);
    (width, height + WORDS)
}

// ---- colours

fn parse(hex: &str) -> Option<[u8; 3]> {
    let hex = hex.strip_prefix('#').unwrap_or(hex);
    let value = u32::from_str_radix(hex, 16)
        .ok()
        .filter(|_| hex.len() == 6)?;
    let [_, r, g, b] = value.to_be_bytes();
    Some([r, g, b])
}

fn far(a: [u8; 3], b: [u8; 3]) -> f32 {
    let parts = a.iter().zip(b);
    parts
        .map(|(a, b)| (f32::from(*a) - f32::from(b)).powi(2))
        .sum::<f32>()
        .sqrt()
}

/// The lively colours of a team: its greys, whites and blacks say nothing.
fn lively(team: &Team) -> Vec<[u8; 3]> {
    let strong = |[r, g, b]: &[u8; 3]| {
        let (most, least) = (*r.max(g).max(b), *r.min(g).min(b));
        most - least > 50 && most > 60
    };
    let found = team.colors.iter().filter_map(|hex| parse(hex));
    let found: Vec<_> = found.filter(strong).collect();
    match found.is_empty() {
        true => vec![[0x2b, 0x31, 0x40]],
        false => found,
    }
}

pub fn color([r, g, b]: [u8; 3]) -> Rgba {
    let part = |of: u8| f32::from(of) / 255.;
    Rgba {
        r: part(r),
        g: part(g),
        b: part(b),
        a: 1.,
    }
}

/// `share` of `a`, the rest of `b`.
pub fn mix(a: Rgba, b: Rgba, share: f32) -> Rgba {
    let part = |a: f32, b: f32| a * share + b * (1. - share);
    Rgba {
        r: part(a.r, b.r),
        g: part(a.g, b.g),
        b: part(a.b, b.b),
        a: 1.,
    }
}

/// The two colours of a match, different enough to see which side is which.
pub fn pair(home: &Team, away: &Team) -> (Rgba, Rgba) {
    let (one, theirs) = (lively(home)[0], lively(away));
    let dark = [0x1b, 0x20, 0x30];
    let other = theirs.into_iter().find(|c| far(*c, one) > 90.);
    let other = other.unwrap_or(match far(dark, one) > 90. {
        true => dark,
        false => [0xc9, 0xce, 0xd8],
    });
    (color(one), color(other))
}

/// The two colours of a team alone.
pub fn own(team: &Team) -> (Rgba, Rgba) {
    let colors = lively(team);
    (
        color(colors[0]),
        color(*colors.get(1).unwrap_or(&colors[0])),
    )
}

pub fn sport_color(sport: &str) -> Rgba {
    rgb(match sport {
        "fight" => 0x8d1620,
        "rugby" | "football" => 0x1f6b3a,
        "cricket" => 0x1b5f8c,
        "darts" => 0x8a2a1c,
        "volleyball" => 0xb3701a,
        "other" => 0x2a5f9e,
        "tennis" => 0x5d7f1e,
        "golf" | "billiards" => 0x2c6b45,
        "afl" => 0x7a2f1d,
        "hockey" => 0x1f4f8f,
        "basketball" => 0xa8521a,
        _ => 0x2b3140,
    })
}

pub fn sport_icon(sport: &str) -> Icon {
    match sport {
        "football" => Icon::SportSoccer,
        "motor_sports" => Icon::SportSteeringWheel,
        "fight" => Icon::SportBoxing,
        "hockey" => Icon::SportIceHockey,
        "basketball" => Icon::SportBasketball,
        "american_football" => Icon::SportAmericanFootball,
        "baseball" => Icon::SportBaseball,
        "rugby" | "afl" => Icon::SportRugby,
        "cricket" => Icon::SportCricket,
        "darts" => Icon::SportDarts,
        "volleyball" => Icon::SportVolleyball,
        "tennis" => Icon::SportTennis,
        "golf" => Icon::SportGolf,
        "other" => Icon::SportSki,
        _ => Icon::SportMedal,
    }
}

// ---- words

/// `2–1` once it has begun. `hide`: nothing that tells how it goes.
pub fn score(event: &SportEvent, hide: bool) -> Option<String> {
    let Shape::Duel { home, away } = &event.shape else {
        return None;
    };
    if event.status == Status::Planned {
        return None;
    }
    if hide {
        return Some("– : –".to_owned());
    }
    let one = |side: &Option<String>| side.clone().unwrap_or_else(|| "0".to_owned());
    Some(format!("{}–{}", one(&home.score), one(&away.score)))
}

/// `LIVE 63'`
fn live_words(event: &SportEvent) -> String {
    match event.clock.as_deref().filter(|clock| !clock.is_empty()) {
        Some(clock) => format!("LIVE {clock}"),
        None => "LIVE".to_owned(),
    }
}

fn surname(name: &str) -> &str {
    name.rsplit(' ').next().unwrap_or(name)
}

/// `UFC 336`, or `Fight Night`.
pub fn night(event: &SportEvent) -> String {
    match &event.shape {
        Shape::Fight { numbered: true, .. } => event
            .name
            .split(':')
            .next()
            .unwrap_or(&event.name)
            .to_owned(),
        _ => "Fight Night".to_owned(),
    }
}

/// The two lines under the picture: the name, then when and where.
fn under(event: &SportEvent) -> (String, String) {
    let soon = match (event.status, event.starts_at) {
        (Status::Live, _) => "Live now".to_owned(),
        (Status::Over, _) => "Finished".to_owned(),
        (_, Some(start)) => when(start),
        _ => String::new(),
    };
    let first = match &event.shape {
        Shape::Duel { home, away } => {
            format!("{} – {}", home.team.short_name, away.team.short_name)
        }
        Shape::Fight { card, .. } => card.first().map_or_else(
            || event.name.clone(),
            |bout| {
                let [left, right] = &bout.fighters;
                format!("{} – {}", surname(&left.name), surname(&right.name))
            },
        ),
        Shape::Race(race) => race.circuit.clone(),
        // A television channel: `(FHD) : SKY SPORTS F1`.
        Shape::Show => {
            let name = event.name.split_once(" : ").map(|(_, name)| name.trim());
            name.unwrap_or(&event.name).to_owned()
        }
    };
    let second = match &event.shape {
        Shape::Race(race) => race_dates(race, event),
        _ => [soon, event.league.clone()]
            .into_iter()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(" · "),
    };
    (first, second)
}

/// `12 Mar – 14 Mar`
fn race_dates(race: &Race, event: &SportEvent) -> String {
    let first = race.sessions.first().map(|s| s.starts_at);
    let last = race.sessions.last().map(|s| s.starts_at);
    match (first, last) {
        (Some(first), Some(last)) => span(first, last),
        _ => event.starts_at.map_or_else(String::new, |start| {
            format!("{}, {}", day_of(start), hour(start))
        }),
    }
}

// ---- drawing

/// Draws a picture whole, in the middle of `area`.
pub fn contain(area: Bounds<Pixels>, picture: &Arc<RenderImage>, window: &mut Window) {
    let real = picture.size(0);
    let ratio = real.width.0 as f32 / (real.height.0 as f32).max(1.);
    let width = area.size.width.min(area.size.height * ratio);
    let whole = size(width, width / ratio);
    let at = Bounds::new(
        point(
            area.center().x - whole.width / 2.,
            area.center().y - whole.height / 2.,
        ),
        whole,
    );
    // One that cannot be drawn leaves its place empty.
    let _ = window.paint_image(at, at, Corners::default(), picture.clone(), 0, false);
}

/// The right side of a tile, cut on a slant from `top` to `bottom` (shares of the width), with round
/// corners on the right.
fn right_half(at: Bounds<Pixels>, (top, bottom): (f32, f32), round: Pixels) -> Option<Path> {
    let (left, up, right, down) = (at.left(), at.top(), at.right(), at.bottom());
    let width = at.size.width;
    let mut path = PathBuilder::fill();
    path.move_to(point(left + width * top, up));
    path.line_to(point(right - round, up));
    path.curve_to(point(right, up + round), point(right, up));
    path.line_to(point(right, down - round));
    path.curve_to(point(right - round, down), point(right, down));
    path.line_to(point(left + width * bottom, down));
    path.close();
    path.build().ok()
}

fn gradient(angle: f32, from: Rgba, to: Rgba) -> Background {
    linear_gradient(
        angle,
        linear_color_stop(from, 0.),
        linear_color_stop(to, 1.),
    )
}

/// Two colours met on a slanted line, a crest on each.
fn duel(
    home: &Team,
    away: &Team,
    width: f32,
    window: &mut Window,
    cx: &mut App,
) -> impl IntoElement + use<> {
    let (a, b) = pair(home, away);
    let asked = pts(width * 0.28, window);
    let mut crest = |team: &Team| picture(team.logo.as_deref()?, asked, window, cx);
    let crests = [crest(home), crest(away)];
    let corner = pts(ui::corners(cx), window);
    let white = color([255; 3]);
    let black = color([0; 3]);
    canvas(
        |_, _, _| {},
        move |at, (), window, _| {
            let left = gradient(150., mix(white, a, 0.12), mix(black, a, 0.38));
            window.paint_quad(fill(at, left).corner_radii(corner));
            if let Some(path) = right_half(at, (0.57, 0.43), corner) {
                window.paint_path(
                    path,
                    gradient(210., mix(white, b, 0.12), mix(black, b, 0.42)),
                );
            }
            for (share, crest) in [0.27, 0.73].into_iter().zip(&crests) {
                let Some(crest) = crest else { continue };
                let side = size(at.size.width * 0.25, at.size.height * 0.52);
                let middle = point(at.left() + at.size.width * share, at.center().y);
                let place = Bounds::new(
                    point(middle.x - side.width / 2., middle.y - side.height / 2.),
                    side,
                );
                contain(place, crest, window);
            }
        },
    )
    .absolute()
    .inset_0()
    .size_full()
}

/// The two fighters face to face, red side and blue side.
fn fight(pictures: Vec<Option<Arc<RenderImage>>>, corner: Pixels) -> impl IntoElement + use<> {
    canvas(
        |_, _, _| {},
        move |at, (), window, _| {
            let (red, blue) = (rgb(0xa3141f), rgb(0x214a96));
            window.paint_quad(fill(at, gradient(100., red, rgb(0x3a0a12))).corner_radii(corner));
            if let Some(path) = right_half(at, (0.55, 0.45), corner) {
                window.paint_path(path, gradient(100., rgb(0x0c1530), blue));
            }
            for (n, fighter) in pictures.iter().enumerate() {
                let Some(fighter) = fighter else { continue };
                let real = fighter.size(0);
                let ratio = real.width.0 as f32 / (real.height.0 as f32).max(1.);
                let height = at.size.height * 4.4;
                let width = height * ratio;
                let left = match n {
                    0 => at.left() - at.size.width * 0.1,
                    _ => at.right() + at.size.width * 0.1 - width,
                };
                let whole = Bounds::new(
                    point(left, at.top() + at.size.height * 0.07),
                    size(width, height),
                );
                let _ =
                    window.paint_image(at, whole, Corners::all(corner), fighter.clone(), 0, false);
            }
        },
    )
    .absolute()
    .inset_0()
    .size_full()
}

/// The line of a circuit, whole, in `at`.
pub fn track_path(
    track: &[[f32; 2]],
    share: f32,
    at: Bounds<Pixels>,
    width: Pixels,
    closed: bool,
) -> Option<(Path, f32)> {
    let (right, bottom) = track
        .iter()
        .fold((1f32, 1f32), |(x, y), p| (x.max(p[0]), y.max(p[1])));
    let scale = f32::from(at.size.width) / (right + 60.);
    let scale = scale.min(f32::from(at.size.height) / (bottom + 60.));
    let place = |p: [f32; 2]| {
        let spare = |all: Pixels, used: f32| (f32::from(all) - used * scale) / 2.;
        at.origin
            + point(
                px(spare(at.size.width, right) + p[0] * scale),
                px(spare(at.size.height, bottom) + p[1] * scale),
            )
    };
    let points = drawn(track, share, closed);
    let mut path = PathBuilder::stroke(width).with_style(PathStyle::Stroke(StrokeOptions {
        line_width: f32::from(width),
        line_join: LineJoin::Round,
        line_cap: LineCap::Round,
        miter_limit: 4.,
    }));
    let (first, rest) = points.split_first()?;
    path.move_to(place(*first));
    for p in rest {
        path.line_to(place(*p));
    }
    Some((path.build().ok()?, scale))
}

/// The part of a line that is `share` of its whole length: the track draws itself.
pub fn drawn(points: &[[f32; 2]], share: f32, closed: bool) -> Vec<[f32; 2]> {
    let mut all = points.to_vec();
    if closed {
        all.extend(points.first().copied());
    }
    let long = |a: [f32; 2], b: [f32; 2]| (a[0] - b[0]).hypot(a[1] - b[1]);
    let whole: f32 = all.windows(2).map(|p| long(p[0], p[1])).sum();
    let mut left = whole * share.clamp(0., 1.);
    let mut kept: Vec<[f32; 2]> = all.first().copied().into_iter().collect();
    for step in all.windows(2) {
        let (a, b) = (step[0], step[1]);
        let length = long(a, b);
        if length <= left {
            kept.push(b);
            left -= length;
        } else {
            let part = left / length;
            if part > 0. {
                kept.push([a[0] + (b[0] - a[0]) * part, a[1] + (b[1] - a[1]) * part]);
            }
            break;
        }
    }
    kept
}

fn chip(text: String, red: bool) -> Div {
    div()
        .absolute()
        .left(pt(10.))
        .top(pt(10.))
        .h(pt(24.))
        .px(pt(9.))
        .flex()
        .items_center()
        .rounded_full()
        .bg(match red {
            true => look::live(),
            false => black().opacity(0.55),
        })
        .text_color(look::ink())
        .text_size(pt(13.))
        .font_weight(FontWeight::BOLD)
        .whitespace_nowrap()
        .child(text)
}

fn big_word(text: String) -> Div {
    div()
        .absolute()
        .left(pt(14.))
        .right(pt(14.))
        .bottom(pt(10.))
        .font_family(look::WIDE)
        .font_weight(FontWeight::EXTRA_BOLD)
        .text_size(pt(21.))
        .line_height(relative(1.15))
        .truncate()
        .child(text)
}

/// The picture of a tile, in its frame.
fn face(
    frame: Div,
    event: &SportEvent,
    (width, height): (f32, f32),
    window: &mut Window,
    cx: &mut App,
) -> Div {
    let corner = pts(ui::corners(cx), window);
    // What is behind the picture is as round as it is.
    let frame = frame.rounded(corner);
    let asked = pts(width * 1.1, window);
    // The pictures of the addons already say it, at the same place.
    let told = matches!(event.shape, Shape::Show) && event.picture.is_some();
    let live = event.status == Status::Live && !told;
    let live = live.then(|| chip(live_words(event), true));
    let frame = match &event.shape {
        Shape::Duel { home, away } => frame.child(duel(&home.team, &away.team, width, window, cx)),
        Shape::Fight { card, .. } => {
            let pictures = card.first().map_or_else(Vec::new, |bout| {
                let [left, right] = &bout.fighters;
                let mut get = |url: &str| picture(url, pts(width * 1.2, window), window, cx);
                vec![get(&left.left), get(&right.right)]
            });
            frame
                .child(fight(pictures, corner))
                .child(ui::shade(0.62, 0.78, cx))
                .child(big_word(night(event)))
        }
        Shape::Race(race) => {
            let shown = race.picture.as_deref();
            let shown = shown.and_then(|url| picture(url, asked, window, cx));
            let line = race.track.as_ref().map(|track| track.points.clone());
            let name = event.name.replace(" Grand Prix", "");
            frame
                .bg(gradient(150., rgb(0xc40a02), rgb(0x4a0603)))
                .children(shown.map(|shown| ui::cover(shown, corner)))
                .child(ui::shade(0.66, 0.74, cx))
                .children(line.map(|line| {
                    canvas(
                        |_, _, _| {},
                        move |at, (), window, _| {
                            let one = at.size.width;
                            if let Some((path, _)) = track_path(&line, 1., at, one * 0.035, true) {
                                window.paint_path(path, white());
                            }
                        },
                    )
                    .absolute()
                    .right(pt(12.))
                    .top(pt(12.))
                    .w(pt(84.))
                    .h(pt(74.))
                }))
                .when(live.is_none() && race.sprint, |frame| {
                    frame.child(chip("Sprint".to_owned(), false))
                })
                .child(big_word(name))
        }
        Shape::Show => {
            let own = sport_color(&event.sport);
            let shown = event.picture.as_deref();
            let shown = shown.and_then(|url| picture(url, asked, window, cx));
            let white = color([255; 3]);
            let black = color([0; 3]);
            let large = icon(sport_icon(&event.sport), pt(height * 0.56)).opacity(0.9);
            frame
                .bg(gradient(160., mix(white, own, 0.2), mix(black, own, 0.5)))
                .flex()
                .items_center()
                .justify_center()
                .child(large)
                .children(shown.map(|shown| ui::cover(shown, corner)))
        }
    };
    frame.children(live).child(ui::rim(cx))
}

/// One event, as large as `shape`. `id` is its own on the screen. `hide`: without its score.
pub fn tile(
    id: impl Into<ElementId>,
    event: &SportEvent,
    hide: bool,
    open: impl Fn(&mut Window, &mut App) + 'static,
    window: &mut Window,
    cx: &mut App,
) -> Stateful<Div> {
    let id = id.into();
    let shape = ui::wide(cx);
    let hover = window.use_keyed_state((id.clone(), "hover"), cx, |_, _| Hover::default());
    let inside = face(div(), event, shape, window, cx);
    let picture = ui::growing(
        &hover,
        shape,
        0.05,
        |frame| frame.child(inside.size_full().absolute().inset_0()),
        cx,
    );
    let (first, second) = under(event);
    let score = score(event, hide);
    let flag = match &event.shape {
        Shape::Race(race) => race.country.as_deref().and_then(|c| nation(c, 20.)),
        _ => None,
    };
    let says = format!("{first}, {second}");
    div()
        .id(id)
        .role(Role::Button)
        .aria_label(says)
        .tab_index(0)
        .flex_none()
        .w(pt(shape.0))
        .cursor_pointer()
        .rounded(pt(ui::corners(cx)))
        .hover(|style| style)
        .focus_visible(ui::ring(cx))
        .child(picture)
        .child(
            div()
                .mt(pt(11.))
                .flex()
                .items_center()
                .gap(pt(8.))
                .text_size(pt(14.))
                .line_height(relative(1.3))
                .font_weight(FontWeight::SEMIBOLD)
                .children(flag)
                .child(div().flex_1().min_w_0().truncate().child(first))
                .children(score.map(|score| div().flex_none().child(score))),
        )
        .child(
            ui::faint(second)
                .text_size(pt(13.))
                .line_height(relative(1.3))
                .truncate(),
        )
        .on_click(move |_, window, cx| open(window, cx))
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    fn team(colors: &[&str]) -> Team {
        Team {
            id: "espn:soccer/eng.1:1".into(),
            name: "a".into(),
            short_name: "a".into(),
            colors: colors.iter().map(|c| (*c).to_owned()).collect(),
            logo: None,
            sport: "football".into(),
            league: "Premier League".into(),
            players: Vec::new(),
        }
    }

    #[test]
    fn two_sides_never_look_the_same() {
        let (red, also_red) = (team(&["#e00000"]), team(&["#d80000", "#ffffff"]));
        let (a, b) = pair(&red, &also_red);
        assert_ne!(a, b);
        let (a, b) = pair(&red, &team(&["#ffffff", "#0000e0"]));
        assert_eq!((a, b), (color([224, 0, 0]), color([0, 0, 224])));
    }

    #[test]
    fn a_line_draws_itself_bit_by_bit() {
        let square = [[0., 0.], [10., 0.], [10., 10.], [0., 10.]];
        assert_eq!(drawn(&square, 0., true), [[0., 0.]]);
        assert_eq!(
            drawn(&square, 0.375, true),
            [[0., 0.], [10., 0.], [10., 5.]]
        );
        assert_eq!(drawn(&square, 1., true).len(), 5);
    }
}
