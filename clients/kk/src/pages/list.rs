//! What the user kept, what they began, what they watched, and the episodes that come.

use std::collections::HashSet;

use film_core::Core;
use film_core::catalog::content::Title;
use film_core::error::{Error, Result};
use film_core::events::Event;
use film_core::watching::lists::{Continue, HistoryItem, LibraryItem};
use film_core::watching::releases::Release;
use gpui_kit::*;

use crate::engine::{ask, on_change, tell};
use crate::glass::Choices;
use crate::icons::Icon;
use crate::look;
use crate::pictures::picture as picture_of;
use crate::prefs::{self, prefs};
use crate::shell;
use crate::ui::{self, Card, EDGE, Grid, NearEnd, Scroll, TOP, pt, pts};
use crate::words;

#[derive(Clone, Copy, PartialEq)]
enum Tab {
    ToWatch,
    InProgress,
    Watched,
    Calendar,
}

const TABS: [(&str, Tab); 4] = [
    ("To watch", Tab::ToWatch),
    ("In progress", Tab::InProgress),
    ("Watched", Tab::Watched),
    ("Calendar", Tab::Calendar),
];

enum Rows {
    ToWatch(Vec<LibraryItem>),
    InProgress(Vec<Continue>),
    Watched(Vec<HistoryItem>),
    Calendar(Vec<Release>),
}

impl Rows {
    fn len(&self) -> usize {
        match self {
            Rows::ToWatch(items) => items.len(),
            Rows::InProgress(items) => items.len(),
            Rows::Watched(items) => items.len(),
            Rows::Calendar(items) => items.len(),
        }
    }

    fn append(&mut self, more: Rows) {
        match (self, more) {
            (Rows::ToWatch(items), Rows::ToWatch(more)) => items.extend(more),
            (Rows::Watched(items), Rows::Watched(more)) => items.extend(more),
            _ => {}
        }
    }
}

/// Pages from `cursor` on, until there are `want` rows or no page is left.
async fn fetch(
    core: Core,
    tab: Tab,
    mut cursor: Option<String>,
    want: usize,
) -> Result<(Rows, Option<String>)> {
    Ok(match tab {
        Tab::ToWatch => {
            let mut items = Vec::new();
            loop {
                let page = core.library(None, cursor.as_deref(), None).await?;
                items.extend(page.items.into_iter().filter(|item| !item.watched));
                cursor = page.next_cursor;
                if cursor.is_none() || items.len() >= want {
                    break (Rows::ToWatch(items), cursor);
                }
            }
        }
        Tab::Watched => {
            let mut items = Vec::new();
            loop {
                let page = core.history(cursor.as_deref(), None).await?;
                items.extend(page.items);
                cursor = page.next_cursor;
                if cursor.is_none() || items.len() >= want {
                    break (Rows::Watched(items), cursor);
                }
            }
        }
        Tab::InProgress => (Rows::InProgress(core.continue_watching(None).await?), None),
        Tab::Calendar => (Rows::Calendar(core.calendar(None, None).await?), None),
    })
}

pub struct List {
    tab: Tab,
    rows: Option<Rows>,
    cursor: Option<String>,
    grid: Entity<Grid>,
    scroll: Entity<Scroll>,
    loading: bool,
    error: Option<Error>,
    asking: Task<()>,
    _near_end: Subscription,
    _changes: Subscription,
}

impl List {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let changes = on_change(cx, |this, event, cx| {
            if matches!(
                event,
                Event::LibraryChanged
                    | Event::WatchingChanged { .. }
                    | Event::NewEpisodes { .. }
                    | Event::Resync
            ) {
                this.reload(cx);
            }
        });
        let (grid, near_end) = Self::grid(cx);
        let mut list = Self {
            tab: Tab::ToWatch,
            rows: None,
            cursor: None,
            grid,
            scroll: cx.new(|_| Scroll::default()),
            loading: false,
            error: None,
            asking: Task::ready(()),
            _near_end: near_end,
            _changes: changes,
        };
        list.reload(cx);
        list
    }

    fn grid(cx: &mut Context<Self>) -> (Entity<Grid>, Subscription) {
        let grid = cx.new(|_| Grid::new());
        let near_end = cx.subscribe(&grid, |this, _, _: &NearEnd, cx| {
            // After a failure, only the button asks again.
            if this.error.is_none() {
                this.load_more(cx);
            }
        });
        (grid, near_end)
    }

    fn choose(&mut self, tab: Tab, cx: &mut Context<Self>) {
        if self.tab == tab {
            return;
        }
        self.tab = tab;
        self.rows = None;
        self.cursor = None;
        self.scroll.update(cx, |scroll, _| scroll.reset());
        self.grid.update(cx, |grid, cx| grid.set(Vec::new(), cx));
        self.reload(cx);
    }

    /// From the start, as far as what is on screen.
    fn reload(&mut self, cx: &mut Context<Self>) {
        let want = self.rows.as_ref().map_or(0, Rows::len).max(1);
        self.load(None, want, false, cx);
    }

    fn load_more(&mut self, cx: &mut Context<Self>) {
        if !self.loading && self.cursor.is_some() {
            self.load(self.cursor.clone(), 1, true, cx);
        }
    }

    fn load(&mut self, from: Option<String>, want: usize, more: bool, cx: &mut Context<Self>) {
        self.loading = true;
        self.error = None;
        let tab = self.tab;
        self.asking = ask(
            cx,
            move |core| fetch(core, tab, from, want),
            move |this, answer, cx| this.loaded(answer, more, cx),
        );
        cx.notify();
    }

    fn loaded(
        &mut self,
        answer: Result<(Rows, Option<String>)>,
        more: bool,
        cx: &mut Context<Self>,
    ) {
        self.loading = false;
        let (rows, cursor) = match answer {
            Ok(answer) => answer,
            Err(error) => {
                self.error = Some(error);
                return;
            }
        };
        self.cursor = cursor;
        match &mut self.rows {
            Some(shown) if more => shown.append(rows),
            _ => self.rows = Some(rows),
        }
        if let Some(Rows::Watched(items)) = &mut self.rows {
            // A video opened ten times is there once: the last time.
            let mut seen = HashSet::new();
            items.retain(|item| seen.insert(item.video_id.clone()));
        }
        let cards = match &self.rows {
            Some(Rows::ToWatch(items)) => items
                .iter()
                .map(|item| Card {
                    note: item.started.then(|| "Started".to_owned()),
                    ..Card::from(item.title.clone())
                })
                .collect(),
            Some(Rows::InProgress(items)) => items
                .iter()
                .map(|item| Card {
                    action: Some(item.action.clone()),
                    ..Card::from(item.title.clone())
                })
                .collect(),
            _ => return,
        };
        self.grid.update(cx, |grid, cx| grid.set(cards, cx));
    }

    fn content(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(rows) = &self.rows else {
            return match self.error {
                Some(_) => div().into_any_element(),
                None => ui::waiting(cx),
            };
        };
        if rows.len() == 0 {
            let empty = match self.tab {
                Tab::ToWatch => "Nothing here yet",
                Tab::InProgress => "Nothing in progress",
                Tab::Watched => "Nothing watched yet",
                Tab::Calendar => "No episode is coming",
            };
            return ui::faint(empty).text_size(pt(16.)).into_any_element();
        }
        match rows {
            Rows::ToWatch(_) | Rows::InProgress(_) => {
                ui::grid(&self.grid, &self.scroll, BEFORE, window, cx).into_any_element()
            }
            Rows::Watched(items) => self.lines(items.len(), window, cx, |n, window, cx| {
                watched(n, &items[n], window, cx)
            }),
            Rows::Calendar(items) => self.lines(items.len(), window, cx, |n, window, cx| {
                coming(n, &items[n], window, cx)
            }),
        }
    }

    /// Lines of one height: only those on screen are drawn.
    fn lines(
        &self,
        count: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
        line: impl Fn(usize, &mut Window, &mut App) -> Div,
    ) -> AnyElement {
        let one = f32::from(ui::pts(1., window));
        let top = self.scroll.read(cx).offset() / one - BEFORE;
        let room = f32::from(window.viewport_size().height) / one;
        let shown = ui::on_screen(top, room, LINE, count);
        if shown.end >= count {
            self.grid.update(cx, |_, cx| cx.emit(NearEnd));
        }
        let lines: Vec<_> = shown
            .map(|n| {
                let line = line(n, window, cx);
                line.absolute().top(pt(LINE * n as f32)).left_0().w_full()
            })
            .collect();
        div()
            .relative()
            .flex_none()
            .w_full()
            .max_w(pt(980.))
            .h(pt(LINE * count as f32))
            .children(lines)
            .into_any_element()
    }
}

/// The heading and the tabs are above what scrolls.
const BEFORE: f32 = TOP + 128.;
const LINE: f32 = 92.;

/// A picture, two lines of words, and what can be done at the end.
fn line(
    id: SharedString,
    title: &Title,
    still: Option<&str>,
    words: [String; 2],
    window: &mut Window,
    cx: &mut App,
) -> Div {
    let picture = still
        .or(title.background_small.as_deref())
        .or(title.background.as_deref());
    let picture = picture.and_then(|url| picture_of(url, pts(136., window), window, cx));
    let [first, second] = words;
    let (route, name) = (ui::route(title), title.name.clone());
    div().h(pt(LINE)).py(pt(5.)).child(
        ui::bare(id, name, cx)
            .size_full()
            .p(pt(8.))
            .gap(pt(18.))
            .rounded(pt(18.))
            .hover(|style| style.bg(look::fill()))
            .child(
                div()
                    .relative()
                    .flex_none()
                    .w(pt(117.))
                    .h(pt(66.))
                    .rounded(pt(10.))
                    .bg(look::fill())
                    .children(picture.map(|picture| ui::cover(picture, pts(10., window)))),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(div().text_size(pt(16.)).truncate().child(first))
                    .child(ui::faint(second).font_weight(FontWeight::MEDIUM).truncate()),
            )
            .on_click(move |_, window, cx| shell::go(route.clone(), window, cx)),
    )
}

fn joined(parts: [String; 3]) -> String {
    let parts = parts.into_iter().filter(|part| !part.is_empty());
    parts.collect::<Vec<_>>().join(" · ")
}

fn watched(n: usize, item: &HistoryItem, window: &mut Window, cx: &mut App) -> Div {
    let how_far = match item.finished {
        true => "Finished".to_owned(),
        false => {
            let (at, of) = (item.position_ms, item.duration_ms);
            format!("{} of {}", words::clock(at), words::clock(of))
        }
    };
    let (kind, id) = (item.title.r#type.clone(), item.title.id.clone());
    let words = [
        item.title.name.clone(),
        joined([
            words::episode(item.season, item.episode),
            words::date(item.at),
            how_far,
        ]),
    ];
    let remove = ui::tool(
        ("remove", n),
        Icon::Trash,
        "Remove from what I watched",
        20.,
        cx,
    )
    .on_click(move |_, _, cx| {
        cx.stop_propagation();
        let (kind, id) = (kind.clone(), id.clone());
        tell(
            cx,
            |core| async move { core.forget_title(&kind, &id).await },
        );
    });
    let id = SharedString::from(format!("watched-{n}"));
    line(id, &item.title, None, words, window, cx).child(
        div()
            .absolute()
            .right(pt(16.))
            .top(pt(LINE / 2. - 22.))
            .child(remove),
    )
}

fn coming(n: usize, release: &Release, window: &mut Window, cx: &mut App) -> Div {
    let episode = &release.episode;
    let words = [
        release.title.name.clone(),
        joined([
            words::episode(episode.season, episode.episode),
            episode.name.clone(),
            String::new(),
        ]),
    ];
    let day = episode.released_at.map(words::date).unwrap_or_default();
    let id = SharedString::from(format!("coming-{n}"));
    // Nobody saw it yet: the picture of the series instead.
    let hide = prefs(cx).on(prefs::HIDE_UNSEEN);
    let still = episode.thumbnail.as_deref().filter(|_| !hide);
    line(id, &release.title, still, words, window, cx).child(
        div()
            .absolute()
            .right(pt(24.))
            .top(pt(LINE / 2. - 11.))
            .font_weight(FontWeight::SEMIBOLD)
            .child(day),
    )
}

impl Render for List {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        look::follow(None, cx);
        let chosen = TABS.iter().position(|(_, tab)| *tab == self.tab);
        let this = cx.weak_entity();
        let tabs = Choices::new(
            "list-tabs",
            TABS.map(|(name, _)| name),
            chosen,
            move |n, _, cx| {
                let _ = this.update(cx, |this, cx| this.choose(TABS[n].1, cx));
            },
        )
        .groove();
        let content = self.content(window, cx);
        let list = cx.weak_entity();
        let failed = self.error.as_ref().map(|error| {
            let again = move |_: &mut Window, cx: &mut App| {
                let _ = list.update(cx, |this, cx| match this.cursor.is_some() {
                    true => this.load_more(cx),
                    false => this.reload(cx),
                });
            };
            ui::failed(error, again, cx)
        });
        let offset = self.scroll.read(cx).offset();
        div()
            .size_full()
            .relative()
            .child(
                ui::scrolling("list", &self.scroll, window, cx)
                    .size_full()
                    .px(pt(EDGE))
                    .child(
                        div()
                            .flex_none()
                            .h(pt(BEFORE))
                            .pt(pt(TOP))
                            .child(ui::heading("My list", cx))
                            .child(div().mt(pt(16.)).flex().child(tabs)),
                    )
                    .child(content)
                    .children(failed)
                    .child(div().flex_none().h(pt(48.))),
            )
            .child(ui::top_edge(offset, window, cx))
    }
}
