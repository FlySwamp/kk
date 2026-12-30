//! The bar of the time: what was played, what is there already, the parts to skip, and a small
//! picture of the place the mouse points at.

use std::cell::Cell;

use film_core::playback::next::ToSkip;
use film_core::services::skip::SegmentKind;
use gpui_kit::*;

use super::Player;
use crate::look;
use crate::ui::{self, pt, pts};
use crate::words;

/// The small picture fits in this, in points.
const GLIMPSE: Size<f32> = Size {
    width: 224.,
    height: 168.,
};
/// The area that hears the mouse is higher than the line.
const HEIGHT: f32 = 28.;

/// Where the bar is, and where the user holds it.
#[derive(Default)]
pub(super) struct Scrub {
    bounds: Cell<Bounds<Pixels>>,
    held: Cell<Option<f32>>,
    over: Cell<Option<f32>>,
}

impl Scrub {
    /// The top of the line, once it was drawn.
    pub(super) fn top(&self) -> Pixels {
        self.bounds.get().center().y
    }

    fn at(&self, mouse: Point<Pixels>) -> f32 {
        let bounds = self.bounds.get();
        if bounds.size.width <= px(0.) {
            return 0.;
        }
        ((mouse.x - bounds.origin.x) / bounds.size.width).clamp(0., 1.)
    }
}

pub(super) fn segment_name(part: &ToSkip) -> &'static str {
    match part.segment.kind {
        SegmentKind::Recap => "Recap",
        SegmentKind::Intro => "Intro",
        SegmentKind::Credits | SegmentKind::AfterCredits => "Credits",
    }
}

impl Player {
    pub(super) fn timeline(&self, window: &mut Window, cx: &mut Context<Self>) -> Stateful<Div> {
        let length = self.duration.max(1) as f32;
        let part_of = |ms: u64| (ms as f32 / length).clamp(0., 1.);
        let scrub = self.timeline.clone();
        let pointed = scrub.held.get().or(scrub.over.get());
        let at = scrub.held.get().unwrap_or_else(|| part_of(self.position));
        let wanted = if pointed.is_some() { 1. } else { 0. };
        let thick = 6. + 4. * ui::eased("timeline-thick", 0., wanted, 0.25, window, cx);
        let line = |from: f32, to: f32| {
            div()
                .absolute()
                .top(pt((HEIGHT - thick) / 2.))
                .left(relative(from))
                .w(relative((to - from).max(0.)))
                .h(pt(thick))
                .rounded_full()
        };
        let parts = self.segments.iter().map(|part| {
            let (start, end) = (part_of(part.segment.start_ms), part_of(part.segment.end_ms));
            line(start, end).bg(white().opacity(0.3))
        });
        let place = scrub.clone();
        let (down, moved, left) = (scrub.clone(), scrub.clone(), scrub.clone());
        div()
            .id("timeline")
            .role(Role::Slider)
            .aria_label("Time")
            .relative()
            .w_full()
            .h(pt(HEIGHT))
            .cursor_pointer()
            .child(
                canvas(
                    move |bounds, _, _| place.bounds.set(bounds),
                    |_, (), _, _| {},
                )
                .absolute()
                .size_full(),
            )
            .child(line(0., 1.).bg(white().opacity(0.24)))
            .child(line(0., part_of(self.ahead.max(self.position))).bg(white().opacity(0.24)))
            .children(parts)
            .child(line(0., at).bg(look::ink()))
            .children(pointed.map(|at| self.glimpse(at, window)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |_, event: &MouseDownEvent, _, cx| {
                    down.held.set(Some(down.at(event.position)));
                    cx.stop_propagation();
                    cx.notify();
                }),
            )
            .on_mouse_move(cx.listener(move |this, event: &MouseMoveEvent, _, cx| {
                let at = moved.at(event.position);
                if moved.held.get().is_some() {
                    moved.held.set(Some(at));
                }
                moved.over.set(Some(at));
                this.look_at((at * this.duration as f32) as u64, cx);
                cx.notify();
            }))
            .on_hover(cx.listener(move |_, inside: &bool, _, cx| {
                if !inside {
                    left.over.set(None);
                    cx.notify();
                }
            }))
    }

    /// The picture and the time of a place, above the bar.
    fn glimpse(&self, at: f32, window: &Window) -> Div {
        let ms = (at * self.duration as f32) as u64;
        let mut parts = self.segments.iter();
        let part = parts.find(|part| (part.segment.start_ms..part.segment.end_ms).contains(&ms));
        let time = match part {
            Some(part) => format!("{} · {}", segment_name(part), words::clock(ms)),
            None => words::clock(ms),
        };
        let one = f32::from(pts(1., window));
        let width = f32::from(self.timeline.bounds.get().size.width) / one;
        // Around the mouse, and never further than the ends of the bar.
        let left = |wide: f32| (at * width - wide / 2.).min(width - wide).max(0.);
        let picture = self.scout.as_ref().and_then(|scout| scout.picture(ms));
        let picture = picture.map(|picture| {
            let shape = picture.size(0).map(|side| side.0 as f32);
            let scale = (GLIMPSE.width / shape.width).min(GLIMPSE.height / shape.height);
            let (wide, high) = (shape.width * scale, shape.height * scale);
            div()
                .absolute()
                .bottom(pt(6.))
                .left(pt(left(wide)))
                .w(pt(wide))
                .h(pt(high))
                .rounded(pt(12.))
                // It is often a picture of the same scene as behind.
                .shadow_lg()
                .child(ui::cover(picture, pts(12., window)))
                .child(
                    div()
                        .absolute()
                        .inset_0()
                        .rounded(pt(12.))
                        .border_1()
                        .border_color(white().opacity(0.4)),
                )
        });
        const WORDS: f32 = 180.;
        let above = if picture.is_some() { 14. } else { 8. };
        let time = div()
            .absolute()
            .bottom(pt(above))
            .left(pt(left(WORDS)))
            .w(pt(WORDS))
            .flex()
            .justify_center()
            .child(
                div()
                    .h(pt(24.))
                    .px(pt(10.))
                    .flex()
                    .items_center()
                    .rounded_full()
                    .bg(black().opacity(0.66))
                    .text_size(pt(14.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .whitespace_nowrap()
                    .child(time),
            );
        div()
            .absolute()
            .bottom(pt(HEIGHT))
            .left_0()
            .w_full()
            .children(picture)
            .child(time)
    }

    pub(super) fn let_go(&mut self, cx: &mut Context<Self>) {
        if let Some(held) = self.timeline.held.take() {
            self.jump_near((held * self.duration as f32) as u64, cx);
        }
    }
}
