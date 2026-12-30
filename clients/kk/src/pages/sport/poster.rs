//! The large poster: a scene behind the page, and the words on it.
//!
//! The scenes are drawn for 1440 × 900 points. What is on the right stays against the right side,
//! and shrinks in a smaller window.

use std::sync::Arc;

use film_core::sport::{Bout, Fighter, Race, Shape, SportEvent, Status, Team};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

use super::tile::{
    color, contain, mix, night, own, pair, score, sport_color, sport_icon, track_path,
};
use super::{day_of, hour, plain_day};
use crate::icons::{icon, nation};
use crate::look;
use crate::pictures::{Finish, finished, picture};
use crate::ui::{self, pt, pts};

/// What the large poster is about.
#[derive(Clone, Copy)]
pub enum Subject<'a> {
    Event(&'a SportEvent),
    /// A team without a match in the coming days.
    Team(&'a Team),
}

impl Subject<'_> {
    /// The two colours of the scene.
    fn colors(self) -> (Rgba, Rgba) {
        match self {
            Self::Team(team) => own(team),
            Self::Event(event) => match &event.shape {
                Shape::Duel { home, away } => pair(&home.team, &away.team),
                Shape::Fight { .. } => (rgb(0x7c1019), rgb(0x17325f)),
                Shape::Race(_) => (rgb(0x6d0a06), rgb(0x12080a)),
                Shape::Show => (sport_color(&event.sport), sport_color(&event.sport)),
            },
        }
    }

    /// Very dark, the colour of the page under it.
    pub fn deep(self) -> Hsla {
        let (a, b) = self.colors();
        let part = |a: f32, b: f32| (a + b) * 0.045 + 3. / 255.;
        Rgba {
            r: part(a.r, b.r),
            g: part(a.g, b.g),
            b: part(a.b, b.b),
            a: 1.,
        }
        .into()
    }
}

// ---- the scene

/// One thing to paint. Places are in points of the design, `right` against the right side.
enum Layer {
    /// From x to x, over the whole height, one colour then another from left to right.
    Band(Option<f32>, Option<f32>, Rgba, Rgba),
    /// From a share of the height to the bottom.
    Floor(f32, Rgba, Rgba),
    /// The second colour, cut on a slant.
    Slant(Rgba, Rgba),
    /// Whole, inside a box: x, y, width, height.
    Picture(Arc<RenderImage>, [f32; 4]),
    /// A tall cut-out from its top: x, y, height.
    Tall(Arc<RenderImage>, [f32; 3]),
    /// Over everything.
    Cover(Arc<RenderImage>),
    /// The line of a circuit, `share` of it drawn.
    Track(Vec<[f32; 2]>, f32),
}

/// Where the design is in this window.
#[derive(Clone, Copy)]
struct Stage {
    width: f32,
    height: f32,
    scale: f32,
    origin: Point<Pixels>,
    /// One point.
    one: f32,
}

impl Stage {
    fn x(self, x: f32) -> f32 {
        self.width - (1440. - x) * self.scale
    }

    fn at(self, x: f32, y: f32) -> Point<Pixels> {
        self.origin + point(px(x * self.one), px(y * self.one))
    }

    fn design(self, [x, y, w, h]: [f32; 4]) -> Bounds<Pixels> {
        let s = self.scale;
        Bounds::new(
            self.at(self.x(x), y * s),
            size(px(w * s * self.one), px(h * s * self.one)),
        )
    }
}

fn flow(angle: f32, from: Rgba, to: Rgba) -> Background {
    linear_gradient(
        angle,
        linear_color_stop(from, 0.),
        linear_color_stop(to, 1.),
    )
}

fn paint(layer: &Layer, stage: Stage, window: &mut Window) {
    let s = stage.scale;
    match layer {
        Layer::Band(from, to, a, b) => {
            let from = from.map_or(0., |x| stage.x(x).max(0.));
            let to = to.map_or(stage.width, |x| stage.x(x).max(0.));
            if to > from {
                let area = Bounds::from_corners(stage.at(from, 0.), stage.at(to, stage.height));
                window.paint_quad(fill(area, flow(90., *a, *b)));
            }
        }
        Layer::Floor(share, a, b) => {
            let area = Bounds::from_corners(
                stage.at(0., stage.height * share),
                stage.at(stage.width, stage.height),
            );
            window.paint_quad(fill(area, flow(180., *a, *b)));
        }
        Layer::Slant(a, b) => {
            // As the mock-up: 160 to the left for 900 down.
            let top = stage.x(1090.);
            let bottom = top - 160. / 900. * stage.height;
            let mut path = PathBuilder::fill();
            path.move_to(stage.at(top, 0.));
            path.line_to(stage.at(stage.width, 0.));
            path.line_to(stage.at(stage.width, stage.height));
            path.line_to(stage.at(bottom, stage.height));
            path.close();
            if let Ok(path) = path.build() {
                window.paint_path(path, flow(190., *a, *b));
            }
        }
        Layer::Picture(picture, place) => contain(stage.design(*place), picture, window),
        Layer::Tall(picture, [x, y, height]) => {
            let real = picture.size(0);
            let ratio = real.width.0 as f32 / (real.height.0 as f32).max(1.);
            let place = stage.design([*x, *y, height * ratio, *height]);
            // One that cannot be drawn leaves its place empty.
            let _ = window.paint_image(place, place, Corners::default(), picture.clone(), 0, false);
        }
        Layer::Cover(picture) => {
            let area = Bounds::from_corners(stage.at(0., 0.), stage.at(stage.width, stage.height));
            ui::paint_cover(area, picture, px(0.), window);
        }
        Layer::Track(line, share) => {
            let area = stage.design([880., 112., 500., 440.]);
            let wide = area.size.width;
            if let Some((path, _)) = track_path(line, 1., area, wide * 0.032, true) {
                window.paint_path(path, black().opacity(0.42));
            }
            let whole = *share >= 1.;
            if *share > 0.
                && let Some((path, _)) =
                    track_path(line, *share, area, px(7. * s * stage.one), whole)
            {
                window.paint_path(path, white());
            }
        }
    }
}

/// The dark left side, then the first colour.
fn ground(a: Rgba) -> [Layer; 4] {
    let dark: Rgba = rgb(0x07080a);
    let mid = mix(a, dark, 0.4);
    [
        Layer::Band(None, Some(58.), dark, dark),
        Layer::Band(Some(58.), Some(490.), dark, mid),
        Layer::Band(Some(490.), Some(922.), mid, a),
        Layer::Band(Some(922.), None, a, a),
    ]
}

fn slant(b: Rgba) -> Layer {
    let white = color([255; 3]);
    Layer::Slant(mix(white, b, 0.08), mix(color([0; 3]), b, 0.34))
}

/// The pictures of a match: one side, then the other, the back one first.
fn places(sport: &str) -> [[[f32; 4]; 2]; 2] {
    let wide = ["basketball", "american_football", "baseball"].contains(&sport);
    let head = sport != "football";
    let z = if sport == "hockey" { 0.74 } else { 1. };
    let low = |by: f32| if head { by } else { 0. };
    [(600., 490.), (910., 1050.)].map(|(front, back): (f32, f32)| {
        let square = |x: f32, y: f32, side: f32| [x, y, side, side];
        match wide {
            true => [
                square(back - 20., 190., 520.),
                square(front - 10., 150., 600.),
            ],
            false => [
                square(back + 250. * (1. - z), 132. + low(80.), 500. * z),
                square(front + 295. * (1. - z), 92. + low(74.), 590. * z),
            ],
        }
    })
}

struct Looks<'w, 'a> {
    window: &'w mut Window,
    cx: &'a mut App,
    scale: f32,
}

impl Looks<'_, '_> {
    fn picture(&mut self, url: &str, points: f32) -> Option<Arc<RenderImage>> {
        let width = pts(points * self.scale, self.window);
        picture(url, width, self.window, self.cx)
    }

    /// A player or a fighter, fading away at the bottom.
    fn cut_out(&mut self, url: &str, points: f32, finish: Finish) -> Option<Arc<RenderImage>> {
        let width = pts(points * self.scale, self.window);
        finished(url, width, finish, self.window, self.cx)
    }

    /// The players of a team, or its crest.
    fn team(
        &mut self,
        team: &Team,
        both: bool,
        places: [[f32; 4]; 2],
        crest: [f32; 4],
        enter: f32,
        layers: &mut Vec<Layer>,
    ) {
        let move_by = |[x, y, w, h]: [f32; 4]| [x + enter, y, w, h];
        if both {
            for (n, player) in [(1, 0), (0, 1)] {
                let Some(shown) = team.players.get(n) else {
                    continue;
                };
                let light = if player == 0 { 60 } else { 100 };
                let finish = Finish::Fade {
                    from: 62,
                    to: 94,
                    light,
                };
                let [_, _, side, _] = places[player];
                if let Some(shown) = self.cut_out(&shown.picture, side, finish) {
                    layers.push(Layer::Picture(shown, move_by(places[player])));
                }
            }
            return;
        }
        let crest_picture = team
            .logo
            .as_deref()
            .and_then(|url| self.picture(url, crest[2]));
        if let Some(shown) = crest_picture {
            layers.push(Layer::Picture(shown, move_by(crest)));
        }
    }
}

/// The scene, filling its parent. `enter`: 0 when it comes, 1 when it is there. `ink`: how much of
/// a circuit is drawn.
pub fn scene(subject: Subject, enter: f32, ink: f32, window: &mut Window, cx: &mut App) -> Div {
    let one = f32::from(pts(1., window));
    let view = window.viewport_size();
    let (width, height) = (f32::from(view.width) / one, f32::from(view.height) / one);
    let scale = (width / 1440.).min(height / 900.).clamp(0.55, 1.);
    let slide = 56. * (1. - enter.clamp(0., 1.));
    let (a, b) = subject.colors();
    let mut layers = Vec::new();
    let mut looks = Looks { window, cx, scale };
    let mut large = None;
    match subject {
        Subject::Team(team) => {
            layers.extend(ground(a));
            layers.push(slant(b));
            match team.players.first() {
                Some(_) => looks.team(
                    team,
                    true,
                    [[1000., 150., 500., 500.], [760., 92., 590., 590.]],
                    [900., 170., 330., 330.],
                    slide,
                    &mut layers,
                ),
                None => looks.team(
                    team,
                    false,
                    Default::default(),
                    [900., 170., 330., 330.],
                    slide,
                    &mut layers,
                ),
            }
        }
        Subject::Event(event) => match &event.shape {
            Shape::Duel { home, away } => {
                let both = !home.team.players.is_empty() && !away.team.players.is_empty();
                let [left, right] = places(&event.sport);
                layers.extend(ground(a));
                let crest = |x| [x, 190., 300., 300.];
                looks.team(&home.team, both, left, crest(690.), -slide, &mut layers);
                layers.push(slant(b));
                looks.team(&away.team, both, right, crest(1060.), slide, &mut layers);
            }
            Shape::Fight { card, .. } => {
                layers.extend(ground(a));
                layers.push(slant(b));
                let finish = Finish::Fade {
                    from: 26,
                    to: 37,
                    light: 100,
                };
                if let Some(bout) = card.first() {
                    let [left, right] = &bout.fighters;
                    let sides = [(&left.left, 620. - slide), (&right.right, 970. + slide)];
                    for (url, x) in sides {
                        if let Some(shown) = looks.cut_out(url, 800., finish) {
                            layers.push(Layer::Tall(shown, [x, 84., 1500.]));
                        }
                    }
                }
            }
            Shape::Race(race) => {
                let photo = race.picture.as_deref();
                let photo = photo.and_then(|url| looks.picture(url, 1440. / scale.max(0.1)));
                match photo {
                    Some(photo) => layers.push(Layer::Cover(photo)),
                    None => {
                        let red = rgb(0xb30a03);
                        layers.push(Layer::Band(None, Some(490.), rgb(0x100304), rgb(0x3a0503)));
                        layers.push(Layer::Band(Some(490.), None, rgb(0x3a0503), red));
                    }
                }
                let shade = |alpha: f32| Rgba {
                    a: alpha,
                    ..rgb(0x0a0405)
                };
                layers.push(Layer::Band(None, Some(690.), shade(0.94), shade(0.55)));
                layers.push(Layer::Band(Some(690.), None, shade(0.55), shade(0.12)));
                layers.push(Layer::Floor(0.4, shade(0.), shade(0.5)));
                if let Some(track) = &race.track {
                    layers.push(Layer::Track(track.points.clone(), ink));
                }
            }
            Shape::Show => {
                let white = color([255; 3]);
                let black = rgb(0x07080a);
                layers.push(Layer::Band(
                    None,
                    Some(900.),
                    mix(a, black, 0.3),
                    mix(a, black, 0.9),
                ));
                layers.push(Layer::Band(
                    Some(900.),
                    None,
                    mix(a, black, 0.9),
                    mix(a, white, 0.82),
                ));
                let addon = event.picture.as_deref();
                let addon = addon.and_then(|url| looks.picture(url, 480.));
                match addon {
                    Some(shown) => {
                        layers.push(Layer::Picture(shown, [880. + slide, 130., 480., 420.]))
                    }
                    None => large = Some(sport_icon(&event.sport)),
                }
            }
        },
    }
    let paint_all = canvas(
        |_, _, _| {},
        move |bounds, (), window, _| {
            let stage = Stage {
                width,
                height,
                scale,
                origin: bounds.origin,
                one,
            };
            for layer in &layers {
                paint(layer, stage, window);
            }
        },
    )
    .absolute()
    .inset_0()
    .size_full();
    let large = large.map(|which| {
        let side = 330. * scale;
        icon(which, pt(side))
            .opacity(0.88)
            .absolute()
            .left(pt(width - (1440. - 960. - slide) * scale))
            .top(pt(160. * scale))
    });
    div()
        .absolute()
        .inset_0()
        .size_full()
        .overflow_hidden()
        .child(paint_all)
        .children(large)
}

// ---- the words

fn live_chip() -> Div {
    div()
        .flex_none()
        .h(pt(26.))
        .px(pt(10.))
        .flex()
        .items_center()
        .rounded_full()
        .bg(look::live())
        .text_color(look::ink())
        .text_size(pt(14.))
        .font_weight(FontWeight::BOLD)
        .child("Live")
}

/// Whether it is live, then whose it is.
fn kick(
    event: Option<&SportEvent>,
    league: &str,
    logo: Option<&str>,
    more: Vec<AnyElement>,
    window: &mut Window,
    cx: &mut App,
) -> Div {
    let live = event.filter(|event| event.status == Status::Live);
    let logo = logo.and_then(|url| picture(url, pts(64., window), window, cx));
    let logo = logo.map(|shown| {
        let real = shown.size(0);
        let ratio = real.width.0 as f32 / (real.height.0 as f32).max(1.);
        let high = 30f32.min(64. / ratio);
        img(shown).flex_none().w(pt(high * ratio)).h(pt(high))
    });
    div()
        .flex()
        .items_center()
        .gap(pt(12.))
        .h(pt(34.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(look::dim())
        .when_some(live, |line, event| {
            let clock = event.clock.clone().filter(|clock| !clock.is_empty());
            line.child(live_chip()).children(clock.map(|clock| {
                div()
                    .text_color(look::ink())
                    .text_size(pt(17.))
                    .font_weight(FontWeight::BOLD)
                    .child(clock)
            }))
        })
        .children(logo)
        .child(div().min_w_0().truncate().child(league.to_owned()))
        .children(more)
}

fn wide_name(text: String, size: f32, line: f32) -> Div {
    div()
        .mt(pt(16.))
        .font_family(look::WIDE)
        .font_weight(FontWeight::EXTRA_BOLD)
        .text_size(pt(size))
        .line_height(relative(line))
        .line_clamp(2)
        .text_ellipsis()
        .child(text)
}

fn sum(text: String) -> Div {
    div()
        .mt(pt(10.))
        .text_size(pt(16.))
        .line_height(relative(1.45))
        .text_color(look::ink().opacity(0.88))
        .line_clamp(2)
        .text_ellipsis()
        .child(text)
}

fn surname(name: &str) -> &str {
    name.rsplit(' ').next().unwrap_or(name)
}

/// `Tomorrow, 19:00, Bell Centre`
fn when_and_where(event: &SportEvent, with_hour: bool) -> String {
    let start = event.starts_at.filter(|_| event.status == Status::Planned);
    let day = start.map(|start| match with_hour {
        true => format!("{}, {}", day_of(start), hour(start)),
        false => day_of(start),
    });
    [day, event.place.clone()]
        .into_iter()
        .flatten()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(", ")
}

fn match_words(
    event: &SportEvent,
    (home, away): (&Team, &Team),
    hide: bool,
    window: &mut Window,
    cx: &mut App,
) -> Div {
    let mut crest = |team: &Team| {
        let shown = team.logo.as_deref();
        let shown = shown.and_then(|url| picture(url, pts(92., window), window, cx));
        div().flex_none().size(pt(92.)).children(shown.map(|shown| {
            canvas(
                |_, _, _| {},
                move |at, (), window, _| contain(at, &shown, window),
            )
            .size_full()
        }))
    };
    let (left, right) = (crest(home), crest(away));
    let begun = score(event, hide);
    let large = if begun.is_some() { 88. } else { 60. };
    let middle = begun.unwrap_or_else(|| event.starts_at.map_or_else(|| "–".to_owned(), hour));
    let score = div()
        .mt(pt(20.))
        .flex()
        .items_center()
        .gap(pt(22.))
        .child(left)
        .child(
            div()
                .flex_none()
                .whitespace_nowrap()
                .font_family(look::display(cx))
                .font_weight(FontWeight::EXTRA_BOLD)
                .text_size(pt(large))
                .line_height(relative(1.))
                .child(middle),
        )
        .child(right);
    div()
        .child(score)
        .child(
            div()
                .mt(pt(18.))
                .font_family(look::display(cx))
                .font_weight(FontWeight::BOLD)
                .text_size(pt(30.))
                .line_height(relative(1.12))
                .line_clamp(2)
                .text_ellipsis()
                .child(format!("{} – {}", home.name, away.name)),
        )
        .child(sum(when_and_where(event, false)))
}

fn fight_words(event: &SportEvent, bout: &Bout) -> Div {
    let [left, right] = &bout.fighters;
    let who = |fighter: &Fighter| {
        let flag = fighter.country.as_deref().and_then(|c| nation(c, 26.));
        let record = fighter.record.clone().unwrap_or_default();
        div()
            .flex()
            .items_center()
            .gap(pt(10.))
            .children(flag)
            .child(format!("{} {record}", fighter.name).trim().to_owned())
    };
    let rounds = bout.rounds.map(|n| format!("{n} rounds"));
    let kind = [bout.weight_class.clone(), rounds]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(", ");
    let when = when_and_where(event, true);
    let line = [kind, when]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(". ");
    let name = format!("{}\n{}", surname(&left.name), surname(&right.name));
    div()
        .child(wide_name(name, 74., 0.98))
        .child(
            div()
                .mt(pt(14.))
                .flex()
                .flex_wrap()
                .items_center()
                .gap_x(pt(24.))
                .gap_y(pt(6.))
                .text_size(pt(16.))
                .font_weight(FontWeight::SEMIBOLD)
                .child(who(left))
                .child(who(right)),
        )
        .child(sum(line).mt(pt(8.)))
}

fn race_words(event: &SportEvent, race: &Race, now: i64) -> Div {
    let facts: Vec<String> = [
        Some(race.circuit.clone()),
        race.length_km.map(|km| format!("{km} km")),
        race.laps.map(|laps| format!("{laps} laps")),
        race.track
            .as_ref()
            .filter(|track| !track.corners.is_empty())
            .map(|track| format!("{} turns", track.corners.len())),
    ]
    .into_iter()
    .flatten()
    .filter(|part| !part.is_empty())
    .collect();
    let flag = race.country.as_deref().and_then(|c| nation(c, 26.));
    let next = race.sessions.iter().position(|s| s.ends_at > now);
    let plates = race.sessions.iter().enumerate().map(|(n, session)| {
        let red = session.name == "Race" || session.name == "Sprint";
        let name = session.name.replace("Sprint Qualifying", "Sprint quali");
        let plate = div()
            .flex_none()
            .min_w(pt(116.))
            .px(pt(14.))
            .pt(pt(11.))
            .pb(pt(12.))
            .rounded(pt(16.))
            .bg(match red {
                true => Hsla::from(rgb(0xe10600)).opacity(0.82),
                false => white().opacity(0.1),
            })
            .border(pt(2.))
            .border_color(match Some(n) == next {
                true => white(),
                false => white().opacity(0.),
            })
            .text_size(pt(14.))
            .line_height(relative(1.35))
            .whitespace_nowrap();
        plate
            .child(
                div()
                    .text_size(pt(14.5))
                    .font_weight(FontWeight::BOLD)
                    .child(name),
            )
            .child(
                div()
                    .text_color(white().opacity(0.84))
                    .child(plain_day(session.starts_at)),
            )
            .child(
                div()
                    .text_color(white().opacity(0.84))
                    .child(hour(session.starts_at)),
            )
    });
    div()
        .child(wide_name(event.name.clone(), 52., 1.02))
        .child(
            div()
                .mt(pt(14.))
                .flex()
                .items_center()
                .gap(pt(10.))
                .text_size(pt(16.))
                .font_weight(FontWeight::SEMIBOLD)
                .children(flag)
                .child(div().min_w_0().truncate().child(facts.join(", "))),
        )
        .child(
            div()
                .mt(pt(20.))
                .flex()
                .flex_wrap()
                .gap(pt(8.))
                .children(plates),
        )
}

/// The words of the poster, then `buttons`. `hide`: without the score.
pub fn words(
    subject: Subject,
    hide: bool,
    buttons: Vec<AnyElement>,
    window: &mut Window,
    cx: &mut App,
) -> Div {
    let room = window.viewport_size().width / pts(1., window) - ui::EDGE * 2.;
    let body = match subject {
        Subject::Team(team) => div()
            .child(kick(None, &team.league, None, Vec::new(), window, cx))
            .child(wide_name(team.name.clone(), 52., 1.02))
            .child(sum("No match in the next days.".to_owned())),
        Subject::Event(event) => {
            let logo = event.league_logo.as_deref();
            let (mut league, mut more) = (event.league.clone(), Vec::new());
            match &event.shape {
                Shape::Race(race) => {
                    league = race
                        .round
                        .map_or_else(|| "Testing".to_owned(), |round| format!("Round {round}"));
                    if race.sprint {
                        more.push(
                            div()
                                .flex_none()
                                .h(pt(26.))
                                .px(pt(10.))
                                .flex()
                                .items_center()
                                .rounded_full()
                                .bg(black().opacity(0.5))
                                .text_color(look::ink())
                                .text_size(pt(13.))
                                .child("Sprint weekend")
                                .into_any_element(),
                        );
                    }
                }
                Shape::Fight { .. } => league = night(event),
                _ => {}
            }
            let head = kick(Some(event), &league, logo, more, window, cx);
            let body = match &event.shape {
                Shape::Duel { home, away } => {
                    match_words(event, (&home.team, &away.team), hide, window, cx)
                }
                Shape::Fight { card, .. } => match card.first() {
                    Some(bout) => fight_words(event, bout),
                    None => div().child(wide_name(event.name.clone(), 52., 1.02)),
                },
                Shape::Race(race) => race_words(event, race, chrono::Utc::now().timestamp_millis()),
                Shape::Show => {
                    let soon = match (event.status, event.starts_at) {
                        (Status::Live, _) => "On now".to_owned(),
                        (_, Some(_)) => when_and_where(event, true),
                        _ => String::new(),
                    };
                    div()
                        .child(wide_name(event.name.clone(), 52., 1.02))
                        .child(sum(soon))
                }
            };
            div().child(head).child(body)
        }
    };
    body.w(pt(room.clamp(200., 640.))).child(
        div()
            .mt(pt(22.))
            .flex()
            .flex_wrap()
            .items_center()
            .gap(pt(10.))
            .children(buttons),
    )
}
