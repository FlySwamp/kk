//! The colours and the shapes of KK: from the settings, and from the picture on screen. A page never
//! writes a colour itself.

use std::borrow::Cow;
use std::time::Duration;

use gpui_kit::*;

use crate::pictures::Tones;
use crate::prefs::{self, prefs};

/// The size everything is drawn for: 1440 × 900.
const DESIGN: Size<f32> = Size {
    width: 1440.,
    height: 900.,
};
const SMALLEST: f32 = 0.86;
const LARGEST: f32 = 2.2;

/// The colour of the page follows the picture on screen, slowly.
struct Ambient {
    wanted: Option<Tones>,
    /// Red, green, blue.
    now: [SpringState; 3],
    clock: crate::glass::Clock,
}
impl Global for Ambient {}

const FLOOR: Rgba = Rgba {
    r: 0.031,
    g: 0.035,
    b: 0.043,
    a: 1.,
};

pub fn init(cx: &mut App) {
    let fonts: [&'static [u8]; 10] = [
        include_bytes!("../assets/fonts/KKInter-Medium.ttf"),
        include_bytes!("../assets/fonts/KKInter-SemiBold.ttf"),
        include_bytes!("../assets/fonts/KKInter-Bold.ttf"),
        include_bytes!("../assets/fonts/KKInterDisplay-SemiBold.ttf"),
        include_bytes!("../assets/fonts/KKInterDisplay-Bold.ttf"),
        include_bytes!("../assets/fonts/KKInterDisplay-ExtraBold.ttf"),
        include_bytes!("../assets/fonts/KKArchivo-Medium.ttf"),
        include_bytes!("../assets/fonts/KKArchivo-SemiBold.ttf"),
        include_bytes!("../assets/fonts/KKArchivo-Bold.ttf"),
        include_bytes!("../assets/fonts/KKArchivoWide-ExtraBold.ttf"),
    ];
    // Without them, the ones of Windows are used.
    let _ = cx
        .text_system()
        .add_fonts(fonts.map(Cow::Borrowed).to_vec());
    let floor = [FLOOR.r, FLOOR.g, FLOOR.b].map(crate::glass::still);
    cx.set_global(Ambient {
        wanted: None,
        now: floor,
        clock: crate::glass::Clock::default(),
    });
}

/// How much larger than drawn everything is, for this window. It goes with the size of the text.
pub fn fit(window: &mut Window, cx: &App) {
    let room = window.viewport_size();
    let scale = (f32::from(room.width) / DESIGN.width).min(f32::from(room.height) / DESIGN.height);
    let asked = prefs(cx).number(prefs::TEXT_SIZE) as f32 / 100.;
    // By steps, so that a window being resized does not lay out each letter again every time.
    // A larger window also shows more: it is not only a magnifying glass.
    let scale = if scale > 1. { scale.powf(0.8) } else { scale };
    let scale = (scale.clamp(SMALLEST, LARGEST) * asked * 40.).round() / 40.;
    window.set_rem_size(px(16. * scale));
}

/// The picture on screen gives its colour to the page. `None`: the plain dark page.
pub fn follow(tones: Option<Tones>, cx: &mut App) {
    cx.global_mut::<Ambient>().wanted = tones;
}

/// One step of the colour of the page. Says whether it still changes.
pub fn advance(beat: Option<Duration>, cx: &mut App) -> bool {
    let share = prefs(cx).number(prefs::PAGE_COLOR) as f32 / 100.;
    let calm = cx.reduce_motion();
    let ambient = cx.global_mut::<Ambient>();
    let deep = ambient.wanted.map_or(FLOOR, |tones| Rgba::from(tones.deep));
    let mix = |floor: f32, deep: f32| floor + (deep - floor) * share;
    let wanted = [
        mix(FLOOR.r, deep.r),
        mix(FLOOR.g, deep.g),
        mix(FLOOR.b, deep.b),
    ];
    let slow = crate::glass::spring(0.9, 1.);
    let near = |now: &[SpringState; 3]| {
        now.iter()
            .zip(wanted)
            .all(|(now, wanted)| slow.is_settled(*now, wanted, 0.0008))
    };
    if calm || near(&ambient.now) {
        ambient.now = wanted.map(crate::glass::still);
        ambient.clock.stop();
        return false;
    }
    let past = ambient.clock.tick(beat);
    for (now, wanted) in ambient.now.iter_mut().zip(wanted) {
        *now = slow.step(*now, wanted, past);
    }
    true
}

/// Behind everything.
pub fn page(cx: &App) -> Hsla {
    let [r, g, b] = cx
        .global::<Ambient>()
        .now
        .map(|part| part.position.clamp(0., 1.));
    Rgba { r, g, b, a: 1. }.into()
}

/// The one lively colour: marks, progress, what is on.
pub fn accent(cx: &App) -> Hsla {
    let own = rgb(prefs(cx).number(prefs::ACCENT)).into();
    if !prefs(cx).on(prefs::ACCENT_AUTO) {
        return own;
    }
    cx.global::<Ambient>()
        .wanted
        .map_or(own, |tones| tones.accent)
}

/// What is written on something filled with `color`.
pub fn over(color: Hsla) -> Hsla {
    let Rgba { r, g, b, .. } = color.into();
    let light = |part: f32| match part <= 0.04045 {
        true => part / 12.92,
        false => ((part + 0.055) / 1.055).powf(2.4),
    };
    let luminance = 0.2126 * light(r) + 0.7152 * light(g) + 0.0722 * light(b);
    match luminance > 0.36 {
        true => night(),
        false => ink(),
    }
}

/// The words.
pub fn ink() -> Hsla {
    white()
}

/// Words that matter less, still easy to read.
pub fn dim() -> Hsla {
    white().opacity(0.66)
}

/// The names of groups.
pub fn low() -> Hsla {
    white().opacity(0.55)
}

/// What is written on white.
pub fn night() -> Hsla {
    rgb(0x0b0c0f).into()
}

/// A surface on the page.
pub fn fill() -> Hsla {
    white().opacity(0.09)
}

/// The same, under the mouse or chosen.
pub fn fill_more() -> Hsla {
    white().opacity(0.17)
}

pub fn line() -> Hsla {
    white().opacity(0.09)
}

pub fn live() -> Hsla {
    rgb(0xd81f33).into()
}

fn family(word: &str) -> [&'static str; 2] {
    match word {
        "Archivo" => ["KK Archivo", "KK Archivo"],
        "Segoe UI" => ["Segoe UI Variable Text", "Segoe UI Variable Display"],
        "Georgia" => ["Georgia", "Georgia"],
        _ => ["KK Inter", "KK Inter Display"],
    }
}

pub fn font(cx: &App) -> &'static str {
    family(prefs(cx).word(prefs::FONT))[0]
}

/// For large words: its letters are closer.
pub fn display(cx: &App) -> &'static str {
    family(prefs(cx).word(prefs::FONT))[1]
}

/// For the names of events.
/// Windows reads "Wide" in a name as a width, so its name does not say it.
pub const WIDE: &str = "KK Poster";

pub fn titles(cx: &App) -> FontWeight {
    FontWeight(prefs(cx).number(prefs::TITLES) as f32)
}

/// A spring of the interface, at the speed and with the bounce the user chose.
pub fn motion(seconds: f32, cx: &App) -> SpringConfig {
    let prefs = prefs(cx);
    let speed = prefs.number(prefs::SPEED).max(1) as f32 / 100.;
    let bounce = prefs.number(prefs::BOUNCE) as f32 / 140.;
    crate::glass::spring(seconds / speed, 1. - bounce)
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    #[test]
    fn words_stay_readable_on_any_colour() {
        assert_eq!(over(rgb(0xffb01f).into()), night());
        assert_eq!(over(rgb(0xffffff).into()), night());
        assert_eq!(over(rgb(0x0a84ff).into()), ink());
        assert_eq!(over(rgb(0x202020).into()), ink());
    }
}
