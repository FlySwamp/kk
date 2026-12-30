//! Movies, series, matches and teams by their name. Nothing written yet: the genres.

use std::time::Duration;

use film_core::catalog::content::{SPORT, SearchResults};
use film_core::error::Result;
use film_core::events::Event;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

use crate::engine::{Loaded, ask, on_change};
use crate::glass::Choices;
use crate::look;
use crate::pages::browse::{self, Genre};
use crate::ui::{self, Card, EDGE, Grid, Scroll, TOP, pt};

/// The user is still typing.
const PAUSE: Duration = Duration::from_millis(300);

const KINDS: [(&str, Option<&str>); 4] = [
    ("All", None),
    ("Movies", Some("movie")),
    ("Series", Some("series")),
    ("Sport", Some(SPORT)),
];

pub struct Search {
    input: Entity<InputState>,
    kind: usize,
    query: String,
    /// Nothing while the query is too short.
    results: Option<Loaded<SearchResults>>,
    grid: Entity<Grid>,
    scroll: Entity<Scroll>,
    genres: Vec<Genre>,
    asking: Task<()>,
    _asking_genres: Task<()>,
    _watching: [Subscription; 2],
}

impl Search {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Movies, series, matches"));
        input.update(cx, |input, cx| input.focus(window, cx));
        let typing = cx.subscribe(&input, |this, _, event, cx| match event {
            InputEvent::Change => this.typed(Some(PAUSE), cx),
            InputEvent::PressEnter { .. } => this.typed(None, cx),
            _ => {}
        });
        let changes = on_change(cx, |this, event, cx| {
            let ours = matches!(event, Event::AddonsChanged | Event::Resync);
            if ours && this.results.is_some() {
                this.send(cx);
            }
        });
        let genres = ask(
            cx,
            |core| async move { core.home().await },
            |this: &mut Self, home, _| {
                let Ok(home) = home else { return };
                let titles = home.home.rows.iter().flat_map(|row| &row.items);
                this.genres = browse::genres_of(titles.map(|item| &item.title));
            },
        );
        Self {
            input,
            kind: 0,
            query: String::new(),
            results: None,
            grid: cx.new(|_| Grid::new()),
            scroll: cx.new(|_| Scroll::default()),
            genres: Vec::new(),
            asking: Task::ready(()),
            _asking_genres: genres,
            _watching: [typing, changes],
        }
    }

    fn typed(&mut self, pause: Option<Duration>, cx: &mut Context<Self>) {
        self.query = self.input.read(cx).value().trim().to_owned();
        cx.notify();
        if self.query.chars().count() < 2 {
            self.results = None;
            self.asking = Task::ready(());
            return;
        }
        // What is on screen stays until the next answer: nothing blinks at each letter.
        self.results.get_or_insert_default();
        match pause {
            None => self.send(cx),
            Some(pause) => {
                self.asking = cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(pause).await;
                    let _ = this.update(cx, |this, cx| this.send(cx));
                });
            }
        }
    }

    fn send(&mut self, cx: &mut Context<Self>) {
        let (query, kind) = (self.query.clone(), KINDS[self.kind].1);
        self.asking = ask(
            cx,
            move |core| async move { core.search(&query, kind).await },
            Self::answered,
        );
    }

    fn answered(&mut self, answer: Result<SearchResults>, cx: &mut Context<Self>) {
        if let Ok(found) = &answer {
            let cards = found.items.iter().cloned().map(Card::from).collect();
            self.grid.update(cx, |grid, cx| grid.set(cards, cx));
            self.scroll.update(cx, |scroll, _| scroll.reset());
        }
        self.results.get_or_insert_default().settle(answer);
    }
}

impl Render for Search {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        look::follow(None, cx);
        let this = cx.weak_entity();
        let kinds = Choices::new(
            "search-kinds",
            KINDS.map(|(name, _)| name),
            Some(self.kind),
            move |n, _, cx| {
                let _ = this.update(cx, |this, cx| {
                    if this.kind != n {
                        this.kind = n;
                        this.typed(None, cx);
                    }
                });
            },
        )
        .groove();
        let search = cx.weak_entity();
        let again = move |_: &mut Window, cx: &mut App| {
            let _ = search.update(cx, |this, cx| {
                this.results = Some(Loaded::Waiting);
                this.typed(None, cx);
            });
        };
        let before = TOP + 76. + 60.;
        let offset = self.scroll.read(cx).offset();
        let content = match &self.results {
            None => match self.genres.is_empty() {
                true => div(),
                // The row begins at the edge of the window by itself.
                false => div().mx(pt(-EDGE)).child(browse::genres(
                    "search-genres",
                    &self.genres,
                    window,
                    cx,
                )),
            },
            Some(Loaded::Waiting) => div().child(ui::waiting(cx)),
            Some(Loaded::Failed(error)) => div().child(ui::failed(error, again, cx)),
            Some(Loaded::Ready(found)) if found.items.is_empty() => div()
                .child(ui::faint(format!("Nothing called “{}”", self.query)).text_size(pt(16.))),
            Some(Loaded::Ready(_)) => {
                div().child(ui::grid(&self.grid, &self.scroll, before, window, cx))
            }
        };
        let page = ui::scrolling("search", &self.scroll, window, cx)
            .size_full()
            .px(pt(EDGE))
            .child(
                div()
                    .flex_none()
                    .h(pt(before))
                    .pt(pt(TOP))
                    .child(
                        ui::field(&self.input, "search-box", true)
                            .h(pt(60.))
                            .px(pt(24.))
                            .rounded(pt(20.))
                            .text_size(pt(22.)),
                    )
                    .when(self.results.is_some(), |head| {
                        head.child(div().mt(pt(16.)).flex().child(kinds))
                    }),
            )
            .child(content)
            .child(div().flex_none().h(pt(48.)));
        div()
            .size_full()
            .relative()
            .child(page)
            .child(ui::top_edge(offset, window, cx))
    }
}
