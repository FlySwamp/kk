//! The left button on the picture. Short, it is a click. Held, the video plays faster. Moved in the
//! small window, the window follows.

use std::time::Duration;

use gpui_kit::*;

use super::{Phase, Player};
use crate::glass::{Glass, glass};
use crate::icons::{Icon, icon};
use crate::prefs::{self, prefs};
use crate::ui::{self, pt};

/// Longer than a click.
const HELD: Duration = Duration::from_millis(400);
/// A hand that only clicks moves less than this, in pixels.
const STILL: f64 = 4.;

pub(super) struct Press {
    /// Where the button went down, until it comes up.
    from: Option<Point<Pixels>>,
    /// It did something already: its end is not a click.
    pub(super) used: bool,
    /// The speed to go back to, while the video plays faster.
    before: Option<f64>,
    holding: Task<()>,
}

impl Default for Press {
    fn default() -> Self {
        Self {
            from: None,
            used: false,
            before: None,
            holding: Task::ready(()),
        }
    }
}

impl Player {
    pub(super) fn press(&mut self, event: &MouseDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.release(cx);
        self.press.from = Some(event.position);
        self.press.used = false;
        // `off` is not a number.
        let Ok(faster) = prefs(cx).word(prefs::HOLD_SPEED).parse::<f64>() else {
            return;
        };
        self.press.holding = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(HELD).await;
            let _ = this.update(cx, |this, cx| {
                let playing = matches!(this.phase, Phase::Playing) && !this.paused;
                if playing && !this.wanted.live {
                    this.press.used = true;
                    this.press.before = Some(this.speed);
                    this.set_speed(faster);
                    cx.notify();
                }
            });
        });
    }

    fn release(&mut self, cx: &mut Context<Self>) {
        self.press.from = None;
        self.press.holding = Task::ready(());
        if let Some(before) = self.press.before.take() {
            self.set_speed(before);
            cx.notify();
        }
    }

    fn pull(&mut self, event: &MouseMoveEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(from) = self.press.from else { return };
        if event.pressed_button != Some(MouseButton::Left) {
            // It came up where we could not hear it.
            return self.release(cx);
        }
        let by = event.position - from;
        let moves = self.press.used || by.magnitude() > STILL;
        if self.is_mini() && moves && self.press.before.is_none() {
            self.press.used = true;
            self.press.holding = Task::ready(());
            self.move_mini(by, window, cx);
        }
    }

    /// Hears the button that was pressed on the picture until it comes up, even out of the window.
    pub(super) fn held_mouse(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let player = cx.entity();
        let listen = move |_: Bounds<Pixels>, (), window: &mut Window, _: &mut App| {
            let pull = window.listener_for(&player, Self::pull);
            let up = window.listener_for(&player, |this, _: &MouseUpEvent, _, cx| this.release(cx));
            window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                if phase.capture() {
                    pull(event, window, cx);
                }
            });
            window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
                if phase.capture() {
                    up(event, window, cx);
                }
            });
        };
        canvas(|_, _, _| {}, listen).absolute()
    }

    /// Says that the video plays faster.
    pub(super) fn faster(&self, window: &mut Window, cx: &mut Context<Self>) -> Option<Div> {
        self.press.before?;
        let badge = div()
            .relative()
            .h(pt(40.))
            .px(pt(18.))
            .flex()
            .items_center()
            .gap(pt(8.))
            .font_weight(FontWeight::BOLD)
            .child(glass(px(999.), Glass::Bar))
            .child(format!("{}×", prefs(cx).word(prefs::HOLD_SPEED)))
            .child(icon(Icon::Next, pt(16.)));
        let shown = ui::eased("faster", 0., 1., 0.25, window, cx).clamp(0., 1.);
        let line = div().absolute().top(pt(28.)).left_0().w_full();
        Some(line.flex().justify_center().opacity(shown).child(badge))
    }
}
