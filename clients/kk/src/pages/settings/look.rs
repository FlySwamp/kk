//! How KK looks: the preview, the themes, the colour, and the way back.

use film_core::catalog::content::Title;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use serde_json::{Map, Value, json};

use super::Settings;
use crate::glass::Slider;
use crate::icons::Icon;
use crate::look;
use crate::pictures::{picture, tones};
use crate::prefs::{self, prefs};
use crate::ui::{self, Hover, pt, pts};

/// How many looks can be taken back.
const UNDO: usize = 40;

const SWATCHES: [(&str, u32); 9] = [
    ("Blue", 0x0a84ff),
    ("Indigo", 0x5e5ce6),
    ("Purple", 0xbf5af2),
    ("Pink", 0xff375f),
    ("Red", 0xff453a),
    ("Orange", 0xff9f0a),
    ("Green", 0x30d158),
    ("Teal", 0x40c8e0),
    ("White", 0xf5f5f7),
];

/// What a theme decides.
const THEME_KEYS: [&str; 10] = [
    prefs::ACCENT,
    prefs::ACCENT_AUTO,
    prefs::PAGE_COLOR,
    prefs::GLASS,
    prefs::CORNERS,
    prefs::SPACE,
    prefs::HOVER,
    prefs::POSTER_WIDTH,
    prefs::FONT,
    prefs::TITLES,
];

const THEMES: [&str; 3] = ["Big screen", "Clear glass", "Pure black"];

/// The values of a theme: the usual ones, and what makes it different.
fn theme(n: usize) -> Value {
    let mut values: Map<String, Value> = prefs::schema()
        .into_iter()
        .filter(|setting| THEME_KEYS.contains(&setting.id))
        .map(|setting| (setting.id.to_owned(), setting.default))
        .collect();
    let own = match n {
        1 => json!({
            prefs::GLASS: 5, prefs::PAGE_COLOR: 100, prefs::CORNERS: 22, prefs::SPACE: 20,
            prefs::HOVER: "lift", prefs::POSTER_WIDTH: 184,
        }),
        2 => json!({
            prefs::GLASS: 80, prefs::PAGE_COLOR: 0, prefs::CORNERS: 6, prefs::SPACE: 10,
            prefs::FONT: "Archivo", prefs::TITLES: 800, prefs::HOVER: "light",
            prefs::ACCENT: 0xff_ff_ff,
        }),
        _ => json!({}),
    };
    if let Value::Object(own) = own {
        values.extend(own);
    }
    Value::Object(values)
}

/// The settings of the look, as they are.
fn look_of(cx: &App) -> Value {
    let mut all = prefs(cx).all();
    if let Value::Object(all) = &mut all {
        all.retain(|id, _| id.starts_with("look."));
    }
    all
}

// ---- colours

/// Hue, strength and light, each from 0 to 1, as `0xrrggbb`.
fn rgb_of([h, s, l]: [f32; 3]) -> u32 {
    let Rgba { r, g, b, .. } = hsla(h, s, l, 1.).into();
    let byte = |part: f32| (part.clamp(0., 1.) * 255.).round() as u32;
    byte(r) << 16 | byte(g) << 8 | byte(b)
}

/// The other way. A grey has no hue, black and white no strength: those of `before` stay.
fn hsl_of(color: u32, before: [f32; 3]) -> [f32; 3] {
    let Hsla { h, s, l, .. } = rgb(color).into();
    if l < 0.002 || l > 0.998 {
        [before[0], before[1], l]
    } else if s < 0.002 {
        [before[0], 0., l]
    } else {
        [h, s, l]
    }
}

/// `#0A84FF`, `0a84ff`, `#f0a`.
fn parse_code(text: &str) -> Option<u32> {
    let text = text.trim();
    let text = text.strip_prefix('#').unwrap_or(text);
    if !text.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let whole: String = match text.len() {
        3 => text.chars().flat_map(|one| [one, one]).collect(),
        6 => text.to_owned(),
        _ => return None,
    };
    u32::from_str_radix(&whole, 16).ok()
}

fn code_of(color: u32) -> String {
    format!("#{color:06X}")
}

fn contrast(a: Hsla, b: Hsla) -> f32 {
    let luminance = |color: Hsla| {
        let Rgba { r, g, b, .. } = color.into();
        let light = |part: f32| match part <= 0.04045 {
            true => part / 12.92,
            false => ((part + 0.055) / 1.055).powf(2.4),
        };
        0.2126 * light(r) + 0.7152 * light(g) + 0.0722 * light(b)
    };
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

/// Five colours that go with one.
fn palette([h, s, l]: [f32; 3]) -> [(&'static str, [f32; 3]); 5] {
    [
        ("Same family", [h, s * 0.6, l]),
        ("Lighter", [h, s, (l + 0.15).min(0.92)]),
        ("Deeper", [h, s, (l - 0.15).max(0.18)]),
        ("Opposite", [(h + 0.5).fract(), s, l]),
        ("Neighbor", [(h + 1. / 12.).fract(), s, l]),
    ]
}

pub(super) struct Look {
    code: Entity<InputState>,
    /// The code typed is not a colour.
    wrong: bool,
    /// The colour, kept this way so that a slider never moves another one.
    hsl: [f32; 3],
    /// The colour the field was given last.
    written: Option<u32>,
    /// The last colour that is not one of the swatches.
    own: Option<u32>,
    pub(super) undo: Vec<Value>,
    seen: Value,
    /// Each press of the mouse or of a key: the changes of one press are taken back together.
    pub(super) gesture: u64,
    recorded: u64,
}

impl Look {
    pub(super) fn new(
        window: &mut Window,
        cx: &mut Context<Settings>,
        watching: &mut Vec<Subscription>,
    ) -> Self {
        let code = cx.new(|cx| InputState::new(window, cx).placeholder("#0A84FF"));
        watching.push(cx.subscribe(&code, |this, field, event, cx| {
            match event {
                InputEvent::PressEnter { .. } => {
                    match parse_code(&field.read(cx).value()) {
                        Some(color) => {
                            // Written again, in full.
                            this.look.written = None;
                            this.paint(hsl_of(color, this.look.hsl), cx);
                        }
                        None => this.look.wrong = true,
                    }
                }
                InputEvent::Change => this.look.wrong = false,
                _ => return,
            }
            cx.notify();
        }));
        Self {
            code,
            wrong: false,
            hsl: [0.58, 1., 0.52],
            written: None,
            own: None,
            undo: Vec::new(),
            seen: look_of(cx),
            gesture: 1,
            recorded: 0,
        }
    }
}

impl Settings {
    /// After any change of the settings of the interface.
    pub(super) fn looked(&mut self, cx: &mut Context<Self>) {
        let now = look_of(cx);
        let look = &mut self.look;
        if now == look.seen {
            return;
        }
        if look.gesture != look.recorded {
            look.undo.push(look.seen.clone());
            if look.undo.len() > UNDO {
                look.undo.remove(0);
            }
            look.recorded = look.gesture;
        }
        look.seen = now;
    }

    pub(super) fn undo(&mut self, cx: &mut Context<Self>) {
        if let Some(before) = self.look.undo.pop() {
            // This change is not one to take back.
            self.look.recorded = self.look.gesture;
            prefs::set_all(cx, &before);
            cx.notify();
        }
    }

    pub(super) fn usual_look(&mut self, cx: &mut Context<Self>) {
        let all = prefs::schema().into_iter().map(|setting| setting.id);
        let look = all.filter(|id| id.starts_with("look."));
        let usual: Map<String, Value> = look.map(|id| (id.to_owned(), Value::Null)).collect();
        prefs::set_all(cx, &Value::Object(usual));
    }

    /// Counts the presses of the mouse, wherever they go.
    pub(super) fn gestures(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let page = cx.weak_entity();
        canvas(
            |_, _, _| {},
            move |_, (), window, _| {
                window.on_mouse_event(move |_: &MouseDownEvent, phase, _, cx| {
                    if phase == DispatchPhase::Capture {
                        let _ = page.update(cx, |this, _| this.look.gesture += 1);
                    }
                });
            },
        )
        .absolute()
        .size_0()
    }

    /// Before each picture: what the colour controls show is the colour that is set.
    pub(super) fn sync_color(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let color = prefs(cx).number(prefs::ACCENT);
        if rgb_of(self.look.hsl) != color {
            self.look.hsl = hsl_of(color, self.look.hsl);
        }
        if SWATCHES.iter().all(|(_, known)| *known != color) {
            self.look.own = Some(color);
        }
        if self.look.written != Some(color) {
            self.look.written = Some(color);
            self.look.code.update(cx, |field, cx| {
                field.set_value(code_of(color), window, cx);
            });
        }
    }

    fn paint(&mut self, hsl: [f32; 3], cx: &mut Context<Self>) {
        self.look.hsl = hsl;
        self.look.wrong = false;
        // A colour chosen is shown, not the one of the picture.
        let color = json!({ prefs::ACCENT_AUTO: false, prefs::ACCENT: rgb_of(hsl) });
        prefs::set_all(cx, &color);
        cx.notify();
    }

    /// The titles with all their pictures, for the previews.
    fn pictured(&self) -> Vec<&Title> {
        let mut found: Vec<&Title> = Vec::new();
        let rows = self
            .home
            .ready()
            .into_iter()
            .flat_map(|page| &page.home.rows);
        for title in rows.flat_map(|row| &row.items).map(|item| &item.title) {
            if title.background.is_some()
                && title.poster.is_some()
                && found.iter().all(|known| known.id != title.id)
            {
                found.push(title);
                if found.len() == 6 {
                    break;
                }
            }
        }
        found
    }

    /// The first page, in small: everything reacts to the settings under it.
    pub(super) fn preview(&self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let height = match prefs(cx).word(prefs::HERO_HEIGHT) {
            "small" => 272.,
            "full" => 344.,
            _ => 304.,
        };
        let card = div()
            .relative()
            .w_full()
            .h(pt(height))
            .rounded(pt(22.))
            .bg(look::fill())
            .overflow_hidden();
        let titles = self.pictured();
        let Some(title) = titles.first() else {
            return card;
        };
        let wide = pts(820., window);
        let url = title.background.as_deref().unwrap_or_default();
        let behind = picture(url, wide, window, cx);
        let found = tones(url, cx);
        let floor = Rgba::from(look::page(cx));
        let share = prefs(cx).number(prefs::PAGE_COLOR) as f32 / 100.;
        let deep = found.map_or(floor, |tones| Rgba::from(tones.deep));
        let mix = |a: f32, b: f32| a + (b - a) * share;
        let page = Hsla::from(Rgba {
            r: mix(floor.r, deep.r),
            g: mix(floor.g, deep.g),
            b: mix(floor.b, deep.b),
            a: 1.,
        });
        let auto = prefs(cx).on(prefs::ACCENT_AUTO);
        let accent = found
            .filter(|_| auto)
            .map_or_else(|| look::accent(cx), |tones| tones.accent);
        let center = prefs(cx).word(prefs::HERO_ALIGN) == "center";
        let logo = title.logo.as_deref();
        let logo = logo.filter(|_| prefs(cx).on(prefs::HERO_LOGO));
        let logo = ui::logo(logo, 220., 52., window, cx);
        let name = match logo {
            Some(logo) => logo,
            None => div()
                .font_family(look::display(cx))
                .text_size(pt(28.))
                .font_weight(FontWeight::EXTRA_BOLD)
                .max_w(pt(420.))
                .truncate()
                .child(title.name.clone()),
        };
        let summary = title
            .description
            .clone()
            .filter(|_| prefs(cx).on(prefs::HERO_SUMMARY));
        let words = div()
            .flex()
            .flex_col()
            .gap(pt(8.))
            .when(center, |words| words.items_center())
            .child(name)
            .children(summary.map(|text| {
                div()
                    .max_w(pt(420.))
                    .text_size(pt(12.5))
                    .line_clamp(2)
                    .text_ellipsis()
                    .child(text)
            }))
            .child(
                div()
                    .flex()
                    .gap(pt(8.))
                    .child(ui::go("preview-play", Icon::PlayFull, "Play", cx).h(pt(38.)))
                    .child(ui::pill("preview-details", "Details", window, cx).h(pt(38.))),
            );
        let posters = self.posters(&titles, accent, window, cx);
        let strip = (prefs(cx).on(prefs::HERO_STRIP) && !center).then(|| {
            let small: Vec<_> = titles
                .iter()
                .take(3)
                .filter_map(|title| {
                    let poster = picture(title.poster.as_deref()?, pts(32., window), window, cx)?;
                    Some(
                        div()
                            .relative()
                            .w(pt(32.))
                            .h(pt(48.))
                            .child(ui::cover(poster, pts(5., window))),
                    )
                })
                .collect();
            div()
                .absolute()
                .top(pt(18.))
                .right(pt(18.))
                .flex()
                .gap(pt(5.))
                .children(small)
        });
        card.children(behind.map(|behind| ui::cover(behind, pts(22., window))))
            .child(
                ui::veil(0., (page.opacity(0.96), 0.12), (page.opacity(0.), 0.9)).rounded(pt(22.)),
            )
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .px(pt(22.))
                    .pb(pt(18.))
                    .flex()
                    .flex_col()
                    .justify_end()
                    .gap(pt(14.))
                    .overflow_hidden()
                    .child(words)
                    .child(posters),
            )
            .children(strip)
    }

    /// Five posters, with the corners, space, shape, names and movement of the settings.
    fn posters(
        &self,
        titles: &[&Title],
        accent: Hsla,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        const SMALL: f32 = 0.4;
        let (width, height) = ui::poster(cx);
        let (width, height) = (width * SMALL, height * SMALL);
        let corner = ui::corners(cx) * SMALL;
        let names = prefs(cx).on(prefs::NAMES);
        let full = prefs(cx).word(prefs::PROGRESS) == "full";
        let posters: Vec<Div> = titles
            .iter()
            .cycle()
            .skip(1)
            .take(if titles.is_empty() { 0 } else { 5 })
            .enumerate()
            .map(|(n, title)| {
                let wide = width > height;
                let url = match wide {
                    true => title.background.as_deref(),
                    false => title.poster.as_deref(),
                };
                let shown = url.and_then(|url| picture(url, pts(width, window), window, cx));
                let hover =
                    window.use_keyed_state(("preview-poster", n), cx, |_, _| Hover::default());
                let line = div()
                    .h(pt(3.))
                    .rounded_full()
                    .bg(white().opacity(0.34))
                    .child(div().h_full().w(relative(0.6)).rounded_full().bg(accent));
                let line = match full {
                    true => line.left(pt(5.)).right(pt(5.)),
                    false => line.left(pt(5.)).w(pt(22.)),
                };
                let inside = div()
                    .absolute()
                    .inset_0()
                    .children(shown.map(|shown| ui::cover(shown, pts(corner, window))))
                    .when(n == 0, |inside| {
                        inside.child(line.absolute().bottom(pt(5.)))
                    });
                let face = ui::growing(
                    &hover,
                    (width, height),
                    0.09,
                    |frame| frame.rounded(pt(corner)).child(inside),
                    cx,
                );
                div()
                    .flex_none()
                    .w(pt(width))
                    .child(face)
                    .when(names, |one| {
                        one.child(
                            div()
                                .pt(pt(4.))
                                .text_size(pt(11.))
                                .truncate()
                                .child(title.name.clone()),
                        )
                    })
            })
            .collect();
        div()
            .flex()
            .items_end()
            .gap(pt(ui::gap(cx) * SMALL))
            .overflow_hidden()
            .children(posters)
    }

    /// A picture of a film with subtitles as they are set.
    pub(super) fn subtitle_preview(&self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let card = div()
            .relative()
            .w_full()
            .h(pt(300.))
            .rounded(pt(22.))
            .bg(look::fill())
            .overflow_hidden();
        let titles = self.pictured();
        let url = titles.first().and_then(|title| title.background.as_deref());
        let behind = url.and_then(|url| picture(url, pts(820., window), window, cx));
        let prefs = prefs(cx);
        let size = 27. * prefs.number(prefs::SUB_SIZE) as f32 / 100.;
        let color = match prefs.word(prefs::SUB_COLOR) {
            "yellow" => rgb(0xffe066),
            "blue" => rgb(0x9be7ff),
            "green" => rgb(0xb8f5c6),
            _ => rgb(0xffffff),
        };
        let background = prefs.word(prefs::SUB_BACKGROUND).to_owned();
        let height = 0.04 + prefs.number(prefs::SUB_HEIGHT) as f32 * 0.016;
        let font = SharedString::from(prefs.word(prefs::SUB_FONT).to_owned());
        let words = |color: Hsla| {
            div()
                .px(pt(12.))
                .whitespace_nowrap()
                .child("This is how your subtitles look.")
                .text_color(color)
        };
        // An outline in black, drawn as copies around.
        let outline = [(-1.5, 0.), (1.5, 0.), (0., -1.5), (0., 1.5), (1., 2.)];
        let outline = (background == "shadow").then(|| {
            outline.map(|(x, y)| {
                div()
                    .absolute()
                    .left(pt(x))
                    .top(pt(y))
                    .child(words(black().opacity(0.85)))
            })
        });
        let text = div()
            .relative()
            .rounded(pt(8.))
            .when(background == "box", |text| {
                text.py(pt(2.)).bg(black().opacity(0.66))
            })
            .children(outline.into_iter().flatten())
            .child(div().relative().child(words(color.into())));
        card.children(behind.map(|behind| ui::cover(behind, pts(22., window))))
            .child(
                div()
                    .absolute()
                    .left_0()
                    .right_0()
                    .bottom(relative(height))
                    .flex()
                    .justify_center()
                    .font_family(font)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_size(pt(size))
                    .child(text),
            )
    }

    /// Three looks to start from. The one in use has a ring.
    pub(super) fn themes(&self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let titles = self.pictured();
        let url = titles.first().and_then(|title| title.background.as_deref());
        let shown = url.and_then(|url| picture(url, pts(270., window), window, cx));
        let deep = url.and_then(|url| tones(url, cx)).map(|tones| tones.deep);
        let now = prefs(cx).all();
        let cards = THEMES.iter().enumerate().map(|(n, name)| {
            let values = theme(n);
            let on = values
                .as_object()
                .is_some_and(|values| values.iter().all(|(id, value)| now.get(id) == Some(value)));
            let floor = match n {
                2 => black(),
                _ => deep.unwrap_or_else(look::night),
            };
            let top = if n == 1 { 0.55 } else { 0.92 };
            let corner = pts(16., window);
            let face = div()
                .relative()
                .w_full()
                .h(pt(108.))
                .rounded(pt(16.))
                .bg(look::fill())
                .children(shown.clone().map(|shown| ui::cover(shown, corner)))
                .child(ui::veil(0., (floor, 0.1), (floor.opacity(0.), top)).rounded(pt(16.)));
            ui::bare(("theme", n), *name, cx)
                .flex_1()
                .flex_shrink(1.)
                .min_w_0()
                .flex_col()
                .gap(pt(8.))
                .rounded(pt(20.))
                .aria_selected(on)
                .text_color(if on { look::ink() } else { look::dim() })
                .child(
                    div()
                        .w_full()
                        .p(pt(3.))
                        .rounded(pt(20.))
                        .border(pt(2.5))
                        .border_color(match on {
                            true => look::accent(cx),
                            false => transparent_black(),
                        })
                        .child(face),
                )
                .child(*name)
                .on_click(move |_, _, cx| prefs::set_all(cx, &theme(n)))
        });
        let cards: Vec<_> = cards.collect();
        div().flex().gap(pt(10.)).children(cards)
    }

    /// The colour: swatches, its code, three sliders and a few ideas.
    pub(super) fn color(&self, cx: &mut Context<Self>) -> Div {
        let color = prefs(cx).number(prefs::ACCENT);
        let auto = prefs(cx).on(prefs::ACCENT_AUTO);
        let hsl = self.look.hsl;
        let swatch = |id: ElementId, name: &str, value: u32, cx: &mut Context<Self>| {
            let on = !auto && value == color;
            let page = cx.weak_entity();
            ui::bare(id, format!("Color {name}"), cx)
                .size(pt(44.))
                .rounded_full()
                .aria_selected(on)
                .border(pt(2.5))
                .border_color(match on {
                    true => look::ink(),
                    false => transparent_black(),
                })
                .child(div().size(pt(34.)).rounded_full().bg(rgb(value)))
                .tooltip(ui::tip(name.to_owned()))
                .on_click(move |_, _, cx| {
                    let _ = page.update(cx, |this, cx| {
                        this.paint(hsl_of(value, this.look.hsl), cx);
                    });
                })
        };
        let mut swatches: Vec<_> = SWATCHES
            .iter()
            .enumerate()
            .map(|(n, (name, value))| swatch(("swatch", n).into(), name, *value, cx))
            .collect();
        if let Some(own) = self.look.own {
            swatches.push(swatch("swatch-own".into(), "Yours", own, cx));
        }
        let [h, s, l] = hsl;
        let at = |hsl: [f32; 3]| Hsla::from(rgb(rgb_of(hsl)));
        // Lively enough to tell the hues apart.
        let (seen_s, seen_l) = (s.max(0.6), l.clamp(0.4, 0.66));
        let hues = (0..13)
            .map(|n| at([n as f32 / 12., seen_s, seen_l]))
            .collect();
        let sliders = [
            ("Hue", h, hues),
            ("Strength", s, vec![at([h, 0., l]), at([h, 1., l])]),
            (
                "Light",
                l,
                vec![at([h, s, 0.]), at([h, s, 0.5]), at([h, s, 1.])],
            ),
        ];
        let sliders = sliders
            .into_iter()
            .enumerate()
            .map(|(part, (name, value, track))| {
                let page = cx.weak_entity();
                let slider = Slider::new(name, name, value, move |share, _, cx| {
                    let _ = page.update(cx, |this, cx| {
                        let mut hsl = this.look.hsl;
                        hsl[part] = share;
                        this.paint(hsl, cx);
                    });
                })
                .track(track);
                div()
                    .flex()
                    .items_center()
                    .gap(pt(14.))
                    .child(
                        div()
                            .w(pt(72.))
                            .flex_none()
                            .text_size(pt(13.5))
                            .text_color(look::dim())
                            .child(name),
                    )
                    .child(div().flex_1().min_w_0().child(slider))
            });
        let sliders: Vec<_> = sliders.collect();
        let ideas: Vec<_> = palette(hsl)
            .into_iter()
            .enumerate()
            .map(|(n, (name, hsl))| {
                let page = cx.weak_entity();
                ui::bare(("idea", n), format!("{name} color"), cx)
                    .flex_col()
                    .gap(pt(5.))
                    .rounded(pt(12.))
                    .child(div().size(pt(30.)).rounded_full().bg(at(hsl)))
                    .child(div().text_size(pt(12.)).text_color(look::dim()).child(name))
                    .on_click(move |_, _, cx| {
                        let _ = page.update(cx, |this, cx| this.paint(hsl, cx));
                    })
            })
            .collect();
        let copy = code_of(color);
        let sample = Hsla::from(rgb(color));
        let hard = contrast(sample, look::page(cx)) < 3.;
        let code = div()
            .flex()
            .items_center()
            .gap(pt(14.))
            .child(
                div()
                    .flex_none()
                    .size(pt(64.))
                    .rounded(pt(18.))
                    .border_1()
                    .border_color(look::fill_more())
                    .bg(sample)
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(pt(22.))
                    .font_weight(FontWeight::BOLD)
                    .text_color(look::over(sample))
                    .child("Aa"),
            )
            .child(
                div()
                    .w(pt(176.))
                    .child(ui::field(&self.look.code, "color-code", false))
                    .when(self.look.wrong, |field| {
                        field.child(div().mt(pt(6.)).h(pt(2.)).rounded_full().bg(look::live()))
                    }),
            )
            .child(
                ui::small("copy-color", "Copy", cx).on_click(move |_, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()));
                    crate::shell::say(cx, format!("{copy} copied"));
                }),
            );
        div()
            .px(pt(22.))
            .py(pt(18.))
            .flex()
            .flex_col()
            .gap(pt(18.))
            .child(div().flex().flex_wrap().gap(pt(4.)).children(swatches))
            .child(code)
            .when(self.look.wrong, |block| {
                block.child(div().text_size(pt(13.5)).child("Try #0A84FF"))
            })
            .when(hard && !auto, |block| {
                block.child(ui::faint("Hard to see").text_size(pt(13.5)))
            })
            .child(div().flex().flex_col().gap(pt(6.)).children(sliders))
            .child(
                div()
                    .flex()
                    .items_start()
                    .gap(pt(16.))
                    .child(
                        div()
                            .w(pt(72.))
                            .pt(pt(6.))
                            .flex_none()
                            .text_size(pt(13.5))
                            .text_color(look::dim())
                            .child("Palettes"),
                    )
                    .child(div().flex().flex_wrap().gap(pt(16.)).children(ideas)),
            )
    }
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    #[test]
    fn a_code_is_read_with_or_without_its_sign() {
        assert_eq!(parse_code("#f0a"), Some(0xff00aa));
        assert_eq!(parse_code(" BF5AF2 "), Some(0xbf5af2));
        for wrong in ["zzz", "#12", "12345", "#1234567", "+1f2a3", ""] {
            assert_eq!(parse_code(wrong), None, "{wrong}");
        }
    }

    #[test]
    fn a_colour_stays_itself_and_a_grey_remembers_its_hue() {
        for (_, color) in SWATCHES {
            assert_eq!(rgb_of(hsl_of(color, [0.; 3])), color, "{color:06x}");
        }
        let grey = rgb_of([0.7, 0., 0.5]);
        assert_eq!(hsl_of(grey, [0.7, 0., 0.5])[0], 0.7);
        assert_eq!(hsl_of(0, [0.3, 0.8, 0.5]), [0.3, 0.8, 0.]);
    }
}
