//! The versions of a video, without a list of a hundred files: the language, then how good the
//! picture is. Shown on the page of a title and in the player.

use std::collections::{BTreeMap, HashSet};
use std::time::Duration;

use film_core::catalog::content::SPORT;
use film_core::error::Error;
use film_core::events::Event;
use film_core::playback::play::PlayRequest;
use film_core::playback::release::{Audio, Origin};
use film_core::playback::shelves::{Row, Shelf, Shelves};
use film_core::playback::sources::SourceKind;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use serde_json::json;

use crate::engine::{Loaded, ask, on_change};
use crate::glass::{Choice, Choices};
use crate::icons::{Icon, icon};
use crate::look;
use crate::prefs::{self, prefs};
use crate::ui::{self, Line, Scroll, pt, pts};
use crate::words;

/// Slow addons are asked again after this, a few times.
const AGAIN: Duration = Duration::from_secs(3);
const TIMES: u32 = 5;
/// The user may still be moving the slider.
const SETTLED: Duration = Duration::from_millis(450);
const PAGE: usize = 4;
/// The files with their full names scroll in this height, the least and the most, in points.
const LONG: (f32, f32) = (184., 7. * 44.);
/// What else is above and under them, up to the bar at the top of the window.
const AROUND: f32 = 714.;
const LANGUAGES: usize = 3;
/// The page of the versions, in points.
pub const WIDTH: f32 = 640.;

const SORTS: [&str; 3] = ["Best", "Lightest", "Most shared"];
/// Without lines nor size, a file is not on the slider.
const UNKNOWN: &str = "unknown";

/// The user wants this version: its id, for `source_id`.
pub struct Chosen(pub String);

pub struct Versions {
    request: PlayRequest,
    shelves: Loaded<Shelves>,
    /// What the user chose. Nothing: what KK would play.
    language: Option<String>,
    step: Option<String>,
    file: Option<String>,
    /// The other files of this quality are shown.
    open: bool,
    sort: usize,
    page: usize,
    /// Of the files with their full names.
    scroll: Entity<Scroll>,
    asking: Task<()>,
    telling: Task<()>,
    _changes: Subscription,
}

impl EventEmitter<Chosen> for Versions {}

/// What is chosen now.
struct Now<'a> {
    language: String,
    step: String,
    file: &'a Row,
}

impl Versions {
    /// `source_id` of the request: the one that is playing.
    pub fn new(request: PlayRequest, cx: &mut Context<Self>) -> Self {
        // Another addon, account or limit: other versions, or another choice among them.
        let changes = on_change(cx, |this, event, cx| {
            if matches!(
                event,
                Event::AddonsChanged
                    | Event::AccountsChanged
                    | Event::SettingsChanged
                    | Event::Resync
            ) {
                this.load(TIMES, Duration::ZERO, cx);
            }
        });
        let mut versions = Self {
            file: request.source_id.clone(),
            request,
            shelves: Loaded::Waiting,
            language: None,
            step: None,
            open: false,
            sort: 0,
            page: 0,
            scroll: cx.new(|_| Scroll::default()),
            asking: Task::ready(()),
            telling: Task::ready(()),
            _changes: changes,
        };
        versions.load(TIMES, Duration::ZERO, cx);
        versions
    }

    pub fn video(&self) -> &str {
        &self.request.video_id
    }

    fn load(&mut self, times: u32, wait: Duration, cx: &mut Context<Self>) {
        let request = self.request.clone();
        self.asking = ask(
            cx,
            move |core| async move {
                tokio::time::sleep(wait).await;
                core.shelves(&request, None).await
            },
            move |this, shelves, cx| {
                this.shelves.settle(shelves);
                let complete = this.shelves.ready().is_none_or(|shelves| shelves.complete);
                if !complete && times > 0 {
                    this.load(times - 1, AGAIN, cx);
                }
            },
        );
    }

    /// The version the user chose, if they did.
    pub fn wanted(&self) -> Option<String> {
        self.file.clone()
    }

    /// Such as `1080p` and `English`, once it is known.
    pub fn label(&self) -> Option<(String, String)> {
        let now = self.now(self.shelves.ready()?)?;
        Some((
            step_name(&now.step).to_owned(),
            words::language(&now.language),
        ))
    }

    fn now<'a>(&self, found: &'a Shelves) -> Option<Now<'a>> {
        let all = || {
            found
                .shelves
                .iter()
                .flat_map(|s| s.sources.iter().map(move |r| (s, r)))
        };
        let playable = || all().filter(|(_, row)| row.problem.is_none());
        let chosen = self
            .file
            .as_ref()
            .and_then(|id| playable().find(|(_, row)| row.id == *id));
        let (shelf, file) = chosen
            .or_else(|| playable().find(|(_, row)| row.recommended))
            .or_else(|| playable().next())?;
        let spoken = |language: &String| file.languages.contains(language);
        let language = self
            .language
            .clone()
            .or_else(|| {
                let choices = found.choices.iter().map(|choice| &choice.language);
                choices
                    .into_iter()
                    .find(|language| spoken(language))
                    .cloned()
            })
            .or_else(|| file.languages.first().cloned())?;
        let step = self.step.clone().unwrap_or_else(|| shelf.id.clone());
        Some(Now {
            language,
            step,
            file,
        })
    }

    /// For another list of files.
    fn back_to_top(&mut self, cx: &mut Context<Self>) {
        self.page = 0;
        self.scroll.update(cx, |scroll, _| scroll.reset());
        cx.notify();
    }

    fn pick(
        &mut self,
        language: String,
        step: String,
        file: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(found) = self.shelves.ready() else {
            return;
        };
        let steps = steps(found, &language);
        // This language may not have this quality: the closest below, else the one above.
        let step = match steps.iter().any(|shelf| shelf.id == step) || step == UNKNOWN {
            true => step,
            false => {
                let place = |id: &str| STEPS.iter().position(|(known, _)| *known == id);
                let below = steps
                    .iter()
                    .rev()
                    .find(|shelf| place(&shelf.id) < place(&step));
                match below.or(steps.first()) {
                    Some(shelf) => shelf.id.clone(),
                    None => UNKNOWN.to_owned(),
                }
            }
        };
        let stays = file.is_some();
        let file = file.or_else(|| {
            let shelf = found.shelves.iter().find(|shelf| shelf.id == step)?;
            let files = files(shelf, &language);
            let best = files.iter().find(|row| row.recommended);
            Some(best.or(files.first())?.id.clone())
        });
        let Some(file) = file else { return };
        self.language = Some(language);
        self.step = Some(step);
        // A file chosen in the list stays under the mouse.
        if !stays {
            self.back_to_top(cx);
        }
        cx.notify();
        if self.file.as_ref() == Some(&file) {
            return;
        }
        self.file = Some(file.clone());
        self.telling = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SETTLED).await;
            let _ = this.update(cx, |_, cx| cx.emit(Chosen(file)));
        });
    }

    fn languages(&self, found: &Shelves, now: &Now, cx: &mut Context<Self>) -> Div {
        let count = languages(found);
        let first = count.iter().map(|(language, _)| language).take(LANGUAGES);
        let mut main: Vec<String> = first.cloned().collect();
        if !main.contains(&now.language) {
            main.pop();
            main.push(now.language.clone());
        }
        let of = |wanted: &String| {
            let found = count.iter().find(|(language, _)| language == wanted);
            found.map_or(0, |(_, count)| *count)
        };
        let choices: Vec<Choice> = main
            .iter()
            .map(|language| Choice {
                name: words::language(language).into(),
                flag: Some(language.clone().into()),
                count: Some(of(language).to_string().into()),
                ..Choice::default()
            })
            .collect();
        let chosen = main.iter().position(|language| *language == now.language);
        let rest: Vec<String> = count
            .iter()
            .map(|(language, _)| language.clone())
            .filter(|language| !main.contains(language))
            .collect();
        let lines: Vec<Line> = rest
            .iter()
            .map(|language| Line {
                name: words::language(language).into(),
                flag: Some(language.clone().into()),
                count: Some(of(language).to_string().into()),
                ..Line::default()
            })
            .collect();
        let this = cx.weak_entity();
        let speak = move |language: String, step: String| {
            let this = this.clone();
            move |cx: &mut App| {
                let _ = this.update(cx, |this, cx| {
                    this.open = false;
                    this.pick(language.clone(), step.clone(), None, cx);
                });
            }
        };
        let (step, step_too) = (now.step.clone(), now.step.clone());
        let (speak, speak_too) = (speak.clone(), speak);
        let tags = Choices::new("voices", choices, chosen, move |n, _, cx| {
            speak(main[n].clone(), step.clone())(cx);
        })
        .tags();
        let face = ui::bare("more-voices", "More languages", cx)
            .h(pt(34.))
            .pl(pt(13.))
            .pr(pt(9.))
            .gap(pt(4.))
            .rounded_full()
            .text_size(pt(14.))
            .text_color(look::dim())
            .hover(|style| style.text_color(look::ink()).bg(look::fill()))
            .child("More")
            .child(icon(Icon::Down, pt(16.)).opacity(0.7));
        let more = (!rest.is_empty()).then(|| {
            ui::Menu::new("voices-menu", face, lines, None, move |n, _, cx| {
                speak_too(rest[n].clone(), step_too.clone())(cx);
            })
        });
        div()
            .flex()
            .items_center()
            .gap(pt(6.))
            .child(tags)
            .children(more)
    }

    /// The links of a match: the same picture from several places. Another one is for when the first
    /// stops.
    fn links(&self, found: &Shelves, now: &Now, cx: &mut Context<Self>) -> Div {
        let lines = links(found).into_iter().enumerate().map(|(n, row)| {
            let on = row.id == now.file.id;
            let name = format!("Link {}", n + 1);
            let about = row.filename.clone().unwrap_or_default();
            let (language, step, id) = (now.language.clone(), now.step.clone(), row.id.clone());
            ui::bare(("link", n), name.clone(), cx)
                .aria_selected(on)
                .w_full()
                .h(pt(48.))
                .px(pt(12.))
                .gap(pt(14.))
                .rounded(pt(12.))
                .when(on, |line| line.bg(look::fill_more()))
                .hover(|style| style.bg(look::fill()))
                .child(div().flex_none().child(name))
                .child(
                    ui::faint(about)
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(pt(14.)),
                )
                .child(icon(Icon::Check, pt(18.)).opacity(if on { 1. } else { 0. }))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.pick(language.clone(), step.clone(), Some(id.clone()), cx);
                }))
        });
        let lines: Vec<_> = lines.collect();
        div()
            .mx(pt(-12.))
            .flex()
            .flex_col()
            .gap(pt(2.))
            .children(lines)
    }

    /// From the lightest to the best picture.
    fn ladder(&self, found: &Shelves, now: &Now, cx: &mut Context<Self>) -> Div {
        let steps: Vec<(String, Option<u64>)> = steps(found, &now.language)
            .into_iter()
            .map(|shelf| {
                let size = match shelf.id == now.step {
                    true => now.file.size_bytes,
                    false => files(shelf, &now.language)
                        .first()
                        .and_then(|f| f.size_bytes),
                };
                (shelf.id.clone(), size)
            })
            .collect();
        let place = steps.iter().position(|(id, _)| *id == now.step);
        let names = steps
            .iter()
            .map(|(id, size)| (step_name(id).to_owned(), size.map(words::size)));
        let names = names.collect();
        let language = now.language.clone();
        let ids: Vec<String> = steps.into_iter().map(|(id, _)| id).collect();
        let this = cx.weak_entity();
        let picked = move |n: usize, _: &mut Window, cx: &mut App| {
            let (step, language) = (ids[n].clone(), language.clone());
            let _ = this.update(cx, |this, cx| {
                if this.step.as_ref() != Some(&step) {
                    this.pick(language, step, None, cx);
                }
            });
        };
        let inside = WIDTH - SIDES * 2. - 60.;
        ui::ladder("ladder", "Picture quality", names, place, inside, picked)
            .mt(pt(20.))
            .mx(pt(30.))
    }

    /// What this version means: how good, how heavy, how fast it starts.
    fn facts(&self, now: &Now) -> Div {
        let file = now.file;
        let why = match (file.recommended, file.last_used) {
            (_, true) => "The one you used",
            (true, _) => "KK’s choice",
            _ => origin(file.origin),
        };
        let (start, people) = starts(file);
        let fact = |strong: String, small: String| {
            div()
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .text_size(pt(19.))
                        .line_height(relative(1.3))
                        .font_weight(FontWeight::BOLD)
                        .truncate()
                        .child(strong),
                )
                .child(ui::faint(small).text_size(pt(14.)).truncate())
        };
        let size = file.size_bytes.map(words::size);
        div()
            .mt(pt(14.))
            .flex()
            .gap(pt(16.))
            .child(fact(step_name(&now.step).to_owned(), why.to_owned()))
            .child(fact(
                size.unwrap_or_else(|| "Size unknown".to_owned()),
                sound(file).to_owned(),
            ))
            .child(fact(start, people))
    }

    fn others(
        &self,
        found: &Shelves,
        now: &Now,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        // By their names, two copies of a film are two files.
        let listed = match prefs(cx).on(prefs::FILE_NAMES) {
            true => all_files,
            false => files,
        };
        let shelf = found.shelves.iter().find(|shelf| shelf.id == now.step);
        let files = shelf.map(|shelf| sorted(listed(shelf, &now.language), self.sort));
        let files = files.unwrap_or_default();
        let others = files.len().saturating_sub(1);
        let name = step_name(&now.step);
        let label = match (now.step.as_str(), others) {
            (UNKNOWN, _) => format!("{} files with no details", files.len()),
            (_, 0) => "Only one file".to_owned(),
            (_, 1) => format!("1 other in {name}"),
            (_, others) => format!("{others} others in {name}"),
        };
        let arrow = if self.open { Icon::Down } else { Icon::Right };
        let this = cx.weak_entity();
        let sort = Choices::new("sort", SORTS, Some(self.sort), move |n, _, cx| {
            let _ = this.update(cx, |this, cx| {
                this.sort = n;
                this.back_to_top(cx);
            });
        })
        .groove()
        .small();
        let unknown = found.shelves.iter().find(|shelf| shelf.id == UNKNOWN);
        let unknown = unknown.map_or(0, |shelf| listed(shelf, &now.language).len());
        let language = now.language.clone();
        let quiet = |id: &'static str, name: String| {
            ui::bare(id, name.clone(), cx)
                .h(pt(34.))
                .rounded(pt(8.))
                .text_size(pt(14.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(look::dim())
                .hover(|style| style.text_color(look::ink()))
                .child(name)
        };
        let aside = match (self.open, now.step == UNKNOWN) {
            (false, true) => Some(
                quiet("known", "Back to qualities".to_owned())
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.step = None;
                        this.file = None;
                        cx.notify();
                    }))
                    .into_any_element(),
            ),
            (false, false) if unknown > 0 => Some(
                quiet("unknown", format!("{unknown} with no details"))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.pick(language.clone(), UNKNOWN.to_owned(), None, cx);
                        this.open = true;
                    }))
                    .into_any_element(),
            ),
            (true, _) => Some(sort.into_any_element()),
            _ => None,
        };
        div()
            .mt(pt(12.))
            .child(
                div()
                    .h(pt(38.))
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        ui::bare("others", label.clone(), cx)
                            .aria_expanded(self.open)
                            .h(pt(34.))
                            .pr(pt(8.))
                            .gap(pt(4.))
                            .rounded(pt(8.))
                            .child(icon(arrow, pt(18.)).opacity(0.7))
                            .child(label)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.open = !this.open;
                                this.back_to_top(cx);
                            })),
                    )
                    .children(aside),
            )
            .when(self.open, |others| {
                others.child(self.files(&files, now, window, cx))
            })
    }

    fn files(&self, files: &[&Row], now: &Now, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let names = prefs(cx).on(prefs::FILE_NAMES);
        // With their names, all of them are in one list that scrolls.
        let count = if names { files.len().max(1) } else { PAGE };
        let pages = files.len().div_ceil(count).max(1);
        let page = self.page.min(pages - 1);
        let lines = files.iter().skip(page * count).take(count).enumerate();
        let lines: Vec<_> = lines
            .map(|(n, row)| {
                let on = row.id == now.file.id;
                let what = about(row, names);
                let people = match row.seeders {
                    Some(1) => "1 person".to_owned(),
                    Some(count) => format!("{count} people"),
                    None if row.kind == SourceKind::Torrent => "Not counted".to_owned(),
                    None => String::new(),
                };
                let cell = |width: f32, text: String| {
                    ui::faint(text).flex_none().w(pt(width)).text_right()
                };
                let words = div().flex_1().min_w_0().child(what.clone());
                let (language, step, id) = (now.language.clone(), now.step.clone(), row.id.clone());
                ui::bare(("file", n), what, cx)
                    .aria_selected(on)
                    .w_full()
                    .px(pt(10.))
                    .gap(pt(12.))
                    .rounded(pt(11.))
                    .text_size(pt(14.5))
                    .map(|line| match names {
                        // The size stays beside the first line of a long name.
                        true => line.py(pt(10.)).items_start(),
                        false => line.h(pt(40.)),
                    })
                    .when(on, |line| line.bg(look::fill_more()))
                    .hover(|style| style.bg(look::fill()))
                    .child(match names {
                        true => words.whitespace_normal(),
                        false => words.truncate(),
                    })
                    .child(cell(
                        78.,
                        row.size_bytes.map(words::size).unwrap_or_default(),
                    ))
                    .child(cell(92., people))
                    .child(icon(Icon::Check, pt(18.)).opacity(if on { 1. } else { 0. }))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.pick(language.clone(), step.clone(), Some(id.clone()), cx);
                    }))
            })
            .collect();
        let lines = div().flex().flex_col().gap(pt(2.)).children(lines);
        let room = window.viewport_size().height / pts(1., window);
        let lines = match names {
            true => ui::scrolling("all-files", &self.scroll, window, cx)
                .max_h(pt((room - AROUND).clamp(LONG.0, LONG.1)))
                .child(lines)
                .into_any_element(),
            false => lines.into_any_element(),
        };
        let quiet = |id: &'static str, name: String| {
            ui::bare(id, name, cx)
                .h(pt(38.))
                .px(pt(10.))
                .rounded(pt(11.))
                .text_size(pt(14.))
                .text_color(look::dim())
                .hover(|style| style.text_color(look::ink()))
        };
        let next = match page + 1 < pages {
            true => format!("Next {}", PAGE.min(files.len() - (page + 1) * PAGE)),
            false => "Back to the first ones".to_owned(),
        };
        let next = (pages > 1).then(|| {
            quiet("next-files", next.clone())
                .child(format!("{next} · {} of {pages}", page + 1))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.page = if page + 1 < pages { page + 1 } else { 0 };
                    cx.notify();
                }))
        });
        let says = match names {
            true => "Hide full names",
            false => "Show full names",
        };
        let named = files.iter().any(|row| row.filename.is_some());
        let named = named.then(|| {
            quiet("full-names", says.to_owned())
                .child(says)
                .on_click(cx.listener(move |this, _, _, cx| {
                    prefs::set(cx, prefs::FILE_NAMES, Some(json!(!names)));
                    this.back_to_top(cx);
                }))
        });
        div().mx(pt(-10.)).mt(pt(4.)).child(lines).child(
            div()
                .flex()
                .child(div().flex_1().flex().children(next))
                .children(named),
        )
    }
}

/// Between the glass and what is on it.
const SIDES: f32 = 26.;

/// Under the versions, when nothing plays until the user has chosen.
pub fn play_button(
    says: String,
    cx: &App,
    play: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Div {
    div()
        .px(pt(SIDES))
        .pb(pt(22.))
        .child(ui::go("play-version", Icon::PlayFull, says, cx).on_click(play))
}

/// The best link first. Addons also write their notices as links: those have no quality.
fn links(found: &Shelves) -> Vec<&Row> {
    let rows = found.shelves.iter().flat_map(|shelf| &shelf.sources);
    let rows: Vec<&Row> = rows.filter(|row| row.problem.is_none()).collect();
    match rows.iter().any(|row| row.height.is_some()) {
        true => rows.into_iter().filter(|r| r.height.is_some()).collect(),
        false => rows,
    }
}

/// From the lightest to the best.
pub const STEPS: [(&str, &str); 8] = [
    ("low", "Small"),
    ("720", "720p"),
    ("1080", "1080p"),
    ("1080_hdr", "1080p HDR"),
    ("2160", "4K"),
    ("2160_hdr", "4K HDR"),
    ("4320", "8K"),
    ("4320_hdr", "8K HDR"),
];

fn step_name(id: &str) -> &'static str {
    let known = STEPS.iter().find(|(known, _)| *known == id);
    known.map_or("No details", |(_, name)| name)
}

/// The shelves that have something in this language, on the slider.
fn steps<'a>(found: &'a Shelves, language: &str) -> Vec<&'a Shelf> {
    let shelf = |id: &str| found.shelves.iter().find(|shelf| shelf.id == id);
    STEPS
        .iter()
        .filter_map(|(id, _)| shelf(id))
        .filter(|shelf| !files(shelf, language).is_empty())
        .collect()
}

/// What can be played in this language, the best first.
fn all_files<'a>(shelf: &'a Shelf, language: &str) -> Vec<&'a Row> {
    shelf
        .sources
        .iter()
        .filter(|row| row.problem.is_none())
        .filter(|row| row.languages.iter().any(|spoken| spoken == language))
        .collect()
}

/// The same, where the same film copied by ten people is there once: same size, same origin, same
/// sound.
fn files<'a>(shelf: &'a Shelf, language: &str) -> Vec<&'a Row> {
    let mut seen = HashSet::new();
    all_files(shelf, language)
        .into_iter()
        .filter(|row| {
            let Some(size) = row.size_bytes else {
                return true;
            };
            let kin = (size / 20_000_000, row.origin, row.audio.first().copied());
            seen.insert(kin) || row.recommended
        })
        .collect()
}

fn sorted(mut files: Vec<&Row>, sort: usize) -> Vec<&Row> {
    match sort {
        1 => files.sort_by_key(|row| row.size_bytes.unwrap_or(u64::MAX)),
        2 => files.sort_by_key(|row| std::cmp::Reverse(row.seeders)),
        _ => {}
    }
    files
}

/// Each language with how many files it has: those of the user first, then the most common.
fn languages(found: &Shelves) -> Vec<(String, usize)> {
    let mut count: BTreeMap<&String, usize> = BTreeMap::new();
    let rows = found.shelves.iter().flat_map(|shelf| &shelf.sources);
    for row in rows.filter(|row| row.problem.is_none()) {
        for language in &row.languages {
            *count.entry(language).or_default() += 1;
        }
    }
    let wanted = |language: &String| {
        let place = found.choices.iter().position(|c| c.language == *language);
        place.unwrap_or(usize::MAX)
    };
    let mut list: Vec<(String, usize)> = count
        .into_iter()
        .map(|(language, count)| (language.clone(), count))
        .collect();
    list.sort_by_key(|(language, count)| (wanted(language), std::cmp::Reverse(*count)));
    list
}

fn origin(origin: Option<Origin>) -> &'static str {
    match origin {
        Some(Origin::BlurayRemux) => "Blu-ray copy",
        Some(Origin::Bluray) => "Blu-ray",
        Some(Origin::WebDl | Origin::Webrip | Origin::Hdrip) => "Web",
        Some(Origin::Dvdrip) => "DVD",
        Some(Origin::Hdtv) => "TV",
        Some(Origin::Screener | Origin::Telecine | Origin::Telesync | Origin::Cam) => {
            "Filmed in a cinema"
        }
        None => "Source unknown",
    }
}

fn sound(row: &Row) -> &'static str {
    match row.audio.first() {
        Some(Audio::Atmos) => "Dolby Atmos",
        Some(Audio::TrueHd) => "Dolby TrueHD",
        Some(Audio::DtsX) => "DTS:X",
        Some(Audio::DtsHdMa | Audio::DtsHd) => "DTS-HD",
        Some(Audio::Dts) => "DTS",
        Some(Audio::Flac | Audio::Pcm) => "Lossless",
        Some(Audio::DdPlus) => "Dolby Digital+",
        Some(Audio::Dd) => "Dolby Digital",
        Some(Audio::Opus | Audio::Aac | Audio::Mp3) => "Stereo",
        None => "Standard sound",
    }
}

/// What a line of the list says: the name of the file when the user wants it, else its sound and
/// where it comes from.
fn about(row: &Row, names: bool) -> String {
    let name = row.filename.clone().filter(|_| names);
    name.unwrap_or_else(|| {
        let what = [
            (!row.audio.is_empty()).then(|| sound(row)),
            row.origin.map(|from| origin(Some(from))),
        ];
        let what: Vec<&str> = what.into_iter().flatten().collect();
        match what.is_empty() {
            true => "Few details".to_owned(),
            false => what.join(", "),
        }
    })
}

/// How soon it starts, and why.
fn starts(row: &Row) -> (String, String) {
    let (start, why) = match (row.ready, row.seeders) {
        (Some(true), _) => ("Starts at once", "Ready".to_owned()),
        _ if row.kind != SourceKind::Torrent => ("Starts fast", "Direct link".to_owned()),
        (_, None) => ("Start unknown", "People not counted".to_owned()),
        (_, Some(0)) => ("Will not start", "Nobody shares it now".to_owned()),
        (_, Some(1)) => ("Can be slow", "1 person shares it".to_owned()),
        (_, Some(count @ 2..=4)) => ("Can be slow", format!("{count} people share it")),
        (_, Some(count @ 5..=19)) => ("A few seconds", format!("{count} people share it")),
        (_, Some(count)) => ("Starts fast", format!("{count} people share it")),
    };
    (start.to_owned(), why)
}

impl Render for Versions {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.weak_entity();
        let again = move |_: &mut Window, cx: &mut App| {
            let _ = this.update(cx, |this, cx| {
                this.shelves = Loaded::Waiting;
                this.load(TIMES, Duration::ZERO, cx);
            });
        };
        let page = div()
            .w(pt(WIDTH))
            .px(pt(SIDES))
            .py(pt(22.))
            .flex()
            .flex_col();
        let shelves = std::mem::take(&mut self.shelves);
        let page = match &shelves {
            Loaded::Waiting => page.child(ui::faint("Looking…")),
            Loaded::Failed(error) => page.child(ui::failed(error, again, cx)),
            Loaded::Ready(found) => match self.now(found) {
                Some(now) if self.request.r#type == SPORT => {
                    page.child(self.links(found, &now, cx))
                }
                Some(now) => page
                    .child(self.languages(found, &now, cx))
                    .child(self.ladder(found, &now, cx))
                    .when(!self.open, |page| page.child(self.facts(&now)))
                    .child(self.others(found, &now, window, cx)),
                None => page.child(ui::faint(nothing(found))),
            },
        };
        let looking = shelves.ready().is_some_and(|found| !found.complete);
        self.shelves = shelves;
        page.when(looking, |page| {
            page.child(ui::faint("Still looking…").mt(pt(6.)).text_size(pt(13.5)))
        })
    }
}

/// Why no version can be played.
fn nothing(found: &Shelves) -> String {
    let mut rows = found.shelves.iter().flat_map(|shelf| &shelf.sources);
    match rows.find_map(|row| row.problem) {
        Some(problem) => words::error(&Error::new(problem, "")),
        None if found.complete => "No addon has this video.".to_owned(),
        None => "Looking…".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    fn row(id: &str, language: &str, size: u64, seeders: u32, problem: bool) -> Row {
        Row {
            id: id.to_owned(),
            kind: SourceKind::Torrent,
            addon_names: Vec::new(),
            height: Some(1080),
            hdr: Vec::new(),
            origin: Some(Origin::WebDl),
            codec: None,
            audio: vec![Audio::DdPlus],
            channels: None,
            languages: vec![language.to_owned()],
            size_bytes: Some(size),
            seeders: Some(seeders),
            ready: None,
            pack: false,
            filename: None,
            recommended: false,
            last_used: false,
            problem: problem.then_some(film_core::error::Code::DebridMissing),
        }
    }

    fn shelf(id: &str, sources: Vec<Row>) -> Shelf {
        Shelf {
            id: id.to_owned(),
            height: None,
            hdr: false,
            smallest_bytes: None,
            largest_bytes: None,
            ready: 0,
            sources,
        }
    }

    #[test]
    fn a_language_only_has_its_own_steps_and_each_file_once() {
        let found = Shelves {
            complete: true,
            choices: Vec::new(),
            shelves: vec![
                shelf("2160_hdr", vec![row("a", "fr", 9_000_000_000, 3, true)]),
                shelf(
                    "1080",
                    vec![
                        row("b", "en", 2_000_000_000, 30, false),
                        row("c", "en", 2_001_000_000, 10, false),
                        row("d", "fr", 1_000_000_000, 5, false),
                        row("e", "en", 900_000_000, 90, false),
                    ],
                ),
                shelf("720", vec![row("f", "en", 700_000_000, 1, false)]),
            ],
            filters: Default::default(),
            hidden: 0,
            duplicates: 0,
            problems: Vec::new(),
        };
        let ids = |rows: Vec<&Row>| rows.iter().map(|row| row.id.clone()).collect::<Vec<_>>();
        let names = |language| {
            let steps = steps(&found, language).into_iter();
            steps.map(|shelf| step_name(&shelf.id)).collect::<Vec<_>>()
        };
        assert_eq!(names("en"), ["720p", "1080p"]);
        assert_eq!(names("fr"), ["1080p"]);
        let english = files(&found.shelves[1], "en");
        assert_eq!(ids(english.clone()), ["b", "e"]);
        let named = all_files(&found.shelves[1], "en");
        assert_eq!(ids(named), ["b", "c", "e"], "each name counts");
        assert_eq!(ids(sorted(english.clone(), 1)), ["e", "b"]);
        assert_eq!(ids(sorted(english, 2)), ["e", "b"]);
        assert_eq!(ids(links(&found)), ["b", "c", "d", "e", "f"]);
        assert_eq!(
            languages(&found),
            [("en".to_owned(), 4), ("fr".to_owned(), 1)]
        );
    }

    #[test]
    fn a_file_says_its_whole_name_only_when_asked() {
        let mut file = row("a", "en", 2_000_000_000, 3, false);
        assert_eq!(about(&file, true), "Dolby Digital+, Web", "it has no name");
        let name = "A.Very.Long.Name.".repeat(9);
        file.filename = Some(name.clone());
        assert_eq!(about(&file, true), name);
        assert_eq!(about(&file, false), "Dolby Digital+, Web");
        (file.filename, file.origin) = (None, None);
        file.audio.clear();
        assert_eq!(about(&file, true), "Few details");
    }
}
