//! The small icons of KK: one family, drawn for it on a grid of 24, with one weight of line. They are
//! in `assets/icons`. And the flags, in `assets/flags`.

use std::borrow::Cow;

use gpui_kit::*;

use crate::ui::pt;

macro_rules! icons {
    ($($name:ident)*) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum Icon { $($name),* }

        const ICONS: &[(&str, &[u8])] = &[$((
            concat!("kk/", stringify!($name)),
            include_bytes!(concat!("../assets/icons/", stringify!($name), ".svg")),
        )),*];
    };
}

macro_rules! flags {
    ($($name:literal)*) => {
        const FLAGS: &[(&str, &[u8])] = &[$((
            concat!("kk-flag/", $name, ".svg"),
            include_bytes!(concat!("../assets/flags/", $name, ".svg")),
        )),*];
    };
}

icons! {
    Back Back10 Ban Bell Bolt Brush Check Close Cup
    Dislike Dots Down Eye Forward10 FullScreen Gem Grip Heart HeartFull Home Info
    Keys Left Logo Loop Maximize Minimize Minus Next Open Pause PlayBox
    PlayFull Plus Puzzle Refresh Restore Right Search Settings SmallWindow Star Stats Subtitles
    Trash Tune Up Voices Volume Window
    SportAmericanFootball SportBaseball SportBasketball SportBoxing SportCricket SportDarts
    SportGolf SportIceHockey SportMedal SportRugby SportSki SportSoccer SportSteeringWheel
    SportTennis SportVolleyball
}

flags! {
    "ae" "ar" "at" "au" "az" "be" "bh" "br" "ca" "cn" "de" "dz" "es" "eu" "fr" "gb" "gr" "hu"
    "ie" "in" "it" "jp" "kr" "ma" "mc" "mm" "mx" "nl" "pl" "pt" "qa" "qc" "ro" "ru" "sa" "se"
    "sg" "tr" "ua" "us" "world"
}

/// The drawings of the services KK works with.
const SERVICES: &[(&str, &[u8])] = &[
    (
        "kk-service/torbox.png",
        include_bytes!("../assets/services/torbox.png"),
    ),
    (
        "kk-service/real-debrid.png",
        include_bytes!("../assets/services/real-debrid.png"),
    ),
    (
        "kk-service/premiumize.png",
        include_bytes!("../assets/services/premiumize.png"),
    ),
    (
        "kk-service/all-debrid.svg",
        include_bytes!("../assets/services/all-debrid.svg"),
    ),
    (
        "kk-service/tmdb.png",
        include_bytes!("../assets/services/tmdb.png"),
    ),
];

/// An icon, white unless told otherwise. It has no name: the button around it has one.
pub fn icon(which: Icon, size: impl Into<Length>) -> Svg {
    let (path, _) = ICONS[which as usize];
    let size = size.into();
    svg()
        .path(path)
        .w(size)
        .h(size)
        .flex_none()
        .text_color(white())
}

/// The flag of a language, `width` points wide.
pub fn flag(language: &str, width: f32) -> Div {
    drawn(country(language), width)
}

/// The flag of a country, when it is drawn.
pub fn nation(code: &str, width: f32) -> Option<Div> {
    let path = format!("kk-flag/{}.svg", code.to_lowercase());
    let (path, _) = FLAGS.iter().find(|(known, _)| *known == path)?;
    Some(drawn(path, width))
}

fn drawn(path: &'static str, width: f32) -> Div {
    let round = pt(width * 0.21);
    div()
        .relative()
        .flex_none()
        .w(pt(width))
        .h(pt(width * 0.75))
        .rounded(round)
        .overflow_hidden()
        .child(
            img(ImageSource::Resource(Resource::Embedded(path.into())))
                .size_full()
                .rounded(round),
        )
        // A light from above, as on the icons of the settings.
        .child(
            div()
                .absolute()
                .inset_0()
                .rounded(round)
                .border_1()
                .border_color(white().opacity(0.28))
                .bg(linear_gradient(
                    165.,
                    linear_color_stop(white().opacity(0.3), 0.),
                    linear_color_stop(white().opacity(0.), 0.5),
                )),
        )
}

/// The flag people expect for a language. Several languages, or one without a flag: the world.
fn country(code: &str) -> &'static str {
    let code = code.to_lowercase();
    let (language, region) = code.split_once('-').unwrap_or((&code, ""));
    let name = match (language, region) {
        ("fr", "ca") => "qc",
        ("en", "gb") => "gb",
        ("pt", "br") => "br",
        ("es", "mx" | "419") => "mx",
        ("en", _) => "us",
        ("ja", _) => "jp",
        ("ko", _) => "kr",
        ("zh", _) => "cn",
        ("ar", _) => "sa",
        ("hi", _) => "in",
        ("sv", _) => "se",
        ("uk", _) => "ua",
        ("el", _) => "gr",
        ("fr" | "es" | "de" | "it" | "pt" | "nl" | "ru" | "tr" | "pl" | "ro" | "hu", _) => language,
        _ => "world",
    };
    let named = |(path, _): &&(&'static str, &[u8])| {
        path.strip_prefix("kk-flag/")
            .and_then(|path| path.strip_suffix(".svg"))
            == Some(name)
    };
    FLAGS
        .iter()
        .find(named)
        .map_or("kk-flag/world.svg", |(path, _)| path)
}

/// Our icons, flags and services, then what the components need.
pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        let mut all = ICONS.iter().chain(FLAGS).chain(SERVICES);
        match all.find(|(name, _)| *name == path) {
            Some((_, drawing)) => Ok(Some(Cow::Borrowed(drawing))),
            None => assets::Assets.load(path),
        }
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        assets::Assets.list(path)
    }
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::country;

    #[test]
    fn a_language_has_the_flag_people_expect() {
        for (code, path) in [
            ("en", "kk-flag/us.svg"),
            ("fr", "kk-flag/fr.svg"),
            ("fr-CA", "kk-flag/qc.svg"),
            ("fr-FR", "kk-flag/fr.svg"),
            ("ja", "kk-flag/jp.svg"),
            ("multi", "kk-flag/world.svg"),
            ("original", "kk-flag/world.svg"),
        ] {
            assert_eq!(country(code), path, "{code}");
        }
    }
}
