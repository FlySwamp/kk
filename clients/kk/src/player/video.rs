//! The picture: mpv draws it by itself, and Windows shows it under the interface. Nothing here waits
//! for mpv on the thread of the interface.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::{Arc, Mutex, PoisonError, mpsc};
use std::time::Duration;

use film_core::error::{Code, Error, Result};
use gpui_kit::*;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use tokio::sync::oneshot;
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Dxgi::IDXGISwapChain;
use windows::core::Interface;

use super::mpv::{Event, Mpv};
use crate::ui::pts;

/// Where the pictures are: the address of an `IDXGISwapChain`.
const PICTURES: &str = "display-swapchain";
/// The light of the film around it: how soft, and how strong.
const LIGHT_BLUR: f32 = 48.;
const LIGHT: f32 = 0.6;
/// The window may still show the last picture for a moment.
const LAST_LOOK: Duration = Duration::from_secs(1);

/// What the interface wants to know at each change.
const OBSERVED: [&str; 16] = [
    PICTURES,
    "time-pos",
    "duration",
    "pause",
    "paused-for-cache",
    "demuxer-cache-time",
    "volume",
    "mute",
    "track-list",
    "chapter-list",
    "eof-reached",
    "sub-delay",
    "audio-delay",
    "video-params/gamma",
    "video-params/h",
    "video-params/aspect",
];

enum Order {
    Command(Vec<String>),
    Set(String, String),
    Read(Vec<&'static str>, oneshot::Sender<Vec<Option<String>>>),
}

/// The pictures of mpv, one after the other.
struct Pictures(IDXGISwapChain);
// SAFETY: a swap chain is counted and called from any thread, says DXGI.
unsafe impl Send for Pictures {}

type Shared = Arc<Mutex<Option<Pictures>>>;

pub struct Video {
    orders: mpsc::Sender<Order>,
    pictures: Shared,
    /// In pixels.
    size: Rc<Cell<[i32; 2]>>,
}

/// Holds the pictures at this address, so that they stay as long as the window shows them.
fn hold(address: &str) -> Option<Pictures> {
    let address = address.parse::<isize>().ok().filter(|place| *place != 0)?;
    let address = address as *mut std::ffi::c_void;
    // SAFETY: mpv says it when it has just made them, and lets them go long after.
    let pictures = unsafe { IDXGISwapChain::from_raw_borrowed(&address) };
    pictures.cloned().map(Pictures)
}

fn broken(what: impl Into<String>) -> Error {
    Error::new(Code::Internal, what)
}

pub fn handle(window: &Window) -> Option<HWND> {
    match HasWindowHandle::window_handle(window).ok()?.as_raw() {
        RawWindowHandle::Win32(handle) => Some(HWND(handle.hwnd.get() as _)),
        _ => None,
    }
}

impl Video {
    pub fn open(
        options: &[(&str, &str)],
        window: &Window,
        cx: &App,
    ) -> Result<(Self, UnboundedReceiver<Event>)> {
        let room = window.viewport_size().scale(window.scale_factor());
        let size = [room.width, room.height].map(|side| (side.0.round() as i32).max(1));
        let beat = window
            .refresh_interval(cx)
            .unwrap_or(Duration::from_millis(16));
        let options: Vec<_> = [
            ("d3d11-output-mode", "composition".to_owned()),
            ("d3d11-composition-size", format!("{}x{}", size[0], size[1])),
            // Without a window of its own, mpv cannot ask the screen.
            (
                "display-fps-override",
                format!("{:.3}", 1. / beat.as_secs_f64()),
            ),
        ]
        .into_iter()
        .chain(
            options
                .iter()
                .map(|(name, value)| (*name, (*value).to_owned())),
        )
        .collect();
        let options: Vec<_> = options
            .iter()
            .map(|(name, value)| (*name, &**value))
            .collect();
        let (events, received) = unbounded_channel();
        let pictures = Shared::default();
        let new = pictures.clone();
        let mpv = Mpv::open(&options, &OBSERVED, move |event| {
            if let Event::Property(name, value) = &event
                && name == PICTURES
            {
                let found = value.as_deref().and_then(hold);
                *new.lock().unwrap_or_else(PoisonError::into_inner) = found;
            }
            // The player may be closed already.
            let _ = events.send(event);
        });
        let mpv = mpv.map_err(broken)?;
        let (orders, waiting) = mpsc::channel();
        let worker = mpv;
        std::thread::spawn(move || {
            for order in waiting {
                // A property that this video does not have, a file already gone: nothing to do.
                let _ = match order {
                    Order::Command(words) => {
                        let words: Vec<&str> = words.iter().map(String::as_str).collect();
                        worker.command(&words)
                    }
                    Order::Set(name, value) => worker.set(&name, &value),
                    Order::Read(names, answer) => {
                        let _ = answer.send(names.iter().map(|name| worker.get(name)).collect());
                        Ok(())
                    }
                };
            }
            worker.close();
        });
        let video = Self {
            orders,
            pictures,
            size: Rc::new(Cell::new(size)),
        };
        Ok((video, received))
    }

    pub fn command(&self, words: &[&str]) {
        let words = words.iter().map(|&word| word.to_owned()).collect();
        let _ = self.orders.send(Order::Command(words));
    }

    pub fn set(&self, name: &str, value: impl ToString) {
        let _ = self
            .orders
            .send(Order::Set(name.to_owned(), value.to_string()));
    }

    /// Reads properties, away from the interface and never after mpv is closed.
    pub fn read(&self, names: Vec<&'static str>) -> oneshot::Receiver<Vec<Option<String>>> {
        let (answer, answered) = oneshot::channel();
        let _ = self.orders.send(Order::Read(names, answer));
        answered
    }

    /// The picture at this place of the window, and its light around it. It must be painted before
    /// any glass above it.
    pub fn layer(&self, place: Bounds<Pixels>, light: bool) -> impl IntoElement + use<> {
        let (pictures, size, orders) = (
            self.pictures.clone(),
            self.size.clone(),
            self.orders.clone(),
        );
        canvas(
            |_, _, _| {},
            move |_, (), window, _| {
                let scale = window.scale_factor();
                let pixels = |length: Pixels| ((f32::from(length) * scale).round() as i32).max(1);
                let new = [pixels(place.size.width), pixels(place.size.height)];
                if size.replace(new) != new {
                    let new = format!("{}x{}", new[0], new[1]);
                    let _ = orders.send(Order::Set("d3d11-composition-size".to_owned(), new));
                }
                let whole = Bounds::new(Point::default(), window.viewport_size());
                let pictures = pictures.lock().unwrap_or_else(PoisonError::into_inner);
                let Some(Pictures(pictures)) = &*pictures else {
                    // Nothing else is under this window: what is behind it would be seen.
                    return window.paint_quad(fill(whole, black()));
                };
                window.paint_underlay(pictures.as_raw() as usize, place);
                let empty = whole.size - place.size;
                if empty.width.max(empty.height) <= px(0.) {
                    return;
                }
                if light {
                    window.light_underlay(pts(LIGHT_BLUR, window), 1.);
                }
                // The light is made softer from above: seen through, it would show the desktop.
                let dark = black().opacity(if light { 1. - LIGHT } else { 1. });
                let (from, to) = (place.origin, place.bottom_right());
                let end = whole.bottom_right();
                for (a, b) in [
                    (whole.origin, point(end.x, from.y)),
                    (point(px(0.), to.y), end),
                    (point(px(0.), from.y), point(from.x, to.y)),
                    (point(to.x, from.y), point(end.x, to.y)),
                ] {
                    if a.x < b.x && a.y < b.y {
                        window.paint_quad(fill(Bounds::from_corners(a, b), dark));
                    }
                }
            },
        )
        .absolute()
        .size_full()
    }
}

impl Drop for Video {
    fn drop(&mut self) {
        let last = self
            .pictures
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        std::thread::spawn(move || {
            std::thread::sleep(LAST_LOOK);
            drop(last);
        });
        // The worker closes mpv when `orders` is dropped, just after this.
    }
}
