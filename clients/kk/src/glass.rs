//! Glass, as Apple draws it, and the two pieces made of it: the button, and the drop that marks a
//! choice. The graphics card does the work: see `vendor/gpui_renderer_d3d11`.

use std::f32::consts::TAU;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

use crate::icons::{Icon, flag, icon};
use crate::look;
use crate::prefs::{self, prefs};
use crate::ui::{pt, pts, ring};

/// Which of Apple's glasses. The lengths are theirs, in points.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Glass {
    /// Under a group of buttons.
    Bar,
    /// Under a list or a page of words: darker, so that they are easy to read.
    Panel,
    /// One button, and how much light it takes: 0 at rest, 1 when pressed.
    Button(f32),
    /// A lens that passes above words. 0 when it lies flat and is not seen, 1 in flight.
    Drop(f32),
}

/// Paints glass over `bounds`. A corner larger than half the height is a round end.
pub fn paint_glass(
    bounds: Bounds<Pixels>,
    corner: Pixels,
    glass: Glass,
    window: &mut Window,
    cx: &App,
) {
    let there = window.element_opacity();
    if bounds.size.width <= px(1.) || bounds.size.height <= px(1.) || there <= 0. {
        return;
    }
    if window.has_underlay() {
        return paint_over_video(bounds, corner, glass, window);
    }
    let tint = prefs(cx).number(prefs::GLASS) as f32 / 100.;
    let veil = match glass {
        Glass::Bar | Glass::Button(_) => tint * 0.7,
        Glass::Panel => 0.72 + tint * 0.25,
        Glass::Drop(_) => 0.,
    };
    if veil > 0. {
        let round = corner
            .min(bounds.size.height / 2.)
            .min(bounds.size.width / 2.);
        let veil = fill(bounds, look::night().opacity(veil)).corner_radii(round);
        window.paint_quad(veil);
    }
    let numbers = numbers(bounds, corner, glass, there, window.scale_factor());
    // The thin shadow around it.
    window.paint_backdrop(bounds.dilate(px(2.)), numbers);
}

/// The video is not among what this window drew: Windows softens it, and the light on the glass is
/// drawn here.
fn paint_over_video(bounds: Bounds<Pixels>, corner: Pixels, glass: Glass, window: &mut Window) {
    let round = corner
        .min(bounds.size.height / 2.)
        .min(bounds.size.width / 2.);
    let one = pts(1., window);
    let (blur, dark, light) = match glass {
        Glass::Bar => (16., 0.4, 0.),
        // Read as easily over snow as over the night: the film must not show through.
        Glass::Panel => (30., 0.9, 0.),
        Glass::Button(light) => (12., 0.34, light * 0.24),
        // A lens above words: they stay sharp.
        Glass::Drop(lift) => (0., 0., 0.22 * lift.min(1.)),
    };
    if blur > 0. {
        window.soften_underlay(bounds, round, one * blur);
    }
    let there = match glass {
        Glass::Drop(lift) => lift.clamp(0., 1.),
        _ => 1.,
    };
    if dark > 0. {
        let veil = fill(bounds, look::night().opacity(dark)).corner_radii(round);
        window.paint_quad(veil);
    }
    // It takes light from above.
    let shine = linear_gradient(
        165.,
        linear_color_stop(white().opacity(0.13 + light), 0.),
        linear_color_stop(white().opacity(0.02 + light), 0.6),
    );
    let mut shine = fill(bounds, shine).corner_radii(round);
    shine.border_widths = Edges::all(px(1.));
    shine.border_color = white().opacity(0.2 * there);
    window.paint_quad(shine);
}

/// What glass.wgsl reads, in the order of its `load_material`.
fn numbers(
    bounds: Bounds<Pixels>,
    corner: Pixels,
    glass: Glass,
    there: f32,
    scale: f32,
) -> [f32; GLASS_PARAMS] {
    let lift = match glass {
        Glass::Drop(lift) => lift.min(1.),
        _ => 1.,
    };
    let device = |length: Pixels| f32::from(length) * scale;
    let (strength, frost, bend, light, button) = match glass {
        // Apple's bars are blurred over 8 points in light, 3 in dark. KK is dark.
        Glass::Bar => (0.5, 3., 45., 0., 0.),
        // The most frosted one, and almost flat: words behind must not be read through it.
        Glass::Panel => (1., 24., 14., 0., 0.),
        Glass::Button(light) => (0.5, 8., 45., light * 21. / 255., 2.),
        // Bent the other way, like the thumb of a switch: a word is never seen twice.
        Glass::Drop(_) => (0., 0.45, -5.25 * lift, 0., 0.),
    };
    let half = bounds.size / 2.;
    let center = bounds.center();
    let radius = corner.min(half.width).min(half.height);
    let rows = [
        [
            device(center.x),
            device(center.y),
            device(half.width),
            device(half.height),
        ],
        [device(radius), scale, bend * scale, frost * scale],
        // Dark, in front, without the high contrast of macOS.
        [strength, 1., 0., 0.],
        // One piece, with the soft corners of Apple.
        [light, 0., -1., 1.],
        [0., 0., 0., button],
        [0., 1., 1., 1.],
        [1., 0., 0., 0.],
        [there, lift, 0., 0.],
    ];
    let mut flat = [0.; GLASS_PARAMS];
    flat.as_chunks_mut::<4>().0.copy_from_slice(&rows);
    flat
}

/// Glass that fills its parent. The first child, so the others are above it.
pub fn glass(corner: impl Into<Pixels>, glass: Glass) -> impl IntoElement {
    let corner = corner.into();
    canvas(
        |_, _, _| {},
        move |bounds, (), window, cx| {
            paint_glass(bounds, corner, glass, window, cx);
        },
    )
    .absolute()
    .inset_0()
    .size_full()
}

/// The time between two pictures, while something moves.
#[derive(Default)]
pub struct Clock(Option<Instant>);

impl Clock {
    /// `beat` is the time between two pictures of the screen. The time measured is rounded to it:
    /// a picture is seen on the beat, even when it was drawn a little early or late.
    pub fn tick(&mut self, beat: Option<Duration>) -> f32 {
        let now = Instant::now();
        let beat = beat.map_or(1. / 60., |beat| beat.as_secs_f32());
        let past = self.0.map_or(beat, |last| (now - last).as_secs_f32());
        self.0 = Some(now);
        // After a long wait it goes on from where it was, it does not jump.
        ((past / beat).round().max(1.) * beat).min(0.05)
    }

    pub fn stop(&mut self) {
        self.0 = None;
    }
}

/// `seconds` for one swing, and how fast it calms down: at 1 it never goes too far.
pub fn spring(seconds: f32, damping: f32) -> SpringConfig {
    let pace = TAU / seconds;
    SpringConfig::new(pace * pace, 2. * damping * pace, 1.)
}

pub fn still(position: f32) -> SpringState {
    SpringState {
        position,
        velocity: 0.,
    }
}

#[derive(Default)]
struct Press {
    down: bool,
    light: f32,
    clock: Clock,
}

/// A button of glass: it takes light under the mouse, and more when pressed. The size, what it
/// shows, its name and its click are for the caller.
pub fn glass_button(id: impl Into<ElementId>, window: &mut Window, cx: &mut App) -> Stateful<Div> {
    let id = id.into();
    let press = window.use_keyed_state(id.clone(), cx, |_, _| Press::default());
    let pressed = press.clone();
    let face = canvas(
        |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
        move |bounds, hitbox, window, cx| {
            let over = hitbox.is_hovered(window);
            let (calm, beat) = (cx.reduce_motion(), window.refresh_interval(cx));
            let (light, down, moving) = press.update(cx, |press, _| {
                let wanted = if press.down {
                    1.
                } else if over {
                    0.45
                } else {
                    0.
                };
                let left = wanted - press.light;
                let moving = left.abs() > 0.01 && !calm;
                if moving {
                    // Nine tenths of the way in a tenth of a second.
                    let past = press.clock.tick(beat);
                    press.light += left * (1. - (-past / 0.045).exp());
                } else {
                    press.light = wanted;
                    press.clock.stop();
                }
                (press.light, press.down, moving)
            });
            // It gives way a little under the finger.
            let give = bounds.size.height * -0.03 * ((light - 0.45) / 0.55).max(0.);
            paint_glass(
                bounds.dilate(give),
                px(999.),
                Glass::Button(light),
                window,
                cx,
            );
            if down {
                window.on_mouse_event(move |_: &MouseUpEvent, phase, window, cx| {
                    if phase == DispatchPhase::Capture {
                        press.update(cx, |press, _| press.down = false);
                        window.refresh();
                    }
                });
            }
            if moving {
                window.request_animation_frame();
            }
        },
    )
    .absolute()
    .inset_0()
    .size_full();
    div()
        .id(id)
        .role(Role::Button)
        .relative()
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .tab_index(0)
        // For the ring of the keyboard, which follows it.
        .rounded_full()
        // Drawn again when the mouse comes and goes.
        .hover(|style| style)
        .focus_visible(ring(cx))
        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
            pressed.update(cx, |press, _| press.down = true);
            window.refresh();
        })
        .child(face)
}

/// The bubble: a plain mark at rest, a lens in flight. It lifts off, stretches with its speed,
/// lands, gives way a little, and settles. The choices, the switches and the sliders share it.
///
/// Its springs are those that two well known copies of Apple's agree on: Liquid Glass UI
/// (github.com/bilalgursen/liquid-glass, MIT) and Backdrop (github.com/Kyant0/AndroidLiquidGlass,
/// Apache-2.0).
#[derive(Default)]
struct Bubble {
    /// Left, top, width, height: a spring each.
    sides: Option<[SpringState; 4]>,
    /// How far it has left the ground, for its width and for its height: they do not swell
    /// together, as a drop of water does not.
    lift: [SpringState; 2],
    /// How much longer it is, along and across. It lags behind the speed: that is the jelly.
    pull: [SpringState; 2],
    clock: Clock,
}

/// What moves a bubble this time.
struct Push {
    wanted: [f32; 4],
    held: bool,
    /// The pointer moves it directly, without a spring.
    direct: bool,
    /// It jumps from one notch to the next, as soon as the pointer is nearer to it.
    notched: bool,
    beat: Option<Duration>,
    calm: bool,
}

impl Bubble {
    fn rest(&mut self, wanted: [f32; 4]) {
        self.sides = Some(wanted.map(still));
        self.lift = [still(0.); 2];
        self.pull = [still(0.); 2];
        self.clock.stop();
    }

    /// Moves on to the next picture. Says whether something still moves.
    fn advance(&mut self, push: Push) -> bool {
        let (Some(mut sides), false) = (self.sides, push.calm) else {
            self.rest(push.wanted);
            return false;
        };
        let past = self.clock.tick(push.beat);
        let travel = match push.held && push.notched {
            true => spring(0.2, 0.86),
            false => spring(0.43, 0.74),
        };
        for (side, wanted) in sides.iter_mut().zip(push.wanted) {
            *side = travel.step(*side, wanted, past);
        }
        if push.direct
            && let Some(before) = self.sides
        {
            let position = push.wanted[0];
            let velocity = (position - before[0].position) / past;
            // A mouse sends its moves by jerks.
            let velocity = before[0].velocity + (velocity - before[0].velocity) * 0.35;
            sides[0] = SpringState { position, velocity };
        }
        // Glass until it is almost there.
        let far = |n: usize| (sides[n].position - push.wanted[n]).abs() > 0.06 * push.wanted[n + 2];
        let up = if push.held || far(0) || far(1) {
            1.
        } else {
            0.
        };
        let swell = [spring(0.4, 0.6), spring(0.4, 0.7)];
        for (lift, swell) in self.lift.iter_mut().zip(swell) {
            *lift = swell.step(*lift, up, past);
        }
        let jelly = spring(0.36, 0.5);
        for (pull, side) in self.pull.iter_mut().zip(sides) {
            *pull = jelly.step(*pull, (side.velocity.abs() / 1300.).min(0.2), past);
        }
        let landed = sides
            .iter()
            .zip(push.wanted)
            .all(|(side, wanted)| travel.is_settled(*side, wanted, 0.05));
        let calmed = self
            .pull
            .iter()
            .all(|pull| jelly.is_settled(*pull, 0., 0.002))
            && self
                .lift
                .iter()
                .zip(swell)
                .all(|(lift, swell)| swell.is_settled(*lift, up, 0.004));
        if landed && calmed && !push.held {
            self.rest(push.wanted);
            return false;
        }
        self.sides = Some(sides);
        // Held and still: the lens stays up, nothing has to be drawn again.
        !(landed && calmed)
    }

    fn lift(&self) -> f32 {
        self.lift[0].position.clamp(0., 1.)
    }

    /// How much of the plain mark is left: it clears as soon as it leaves the ground.
    fn plain(&self) -> f32 {
        (1. - self.lift()).powi(3)
    }

    /// Where it is drawn. `grown`: how many times larger it is in flight.
    fn shape(&self, grown: Size<f32>) -> Option<Bounds<Pixels>> {
        let [x, y, w, h] = self.sides?.map(|side| side.position);
        let [along, across] = self.pull.map(|pull| pull.position);
        let [wider, higher] = self.lift.map(|lift| lift.position);
        // What it gains in length it loses in height: it is full of the same water.
        let wide = w * (1. + (grown.width - 1.) * wider) * (1. + along - across * 0.7);
        let high = h * (1. + (grown.height - 1.) * higher) * (1. + across - along * 0.7);
        let middle = point(px(x + w / 2.), px(y + h / 2.));
        Some(Bounds::centered_at(middle, size(px(wide), px(high))))
    }
}

#[derive(Clone, Copy)]
struct Hold {
    from: Pixels,
    /// Where the pointer is, once it has moved enough to be a drag and not a click.
    at: Option<Pixels>,
}

impl Hold {
    fn moved(&mut self, to: Pixels) {
        if self.at.is_some() || (to - self.from).abs() > px(4.) {
            self.at = Some(to);
        }
    }
}

fn sides(of: Bounds<Pixels>) -> [f32; 4] {
    [of.origin.x, of.origin.y, of.size.width, of.size.height].map(f32::from)
}

/// The drop of a group of choices. The places are measured from the corner of the group.
#[derive(Default)]
struct Drop {
    bubble: Bubble,
    hold: Option<Hold>,
    corner: Pixels,
    places: Vec<Bounds<Pixels>>,
}

/// A choice in flight: 12 % wider, 35 % higher, so a little higher than its bar.
const FLYING: Size<f32> = Size {
    width: 1.12,
    height: 1.35,
};

impl Drop {
    fn advance(&mut self, chosen: usize, beat: Option<Duration>, calm: bool) -> bool {
        let Some(place) = self.places.get(chosen).copied() else {
            self.bubble = Bubble::default();
            return false;
        };
        let mut wanted = sides(place);
        let at = self.hold.and_then(|hold| hold.at);
        if let Some(at) = at {
            let ends = self.places.iter().map(|place| f32::from(place.origin.x));
            let (first, last) = ends.fold((f32::MAX, f32::MIN), |(a, b), x| (a.min(x), b.max(x)));
            wanted[0] = (f32::from(at - self.corner) - wanted[2] / 2.).clamp(first, last);
        }
        self.bubble.advance(Push {
            wanted,
            held: at.is_some(),
            direct: false,
            notched: false,
            beat,
            calm,
        })
    }

    fn shape(&self) -> Option<Bounds<Pixels>> {
        self.bubble.shape(FLYING)
    }

    /// How much of the mark is under a choice.
    fn under(&self, n: usize) -> f32 {
        let (Some(shape), Some(place)) = (self.shape(), self.places.get(n)) else {
            return 0.;
        };
        let common = shape.intersect(place).size.map(|side| side.max(px(0.)));
        let share = (common.width / place.size.width) * (common.height / place.size.height);
        share.clamp(0., 1.) * self.bubble.plain()
    }

    /// The choice nearest to a point of the window.
    fn nearest(&self, x: Pixels) -> Option<usize> {
        let far = |n: usize| f32::from((self.places[n].center().x + self.corner - x).abs());
        (0..self.places.len()).min_by(|a, b| far(*a).total_cmp(&far(*b)))
    }
}

/// What to do with the new value.
type Changed<T> = Rc<dyn Fn(T, &mut Window, &mut App)>;

/// One choice. A word is enough: `"Home".into()`.
#[derive(Clone, Default)]
pub struct Choice {
    pub name: SharedString,
    pub icon: Option<Icon>,
    /// The code of a country, or of a language.
    pub flag: Option<SharedString>,
    pub count: Option<SharedString>,
}

impl<T: Into<SharedString>> From<T> for Choice {
    fn from(name: T) -> Self {
        Self {
            name: name.into(),
            ..Self::default()
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Style {
    /// Words on the page, the mark is a veil.
    Words,
    /// On a bar of glass, with a white mark.
    Glass,
    /// In a dark groove, with a white mark. For the settings.
    Groove,
    /// Each in its own pill, on several lines.
    Tags,
    /// One under the other.
    List,
}

/// A group of choices with its drop. A click sends the drop there; in a line, it can also be taken
/// and dragged, as on an iPhone.
#[derive(IntoElement)]
pub struct Choices {
    id: ElementId,
    choices: Vec<Choice>,
    chosen: Option<usize>,
    picked: Changed<usize>,
    style: Style,
    small: bool,
}

impl Choices {
    pub fn new(
        id: impl Into<ElementId>,
        choices: impl IntoIterator<Item = impl Into<Choice>>,
        chosen: Option<usize>,
        picked: impl Fn(usize, &mut Window, &mut App) + 'static,
    ) -> Self {
        Self {
            id: id.into(),
            choices: choices.into_iter().map(Into::into).collect(),
            chosen,
            picked: Rc::new(picked),
            style: Style::Words,
            small: false,
        }
    }

    pub fn on_glass(mut self) -> Self {
        self.style = Style::Glass;
        self
    }

    pub fn groove(mut self) -> Self {
        self.style = Style::Groove;
        self
    }

    pub fn tags(mut self) -> Self {
        self.style = Style::Tags;
        self
    }

    pub fn list(mut self) -> Self {
        self.style = Style::List;
        self
    }

    pub fn small(mut self) -> Self {
        self.small = true;
        self
    }
}

impl RenderOnce for Choices {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let Self {
            id,
            choices,
            chosen,
            picked,
            style,
            small,
        } = self;
        let drop = window.use_keyed_state(id.clone(), cx, |_, _| Drop::default());
        let count = choices.len();
        let (mark, plain, ink) = match style {
            Style::Glass => (look::ink(), look::ink(), look::night()),
            Style::Groove | Style::Tags => (look::ink(), look::dim(), look::night()),
            Style::Words | Style::List => (look::fill_more(), look::dim(), look::ink()),
        };
        let list = style == Style::List;
        let (height, side) = match (style, small) {
            (Style::Glass, _) => (36., 0.),
            (Style::Groove, true) => (28., 11.),
            (Style::Groove, false) => (36., 16.),
            (Style::Tags, _) => (34., 13.),
            (Style::Words | Style::List, _) => (44., 16.),
        };
        // A line of choices is taken and dragged; several lines are only clicked.
        let dragged = !matches!(style, Style::Tags | Style::List);
        let faces: Vec<_> = choices
            .into_iter()
            .enumerate()
            .map(|(n, choice)| {
                let on = chosen == Some(n);
                let color = blend(plain, ink, drop.read(cx).under(n));
                let (places, keys, clicks) = (drop.clone(), picked.clone(), picked.clone());
                div()
                    .id(n)
                    .role(Role::Tab)
                    .aria_label(choice.name.clone())
                    .aria_selected(on)
                    .tab_index(0)
                    .relative()
                    .flex()
                    .items_center()
                    .gap(pt(if list { 13. } else { 7. }))
                    .h(pt(height))
                    .rounded_full()
                    .map(|face| match style {
                        Style::Glass => face.w(pt(96.)).justify_center(),
                        Style::List => face.w_full().px(pt(side)),
                        Style::Tags => face.px(pt(side)).bg(look::fill()),
                        _ => face.px(pt(side)).justify_center(),
                    })
                    .cursor_pointer()
                    .whitespace_nowrap()
                    .font_weight(FontWeight::SEMIBOLD)
                    .when(small || style == Style::Tags, |face| {
                        face.text_size(pt(14.))
                    })
                    .text_color(color)
                    .hover(|style| style)
                    .focus_visible(ring(cx))
                    .on_key_down(move |event, window, cx| {
                        let to = match event.keystroke.key.as_str() {
                            "enter" | "space" => n,
                            "left" if !list => n.saturating_sub(1),
                            "right" if !list => (n + 1).min(count - 1),
                            "up" if list => n.saturating_sub(1),
                            "down" if list => (n + 1).min(count - 1),
                            _ => return,
                        };
                        cx.stop_propagation();
                        keys(to, window, cx);
                    })
                    .when(!dragged, |face| {
                        face.on_click(move |event, window, cx| {
                            // The keyboard is answered above.
                            if !event.is_keyboard() {
                                clicks(n, window, cx);
                            }
                        })
                    })
                    // Where it is, for the drop: known before anything is painted.
                    .child(
                        canvas(
                            move |bounds, _, cx| {
                                places.update(cx, |drop, _| {
                                    drop.places.truncate(count);
                                    if drop.places.len() <= n {
                                        drop.places.resize(n + 1, bounds);
                                    }
                                    drop.places[n] = bounds;
                                });
                            },
                            |_, (), _, _| {},
                        )
                        .absolute()
                        .inset_0()
                        .size_full(),
                    )
                    .children(choice.icon.map(|which| {
                        icon(which, pt(if list { 21. } else { 18. })).text_color(color)
                    }))
                    .children(choice.flag.map(|code| flag(&code, 20.)))
                    .child(
                        div()
                            .when(list, |name| name.min_w_0().truncate())
                            .child(choice.name),
                    )
                    .children(choice.count.map(|count| div().opacity(0.6).child(count)))
            })
            .collect();

        let (moved, held, lens) = (drop.clone(), drop.clone(), drop);
        let round = move |shape: Bounds<Pixels>| shape.size.height / 2.;
        let below = canvas(
            |_, _, _| {},
            move |group, (), window, cx| {
                let (calm, beat) = (cx.reduce_motion(), window.refresh_interval(cx));
                let (shape, plain, moving) = moved.update(cx, |drop, _| {
                    drop.corner = group.origin.x;
                    for place in &mut drop.places {
                        place.origin -= group.origin;
                    }
                    let moving = chosen.is_some_and(|chosen| drop.advance(chosen, beat, calm));
                    let shape = drop.shape().filter(|_| chosen.is_some());
                    (shape, drop.bubble.plain(), moving)
                });
                if let Some(shape) = shape {
                    let shape = shape + group.origin;
                    let mark = fill(shape, mark.opacity(mark.a * plain));
                    window.paint_quad(mark.corner_radii(round(shape)));
                }
                if moving {
                    window.request_animation_frame();
                }
            },
        );
        // Above the names: they bend in it.
        let above = canvas(
            |_, _, _| {},
            move |group, (), window, cx| {
                let (shape, lift, hold) = {
                    let drop = lens.read(cx);
                    (drop.shape(), drop.bubble.lift(), drop.hold)
                };
                if let Some(shape) = shape.filter(|_| lift > 0. && chosen.is_some()) {
                    paint_glass(
                        shape + group.origin,
                        px(999.),
                        Glass::Drop(lift),
                        window,
                        cx,
                    );
                }
                if hold.is_some() {
                    follow_pointer(lens, picked, window);
                }
            },
        );
        div()
            .id(id)
            .role(Role::TabList)
            .relative()
            .flex()
            .items_center()
            .map(|group| match style {
                Style::Glass => group.p(pt(4.)).child(glass(px(999.), Glass::Bar)),
                Style::Groove => group
                    .p(pt(if small { 3. } else { 4. }))
                    .rounded_full()
                    .bg(look::fill()),
                Style::Tags => group.flex_wrap().gap(pt(6.)),
                Style::List => group.flex_col().w_full(),
                Style::Words => group.gap(pt(2.)),
            })
            .when(dragged, |group| {
                group.on_mouse_down(MouseButton::Left, move |event, window, cx| {
                    let from = event.position.x;
                    held.update(cx, |drop, _| drop.hold = Some(Hold { from, at: None }));
                    window.refresh();
                })
            })
            .child(below.absolute().inset_0().size_full())
            .children(faces)
            .child(above.absolute().inset_0().size_full())
    }
}

/// While the button of the mouse is down, wherever it goes.
fn follow_pointer(drop: Entity<Drop>, picked: Changed<usize>, window: &mut Window) {
    let moving = drop.clone();
    window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
        if phase != DispatchPhase::Capture {
            return;
        }
        moving.update(cx, |drop, _| {
            if let Some(hold) = &mut drop.hold {
                hold.moved(event.position.x);
            }
        });
        window.refresh();
    });
    window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
        if phase != DispatchPhase::Capture || event.button != MouseButton::Left {
            return;
        }
        let choice = drop.update(cx, |drop, _| {
            drop.hold.take()?;
            drop.nearest(event.position.x)
        });
        if let Some(choice) = choice {
            picked(choice, window, cx);
        }
        window.refresh();
    });
}

/// What a switch and a slider keep: their bubble, and the pointer that holds it.
#[derive(Default)]
struct Thumb {
    bubble: Bubble,
    hold: Option<Hold>,
}

/// While the button of the mouse is down: `moved` at each move, `left` at the end. Both are told
/// where the pointer is, `left` also whether it has moved.
fn hold_on(
    thumb: Entity<Thumb>,
    window: &mut Window,
    moved: impl Fn(Pixels, &mut Window, &mut App) + 'static,
    left: impl Fn(Pixels, bool, &mut Window, &mut App) + 'static,
) {
    let moving = thumb.clone();
    window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
        if phase == DispatchPhase::Capture {
            let x = event.position.x;
            let dragged = moving.update(cx, |thumb, _| {
                thumb.hold.as_mut().is_some_and(|hold| {
                    hold.moved(x);
                    hold.at.is_some()
                })
            });
            if dragged {
                moved(x, window, cx);
            }
            window.refresh();
        }
    });
    window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
        if phase == DispatchPhase::Capture
            && event.button == MouseButton::Left
            && let Some(hold) = thumb.update(cx, |thumb, _| thumb.hold.take())
        {
            left(event.position.x, hold.at.is_some(), window, cx);
            window.refresh();
        }
    });
}

/// A thumb over its track: the plain part, then the lens.
fn paint_thumb(
    bubble: &Bubble,
    grown: Size<f32>,
    corner: Point<Pixels>,
    window: &mut Window,
    cx: &App,
) {
    let Some(shape) = bubble.shape(grown) else {
        return;
    };
    let shape = shape + corner;
    let plain = fill(shape, white().opacity(bubble.plain()));
    window.paint_quad(plain.corner_radii(shape.size.height / 2.));
    if bubble.lift() > 0. {
        paint_glass(shape, px(999.), Glass::Drop(bubble.lift()), window, cx);
    }
}

/// On or off. The shape and the growth are those of macOS, a tenth larger.
#[derive(IntoElement)]
pub struct Switch {
    id: ElementId,
    name: SharedString,
    on: bool,
    changed: Changed<bool>,
}

impl Switch {
    /// The name is for those who do not see it.
    pub fn new(
        id: impl Into<ElementId>,
        name: impl Into<SharedString>,
        on: bool,
        changed: impl Fn(bool, &mut Window, &mut App) + 'static,
    ) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            on,
            changed: Rc::new(changed),
        }
    }
}

const SWITCH: Size<f32> = Size {
    width: 58.,
    height: 26.,
};
const SWITCH_THUMB: Size<f32> = Size {
    width: 34.,
    height: 22.,
};
/// From one side to the other.
const SWITCH_WAY: f32 = SWITCH.width - SWITCH_THUMB.width - 4.;
/// 32 × 20 points become 52 × 32.
const SWITCH_FLYING: Size<f32> = Size {
    width: 1.625,
    height: 1.6,
};

impl RenderOnce for Switch {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let Self {
            id,
            name,
            on,
            changed,
        } = self;
        let thumb = window.use_keyed_state(id.clone(), cx, |_, _| Thumb::default());
        let (pressed, keys) = (thumb.clone(), changed.clone());
        let face = canvas(
            |_, _, _| {},
            move |track, (), window, cx| {
                let one = unit(window);
                let middle = track.center().x;
                let (calm, beat) = (cx.reduce_motion(), window.refresh_interval(cx));
                let (moving, held, share) = thumb.update(cx, |thumb, _| {
                    let at = thumb.hold.and_then(|hold| hold.at);
                    let side = at.map_or(on, |at| at >= middle);
                    let left = 2. + if side { SWITCH_WAY } else { 0. };
                    let moving = thumb.bubble.advance(Push {
                        wanted: [left, 2., SWITCH_THUMB.width, SWITCH_THUMB.height]
                            .map(|side| side * one),
                        held: thumb.hold.is_some(),
                        direct: false,
                        notched: false,
                        beat,
                        calm,
                    });
                    let left = thumb.bubble.sides.map_or(left, |[x, ..]| x.position / one);
                    (
                        moving,
                        thumb.hold.is_some(),
                        ((left - 2.) / SWITCH_WAY).clamp(0., 1.),
                    )
                });
                let round = track.size.height / 2.;
                window.paint_quad(fill(track, look::fill_more()).corner_radii(round));
                let accent = look::accent(cx).opacity(share);
                window.paint_quad(fill(track, accent).corner_radii(round));
                paint_thumb(
                    &thumb.read(cx).bubble,
                    SWITCH_FLYING,
                    track.origin,
                    window,
                    cx,
                );
                if held {
                    let left =
                        move |x: Pixels, dragged: bool, window: &mut Window, cx: &mut App| {
                            let now = if dragged { x >= middle } else { !on };
                            if now != on {
                                changed(now, window, cx);
                            }
                        };
                    hold_on(thumb, window, |_, _, _| {}, left);
                }
                if moving {
                    window.request_animation_frame();
                }
            },
        );
        div()
            .id(id)
            .role(Role::Switch)
            .aria_label(name)
            .aria_toggled(if on { Toggled::True } else { Toggled::False })
            .tab_index(0)
            .flex_none()
            .w(pt(SWITCH.width))
            .h(pt(SWITCH.height))
            .rounded_full()
            .cursor_pointer()
            .focus_visible(ring(cx))
            .on_mouse_down(MouseButton::Left, move |event, window, cx| {
                let from = event.position.x;
                pressed.update(cx, |thumb, _| thumb.hold = Some(Hold { from, at: None }));
                window.refresh();
            })
            .on_key_down(move |event, window, cx| {
                if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                    cx.stop_propagation();
                    keys(!on, window, cx);
                }
            })
            .child(face.size_full())
    }
}

/// A value between 0 and 1. As wide as its parent.
#[derive(IntoElement)]
pub struct Slider {
    id: ElementId,
    name: SharedString,
    value: f32,
    /// How many places the thumb stops at.
    steps: Option<usize>,
    color: Option<Hsla>,
    /// The colours of the whole track, instead of one up to the thumb.
    track: Vec<Hsla>,
    /// Nothing is in the middle: the colour goes from there to the thumb.
    middle: bool,
    changed: Changed<f32>,
}

impl Slider {
    /// The name is for those who do not see it. `changed` is told at each move.
    pub fn new(
        id: impl Into<ElementId>,
        name: impl Into<SharedString>,
        value: f32,
        changed: impl Fn(f32, &mut Window, &mut App) + 'static,
    ) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            value: value.clamp(0., 1.),
            steps: None,
            color: None,
            track: Vec::new(),
            middle: false,
            changed: Rc::new(changed),
        }
    }

    /// For what goes both ways: less at the left, more at the right.
    pub fn centered(mut self) -> Self {
        self.middle = true;
        self
    }

    /// Stops only at `count` places: the thumb jumps from one to the next.
    pub fn steps(mut self, count: usize) -> Self {
        self.steps = Some(count).filter(|count| *count > 1);
        self
    }

    pub fn color(mut self, color: Hsla) -> Self {
        self.color = Some(color);
        self
    }

    pub fn track(mut self, colors: Vec<Hsla>) -> Self {
        self.track = colors;
        self
    }
}

const SLIDER_HEIGHT: f32 = 32.;
/// The thumb. Its middle goes from half its width to the same at the other end.
pub const SLIDER_THUMB: Size<f32> = Size {
    width: 26.,
    height: 20.,
};
/// 20 × 16 points become 27 × 22.
const SLIDER_FLYING: Size<f32> = Size {
    width: 1.35,
    height: 1.375,
};

impl RenderOnce for Slider {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let Self {
            id,
            name,
            value,
            steps,
            color,
            track,
            middle,
            changed,
        } = self;
        let thumb = window.use_keyed_state(id.clone(), cx, |_, _| Thumb::default());
        let (pressed, keys) = (thumb.clone(), changed.clone());
        let snap = move |share: f32| match steps {
            Some(count) => (share * (count - 1) as f32).round() / (count - 1) as f32,
            None => share,
        };
        let face = canvas(
            |_, _, _| {},
            move |area, (), window, cx| {
                let one = unit(window);
                let (wide, high) = (SLIDER_THUMB.width * one, SLIDER_THUMB.height * one);
                let start = area.origin.x + px(wide / 2.);
                let way = (f32::from(area.size.width) - wide).max(1.);
                let share = move |x: Pixels| snap((f32::from(x - start) / way).clamp(0., 1.));
                let (calm, beat) = (cx.reduce_motion(), window.refresh_interval(cx));
                let (moving, held, left) = thumb.update(cx, |thumb, _| {
                    // Under the pointer at once, without waiting for the value to come back.
                    let at = thumb.hold.and_then(|hold| hold.at);
                    let left = at.map_or(value, share) * way;
                    let top = (f32::from(area.size.height) - high) / 2.;
                    let moving = thumb.bubble.advance(Push {
                        wanted: [left, top, wide, high],
                        held: thumb.hold.is_some(),
                        direct: at.is_some() && steps.is_none(),
                        notched: steps.is_some(),
                        beat,
                        calm,
                    });
                    let left = thumb.bubble.sides.map_or(left, |[x, ..]| x.position);
                    (moving, thumb.hold.is_some(), left)
                });
                let thick = px(6. * one);
                let line = |from: Pixels, to: Pixels, color: Background| {
                    let top = area.center().y - thick / 2.;
                    let line = Bounds::from_corners(point(from, top), point(to, top + thick));
                    fill(line, color)
                };
                let round = thick / 2.;
                if track.is_empty() {
                    let whole = line(area.left(), area.right(), look::fill_more().into());
                    window.paint_quad(whole.corner_radii(round));
                    let color = color.unwrap_or_else(|| look::accent(cx));
                    // From one end to the other: at 0 nothing is coloured, even behind a thumb of
                    // glass, and at 1 everything is.
                    let done = area.left() + area.size.width * (left / way).clamp(0., 1.);
                    let from = if middle { area.center().x } else { area.left() };
                    let (from, done) = (from.min(done), from.max(done));
                    if done - from > px(0.5) {
                        window.paint_quad(line(from, done, color.into()).corner_radii(round));
                    }
                } else {
                    paint_track(&track, area, &line, round, window);
                }
                // More of them would be a dotted line.
                if let Some(count) = steps.filter(|count| *count <= 13) {
                    let dot = px(4. * one);
                    for n in 0..count {
                        let x = start + px(way * n as f32 / (count - 1) as f32);
                        let place = Bounds::centered_at(point(x, area.center().y), size(dot, dot));
                        window.paint_quad(
                            fill(place, look::ink().opacity(0.5)).corner_radii(dot / 2.),
                        );
                    }
                }
                let origin = area.origin;
                paint_thumb(&thumb.read(cx).bubble, SLIDER_FLYING, origin, window, cx);
                if held {
                    let last = changed.clone();
                    hold_on(
                        thumb,
                        window,
                        move |x, window, cx| changed(share(x), window, cx),
                        move |x, _, window, cx| last(share(x), window, cx),
                    );
                }
                if moving {
                    window.request_animation_frame();
                }
            },
        );
        let step = steps.map_or(0.05, |count| 1. / (count - 1) as f32);
        div()
            .id(id)
            .role(Role::Slider)
            .aria_label(name)
            .aria_numeric_value(f64::from(value))
            .aria_min_numeric_value(0.)
            .aria_max_numeric_value(1.)
            .tab_index(0)
            .w_full()
            .h(pt(SLIDER_HEIGHT))
            .rounded_full()
            .cursor_pointer()
            .focus_visible(ring(cx))
            .on_mouse_down(MouseButton::Left, move |event, window, cx| {
                // Not the page under it, nor the window.
                cx.stop_propagation();
                let from = event.position.x;
                pressed.update(cx, |thumb, _| thumb.hold = Some(Hold { from, at: None }));
                window.refresh();
            })
            .on_key_down(move |event, window, cx| {
                let to = match event.keystroke.key.as_str() {
                    "left" | "down" => value - step,
                    "right" | "up" => value + step,
                    "home" => 0.,
                    "end" => 1.,
                    _ => return,
                };
                cx.stop_propagation();
                keys(snap(to.clamp(0., 1.)), window, cx);
            })
            .child(face.size_full())
    }
}

/// Several colours one after the other: GPUI mixes two at a time.
fn paint_track(
    colors: &[Hsla],
    area: Bounds<Pixels>,
    line: &impl Fn(Pixels, Pixels, Background) -> PaintQuad,
    round: Pixels,
    window: &mut Window,
) {
    let parts = colors.len().saturating_sub(1).max(1);
    for (n, pair) in colors.windows(2).enumerate() {
        let at = |n: usize| area.left() + area.size.width * (n as f32 / parts as f32);
        let mixed = linear_gradient(
            90.,
            linear_color_stop(pair[0], 0.),
            linear_color_stop(pair[1], 1.),
        );
        let mut corners = Corners::default();
        if n == 0 {
            (corners.top_left, corners.bottom_left) = (round, round);
        }
        if n + 1 == parts {
            (corners.top_right, corners.bottom_right) = (round, round);
        }
        // One pixel over the next one: no gap shows between them.
        let end = if n + 1 == parts {
            at(n + 1)
        } else {
            at(n + 1) + px(1.)
        };
        window.paint_quad(line(at(n), end, mixed).corner_radii(corners));
    }
}

/// How much larger than drawn everything is in this window.
fn unit(window: &Window) -> f32 {
    f32::from(pts(1., window))
}

fn blend(from: Hsla, to: Hsla, share: f32) -> Hsla {
    let (from, to) = (Rgba::from(from), Rgba::from(to));
    let mix = |a: f32, b: f32| a + (b - a) * share;
    Rgba {
        r: mix(from.r, to.r),
        g: mix(from.g, to.g),
        b: mix(from.b, to.b),
        a: mix(from.a, to.a),
    }
    .into()
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::{Bubble, Drop, FLYING, Hold, Push};
    use gpui_kit::{Bounds, point, px, size};

    /// 120 pictures a second.
    const BEAT: Option<Duration> = Some(Duration::from_micros(8333));

    fn group() -> Drop {
        let place = |x: f32| Bounds::new(point(px(x), px(4.)), size(px(96.), px(36.)));
        Drop {
            places: vec![place(4.), place(100.)],
            ..Drop::default()
        }
    }

    #[test]
    fn the_drop_flies_stretches_and_lands_exactly() {
        let mut drop = group();
        assert!(
            !drop.advance(0, BEAT, false),
            "the first place is taken at once"
        );
        let (mut highest, mut longest, mut shortest) = (0f32, 0f32, f32::MAX);
        let mut pictures = 0;
        while drop.advance(1, BEAT, false) {
            highest = highest.max(drop.bubble.lift());
            longest = longest.max(drop.bubble.pull[0].position);
            shortest = shortest.min(drop.bubble.pull[0].position);
            pictures += 1;
            assert!(pictures < 240, "never lands");
        }
        assert!(highest > 0.6, "it leaves the ground: {highest}");
        assert!(longest > 0.15, "it stretches: {longest}");
        assert!(shortest < -0.01, "it gives way when it lands: {shortest}");
        assert_eq!(drop.shape(), Some(drop.places[1]));
        assert_eq!((drop.under(0), drop.under(1)), (0., 1.));
    }

    #[test]
    fn without_motion_it_is_there_at_once() {
        let mut drop = group();
        drop.advance(0, BEAT, true);
        assert!(!drop.advance(1, BEAT, true));
        assert_eq!(drop.shape(), Some(drop.places[1]));
    }

    #[test]
    fn a_dragged_drop_stays_in_its_group() {
        let mut drop = group();
        drop.advance(0, BEAT, false);
        drop.hold = Some(Hold {
            from: px(50.),
            at: Some(px(5000.)),
        });
        for _ in 0..300 {
            drop.advance(0, BEAT, false);
        }
        let left = drop.bubble.sides.map_or(0., |[x, ..]| x.position);
        assert!((left - 100.).abs() < 0.5, "{left}");
        assert_eq!(drop.nearest(px(180.)), Some(1));
        assert_eq!(drop.nearest(px(20.)), Some(0));
    }

    /// Held without moving, the lens stays up and the screen rests.
    #[test]
    fn a_held_bubble_stops_asking_for_pictures() {
        let mut bubble = Bubble::default();
        let mut push = || {
            bubble.advance(Push {
                wanted: [2., 2., 34., 22.],
                held: true,
                direct: false,
                notched: false,
                beat: BEAT,
                calm: false,
            })
        };
        push();
        let pictures = (0..240).take_while(|_| push()).count();
        assert!((10..180).contains(&pictures), "{pictures}");
        assert!(bubble.lift() > 0.99);
        let up = bubble.shape(FLYING).map(|shape| shape.size.width);
        assert!(up.is_some_and(|width| width > px(37.9)));
    }
}
