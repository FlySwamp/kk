#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod cards;
mod disks;
mod engine;
mod first;
mod glass;
mod icons;
mod look;
mod pages;
mod pictures;
mod player;
mod prefs;
mod shell;
mod ui;
mod update;
mod versions;
mod words;

use gpui_kit::component::{Theme, ThemeConfig, ThemeMode, ThemeRegistry};
use gpui_kit::*;
use windows::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};

use crate::engine::Engine;
use crate::shell::{Shell, Trouble};

/// How long things take, for the tests: milliseconds since the program started.
pub fn mark(what: &str) {
    if cfg!(feature = "driver") {
        static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
        let start = START.get_or_init(std::time::Instant::now);
        eprintln!("@{} {what}", start.elapsed().as_millis());
    }
}

/// Both fonts are named, or the components look for the best one: Windows then reads all its fonts
/// again, which was a third of the whole start.
fn with_fonts(config: &ThemeConfig) -> std::rc::Rc<ThemeConfig> {
    let mut config = config.clone();
    config.font_family = Some("Segoe UI".into());
    config.mono_font_family = Some("Segoe UI".into());
    std::rc::Rc::new(config)
}

fn main() {
    mark("start");
    let engine = Engine::start();
    mark("engine");
    let running = engine.as_ref().ok().cloned();
    let app = application().with_assets(icons::Assets);
    mark("platform");
    app.run(move |cx| {
        mark("running");
        let mut first = Theme::default();
        first.light_theme = with_fonts(&ThemeConfig::default());
        cx.set_global(first);
        gpui_kit::init(cx);
        let dark = with_fonts(ThemeRegistry::global(cx).default_dark_theme());
        Theme::global_mut(cx).dark_theme = dark;
        mark("kit");
        Theme::change(ThemeMode::Dark, None, cx);
        // The pages paint their own background: the player has none, the video is under it.
        Theme::global_mut(cx).tokens.background = transparent_black().into();
        mark("components");
        // A script that drives the window does not need to show it.
        let hidden = ["GPUI_KIT_DRIVER", "KK_CLOAK"];
        let shown = !hidden.iter().any(|name| std::env::var_os(name).is_some());
        let options = WindowOptions {
            titlebar: Some(TitlebarOptions {
                title: Some("KK".into()),
                // The buttons of the window are ours, in glass.
                appears_transparent: true,
                ..Default::default()
            }),
            window_background: WindowBackgroundAppearance::Transparent,
            window_bounds: Some(WindowBounds::centered(None, size(px(1440.), px(900.)), cx)),
            window_min_size: Some(size(px(720.), px(480.))),
            show: shown,
            focus: shown,
            ..Default::default()
        };
        cx.on_window_closed(|cx, _| cx.quit()).detach();
        match engine {
            Ok(engine) => {
                engine::init(engine, cx);
                prefs::init(cx);
                first::init(cx);
                pictures::init(cx);
                look::init(cx);
                shell::init(cx);
                pages::start_sport(cx);
                update::init(cx);
                mark("ready");
                let shell = |window: &mut Window, cx: &mut App| cx.new(|cx| Shell::new(window, cx));
                gpui_kit::open_window(options, cx, shell).detach();
            }
            Err(error) => {
                let trouble = |_: &mut Window, cx: &mut App| cx.new(|_| Trouble(error));
                gpui_kit::open_window(options, cx, trouble).detach();
            }
        }
    });
    if let Some(engine) = running {
        mark("closing");
        engine.finish();
        mark("closed");
    }
    player::settle();
    update::open_next();
    // Everything is written. A usual exit waits for the libraries of the video, up to five seconds.
    // SAFETY: ends this program, nothing runs after it.
    let _ = unsafe { TerminateProcess(GetCurrentProcess(), 0) };
}
