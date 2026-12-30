//! The small window: the picture alone, in a corner of the screen, above the others.

use std::cell::Cell;
use std::rc::Rc;

use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GWL_STYLE, GetWindowLongPtrW, GetWindowRect, HWND_NOTOPMOST, HWND_TOPMOST, SWP_FRAMECHANGED,
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SetWindowLongPtrW, SetWindowPos,
    WS_CAPTION, WS_MINIMIZEBOX, WS_POPUP, WS_THICKFRAME,
};

use super::Player;
use super::video::handle;
use super::view::stop;
use crate::icons::Icon;
use crate::ui::{self, pt};
use crate::words;

const WIDTH: f64 = 480.;
/// Between the small window and the edges of the screen.
const MARGIN: f64 = 16.;

struct Before {
    window: HWND,
    style: isize,
    place: RECT,
}

#[derive(Default)]
pub(super) struct Mini {
    on: bool,
    /// What the window was.
    before: Rc<Cell<Option<Before>>>,
}

/// `[x, y, width, height]` at the bottom right of what the taskbar leaves free, in pixels of the
/// screen.
fn corner(free: RECT, ratio: f64, scale: f64) -> [i32; 4] {
    let pixels = |length: f64| (length * scale).round() as i32;
    // Never higher than wide: the video of a phone has black sides instead.
    let (width, height) = (pixels(WIDTH), pixels(WIDTH / ratio.max(1.)));
    let margin = pixels(MARGIN);
    [
        free.right - margin - width,
        free.bottom - margin - height,
        width,
        height,
    ]
}

fn shrink(window: HWND, ratio: f64, scale: f64) -> Option<Before> {
    let mut place = RECT::default();
    let mut screen = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    let mut flags = SWP_NOACTIVATE | SWP_FRAMECHANGED;
    if cfg!(feature = "driver") {
        // A test stays out of the screen, and never above the work of the user.
        flags |= SWP_NOMOVE | SWP_NOZORDER;
    }
    // SAFETY: our own window, and places of the right types to write in.
    unsafe {
        GetWindowRect(window, &mut place).ok()?;
        let monitor = MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST);
        GetMonitorInfoW(monitor, &mut screen).ok().ok()?;
        let style = GetWindowLongPtrW(window, GWL_STYLE);
        // Windows lets a popup be smaller than the least size of KK. The mark of a maximized window
        // stays: the size it goes back to later is not forgotten.
        let frame = (WS_CAPTION | WS_THICKFRAME | WS_MINIMIZEBOX).0 as isize;
        SetWindowLongPtrW(window, GWL_STYLE, style & !frame | WS_POPUP.0 as isize);
        let [x, y, width, height] = corner(screen.rcWork, ratio, scale);
        let _ = SetWindowPos(window, Some(HWND_TOPMOST), x, y, width, height, flags);
        Some(Before {
            window,
            style,
            place,
        })
    }
}

fn give_back(before: Before, on_top: bool) {
    let RECT {
        left,
        top,
        right,
        bottom,
    } = before.place;
    let above = if on_top { HWND_TOPMOST } else { HWND_NOTOPMOST };
    let flags = SWP_NOACTIVATE | SWP_FRAMECHANGED;
    // SAFETY: our own window.
    unsafe {
        SetWindowLongPtrW(before.window, GWL_STYLE, before.style);
        // Twice: the first time on a screen with another scale, GPUI changes the size.
        for _ in 0..2 {
            let (width, height) = (right - left, bottom - top);
            let _ = SetWindowPos(before.window, Some(above), left, top, width, height, flags);
        }
    }
}

// The window changes in a task, never at once: Windows tells GPUI right away, which cannot hear it
// while it is calling us. Full screen does the same, so both keep their order.
impl Player {
    pub(super) fn is_mini(&self) -> bool {
        self.mini.on
    }

    pub(super) fn toggle_mini(&mut self, window: &Window, cx: &mut Context<Self>) {
        if self.mini.on {
            return self.leave_mini(cx);
        }
        let Some(window_handle) = handle(window) else {
            return;
        };
        self.mini.on = true;
        self.panel = None;
        let before = self.mini.before.clone();
        let (ratio, scale) = (self.ratio, f64::from(window.scale_factor()));
        cx.spawn(async move |_, _| before.set(shrink(window_handle, ratio, scale)))
            .detach();
        self.wake(cx);
        cx.notify();
    }

    /// The window as it was. Nothing when it is not small.
    pub(super) fn leave_mini(&mut self, cx: &mut Context<Self>) {
        if !std::mem::take(&mut self.mini.on) {
            return;
        }
        let (before, on_top) = (self.mini.before.clone(), self.on_top);
        cx.spawn(async move |_, _| {
            if let Some(before) = before.take() {
                give_back(before, on_top);
            }
        })
        .detach();
        self.wake(cx);
        cx.notify();
    }

    /// The small window follows the mouse, which went this far from where it took it.
    pub(super) fn move_mini(&self, by: Point<Pixels>, window: &Window, cx: &mut Context<Self>) {
        let Some(window_handle) = handle(window) else {
            return;
        };
        let mut place = RECT::default();
        // SAFETY: our own window, and a place to write in.
        if unsafe { GetWindowRect(window_handle, &mut place) }.is_err() {
            return;
        }
        let pixels = |length: Pixels| (f32::from(length) * window.scale_factor()).round() as i32;
        let (x, y) = (place.left + pixels(by.x), place.top + pixels(by.y));
        cx.spawn(async move |_, _| {
            let flags = SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE;
            // SAFETY: our own window.
            let _ = unsafe { SetWindowPos(window_handle, None, x, y, 0, 0, flags) };
        })
        .detach();
    }

    /// All that the small window shows over the picture, while the mouse is there.
    pub(super) fn mini_controls(&self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let live = self.wanted.live;
        let wanted = if self.shows_controls() { 1. } else { 0. };
        let shown = ui::eased("mini-shown", 0., wanted, 0.25, window, cx).clamp(0., 1.);
        let note = self.note.as_ref().map(|note| {
            div()
                .absolute()
                .top(pt(12.))
                .left(pt(12.))
                .right(pt(64.))
                .text_size(pt(14.))
                .font_weight(FontWeight::SEMIBOLD)
                .child(note.text.clone())
        });
        let shade = ui::veil(0., (black().opacity(0.8), 0.), (black().opacity(0.), 0.7));
        let bar = div()
            .absolute()
            .bottom(pt(10.))
            .left(pt(16.))
            .right(pt(16.))
            .on_mouse_down(MouseButton::Left, stop)
            .when(!live, |bar| bar.child(self.timeline(window, cx)))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(pt(8.))
                    .child(self.pause_button(window, cx).size(pt(40.)))
                    .when(live, |line| line.child(self.live_button(cx)))
                    .when(!live, |line| {
                        line.child(
                            ui::faint(words::clock(self.position))
                                .text_size(pt(14.))
                                .font_weight(FontWeight::SEMIBOLD),
                        )
                    })
                    .child(div().flex_1())
                    .child(
                        ui::round("leave-mini", Icon::FullScreen, "Large window", window, cx)
                            .size(pt(40.))
                            .on_click(cx.listener(|this, _, _, cx| this.leave_mini(cx))),
                    ),
            );
        let close = div()
            .absolute()
            .top(pt(10.))
            .right(pt(12.))
            .on_mouse_down(MouseButton::Left, stop)
            .child(
                ui::round("close-mini", Icon::Close, "Close", window, cx)
                    .size(pt(36.))
                    .on_click(cx.listener(|this, _, window, cx| this.close(window, cx))),
            );
        div()
            .absolute()
            .inset_0()
            .when(shown > 0.01, |small| {
                small.child(
                    div()
                        .absolute()
                        .inset_0()
                        .opacity(shown)
                        .child(shade)
                        .child(bar)
                        .child(close),
                )
            })
            .children(note)
    }
}

#[cfg(test)]
mod tests {
    // The interface library has a `test` of its own.
    use core::prelude::v1::test;

    use super::*;

    #[test]
    fn the_small_window_sits_in_the_corner() {
        let free = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1040,
        };
        assert_eq!(corner(free, 16. / 9., 1.), [1424, 754, 480, 270]);
        // A second screen on the left, where everything is drawn 1.5 times bigger.
        let left = RECT {
            left: -2560,
            top: -200,
            right: 0,
            bottom: 1240,
        };
        assert_eq!(corner(left, 2., 1.5), [-744, 856, 720, 360]);
        // The video of a phone.
        assert_eq!(corner(free, 9. / 16., 1.), [1424, 544, 480, 480]);
    }
}
