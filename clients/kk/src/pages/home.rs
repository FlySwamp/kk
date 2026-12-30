//! The first page: one large picture, then the rows of the user.

use std::sync::Arc;
use std::time::Duration;

use film_core::catalog::content::Title;
use film_core::catalog::home::{HomePage, Row, RowKind, RowSetting};
use film_core::error::Result;
use film_core::events::Event;
use film_core::sport::{Shape, SportEvent, Status};
use film_core::watching::lists::TitleState;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

use crate::engine::{Loaded, ask, on_change, tell};
use crate::first;
use crate::icons::Icon;
use crate::look;
use crate::pages::Section;
use crate::pages::browse::{self, Genre};
use crate::pages::sport::tile;
use crate::pictures::tones;
use crate::player::Ask;
use crate::prefs::{self, prefs};
use crate::shell::{self, Route};
use crate::ui::{self, Backdrop, Card, EDGE, Scroll, Shelf, TOP, pt, pts};
use crate::words;

/// How many titles take turns as the large picture.
const FEATURED: usize = 5;
const TOP_TEN: usize = 10;
/// Of sport, on this page.
const MATCHES: usize = 10;
/// Until tomorrow morning, in milliseconds.
const TONIGHT: i64 = 18 * 3600 * 1000;
/// Scores move.
const AGAIN: Duration = Duration::from_secs(45);
/// The genres come after this many rows.
const BEFORE_GENRES: usize = 5;

pub struct Home {
    page: Loaded<Arc<HomePage>>,
    rows: Vec<Line>,
    featured: Vec<Title>,
    tonight: Vec<SportEvent>,
    asking_sport: Task<()>,
    /// The title of the large picture, and what the user did with it.
    hero: usize,
    state: Option<TitleState>,
    backdrop: Backdrop,
    /// More than the usual number of rows.
    all: bool,
    scroll: Entity<Scroll>,
    asking: Task<()>,
    asking_state: Task<()>,
    _changes: Subscription,
}

enum Line {
    Titles(Shelf),
    Genres(Vec<Genre>),
    /// What is on, and what is on tonight.
    Sport,
}

impl Line {
    fn height(&self, cx: &App) -> f32 {
        match self {
            Self::Titles(shelf) => shelf.height(cx),
            Self::Genres(_) => browse::genres_height(cx),
            Self::Sport => ui::row_height(tile::shape(cx).1),
        }
    }

    fn draw(&self, tonight: &[SportEvent], window: &mut Window, cx: &mut App) -> Div {
        match self {
            Self::Sport => sport(tonight, window, cx),
            Self::Titles(shelf) => shelf.draw(window, cx),
            Self::Genres(genres) => browse::genres("home-genres", genres, window, cx),
        }
    }
}

impl Home {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let changes = on_change(cx, |this, event, cx| {
            let (sport, titles) = match event {
                Event::ContentUpdated { path } => (path.contains("/sport"), path == "/v1/home"),
                Event::SportChanged => (true, false),
                Event::AddonsChanged | Event::Resync => (true, true),
                _ => (false, true),
            };
            if sport {
                this.load_sport(cx);
            }
            if titles {
                this.load(cx);
                this.load_state(cx);
            }
        });
        let mut home = Self {
            page: Loaded::Waiting,
            rows: Vec::new(),
            featured: Vec::new(),
            tonight: Vec::new(),
            asking_sport: Task::ready(()),
            hero: 0,
            state: None,
            backdrop: Backdrop::default(),
            all: false,
            scroll: cx.new(|_| Scroll::default()),
            asking: Task::ready(()),
            asking_state: Task::ready(()),
            _changes: changes,
        };
        home.load(cx);
        home.load_sport(cx);
        home
    }

    fn load_sport(&mut self, cx: &mut Context<Self>) {
        self.asking_sport = ask(
            cx,
            |core| async move { core.sport_day().await },
            |this, day, cx| {
                if let Ok(day) = day {
                    this.tonight = tonight(&day.events, chrono::Utc::now().timestamp_millis());
                    this.put_sport();
                }
                this.asking_sport = cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(AGAIN).await;
                    let _ = this.update(cx, Self::load_sport);
                });
            },
        );
    }

    /// After what the user was doing, before what is suggested.
    fn put_sport(&mut self) {
        self.rows.retain(|row| !matches!(row, Line::Sport));
        let begun = |row: &Line| matches!(row, Line::Titles(shelf) if ["continue", "new_episodes"].contains(&&*shelf.id));
        let place = self.rows.iter().rposition(begun).map_or(0, |n| n + 1);
        if !self.tonight.is_empty() && !self.rows.is_empty() {
            self.rows.insert(place, Line::Sport);
        }
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        self.asking = ask(cx, |core| async move { core.home().await }, Self::loaded);
    }

    fn loaded(&mut self, page: Result<Arc<HomePage>>, cx: &mut Context<Self>) {
        crate::mark("home here");
        self.page.settle(page);
        let Some(page) = self.page.ready().cloned() else {
            return;
        };
        let rows = &page.home.rows;
        self.rows = rows.iter().map(|row| Line::Titles(shelf(row))).collect();
        let genres = browse::genres_of(rows.iter().flat_map(|row| &row.items).map(|i| &i.title));
        if genres.len() > 3 {
            let place = BEFORE_GENRES.min(self.rows.len());
            self.rows.insert(place, Line::Genres(genres));
        }
        self.put_sport();
        // The picture on screen stays while its title is still one of them.
        let shown = self.featured.get(self.hero).map(|title| title.id.clone());
        self.featured = featured(rows);
        let known = shown.and_then(|id| self.featured.iter().position(|t| t.id == id));
        self.hero = known.unwrap_or(0);
        if known.is_none() {
            self.load_state(cx);
        }
    }

    fn load_state(&mut self, cx: &mut Context<Self>) {
        let Some(title) = self.featured.get(self.hero) else {
            return;
        };
        let (kind, id) = (title.r#type.clone(), title.id.clone());
        self.asking_state = ask(
            cx,
            |core| async move { core.title_state(&kind, &id).await },
            |this, state, _| this.state = state.ok(),
        );
    }

    fn feature(&mut self, n: usize, cx: &mut Context<Self>) {
        if n != self.hero {
            self.hero = n;
            self.state = None;
            self.load_state(cx);
            cx.notify();
        }
    }

    fn play(&self, title: &Title, window: &mut Window, cx: &mut App) {
        let next = self.state.as_ref().and_then(|state| state.action.as_ref());
        let video_id = match next {
            Some(action) => action.video_id.clone(),
            None if title.r#type == "movie" => title.id.clone(),
            // Its first episode is not known yet: its page finds it.
            None => return shell::go(ui::route(title), window, cx),
        };
        let wanted = Ask {
            kind: title.r#type.clone(),
            title_id: title.id.clone(),
            video_id,
            source_id: None,
            live: false,
            name: title.name.clone(),
        };
        shell::play(wanted, window, cx);
    }

    fn buttons(&self, title: &Title, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let next = self.state.as_ref().and_then(|state| state.action.as_ref());
        let listed = self.state.as_ref().is_some_and(|state| state.in_library);
        let play = next.map_or_else(|| "Play".to_owned(), words::action);
        let (played, page) = (title.clone(), ui::route(title));
        div()
            .flex()
            .gap(pt(10.))
            .mt(pt(22.))
            .child(
                ui::go("hero-play", Icon::PlayFull, play, cx).on_click(
                    cx.listener(move |this, _, window, cx| this.play(&played, window, cx)),
                ),
            )
            .child(
                ui::pill("hero-details", "Details", window, cx)
                    .on_click(move |_, window, cx| shell::go(page.clone(), window, cx)),
            )
            .child(list_button("hero-list", title, listed, window, cx))
    }

    /// The name of the title, what it is, and what can be done with it.
    fn words(&self, title: &Title, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let prefs = prefs(cx);
        let center = prefs.word(prefs::HERO_ALIGN) == "center";
        let (as_logo, summary) = (prefs.on(prefs::HERO_LOGO), prefs.on(prefs::HERO_SUMMARY));
        let logo = title.logo.as_deref().filter(|_| as_logo);
        let logo = ui::logo(logo, 400., 104., window, cx);
        let shown = ui::eased(
            SharedString::from(format!("hero-{}", title.id)),
            0.,
            1.,
            0.5,
            window,
            cx,
        );
        let name = div().h(pt(104.)).flex().items_end();
        let name = match logo {
            Some(logo) => name.child(logo),
            None => name.child(
                div()
                    .font_family(look::display(cx))
                    .text_size(pt(52.))
                    .line_height(relative(1.02))
                    .font_weight(FontWeight::EXTRA_BOLD)
                    .line_clamp(2)
                    .text_ellipsis()
                    .child(title.name.clone()),
            ),
        };
        div()
            .opacity(shown.clamp(0., 1.))
            .w(pt(560.))
            .flex()
            .flex_col()
            .when(center, |text| text.items_center().text_center())
            .child(name)
            .child(ui::facts(title, None, cx).mt(pt(18.)))
            .children(
                title
                    .description
                    .clone()
                    .filter(|text| summary && !text.is_empty())
                    .map(|text| {
                        div()
                            .mt(pt(10.))
                            .max_w(pt(520.))
                            .text_size(pt(16.))
                            .line_height(relative(1.45))
                            .text_color(look::ink().opacity(0.88))
                            .line_clamp(2)
                            .text_ellipsis()
                            .child(text)
                    }),
            )
            .child(self.buttons(title, window, cx))
    }

    /// The small posters that change the large picture.
    fn strip(&self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let posters: Vec<_> = self
            .featured
            .iter()
            .enumerate()
            .map(|(n, title)| {
                let on = n == self.hero;
                let id = ElementId::from(("featured", n));
                let wanted = if on { 1. } else { 0. };
                let grown = ui::eased((id.clone(), "grown"), wanted, wanted, 0.45, window, cx);
                let (width, height) = (84. + 15. * grown, 126. + 22. * grown);
                let poster = title.poster.as_deref();
                let poster = poster
                    .and_then(|url| crate::pictures::picture(url, pts(99., window), window, cx));
                div()
                    .id(id)
                    .role(Role::Tab)
                    .aria_label(title.name.clone())
                    .aria_selected(on)
                    .tab_index(0)
                    .relative()
                    .flex_none()
                    .w(pt(width))
                    .h(pt(height))
                    .rounded(pt(10.))
                    .bg(look::fill())
                    .cursor_pointer()
                    .opacity(0.72 + 0.28 * grown.clamp(0., 1.))
                    .hover(|style| style.opacity(1.))
                    .focus_visible(ui::ring(cx))
                    .children(poster.map(|picture| ui::cover(picture, pts(10., window))))
                    .on_click(cx.listener(move |this, _, _, cx| this.feature(n, cx)))
            })
            .collect();
        div()
            .absolute()
            .right(pt(EDGE))
            .bottom(pt(44.))
            .flex()
            .items_end()
            .gap(pt(8.))
            .children(posters)
    }

    fn hero(&self, height: f32, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let hero = div().relative().flex_none().w_full().h(pt(height));
        let Some(title) = self.featured.get(self.hero).cloned() else {
            return hero;
        };
        let center = prefs(cx).word(prefs::HERO_ALIGN) == "center";
        let wide = window.viewport_size().width / pts(1., window) > 1180.;
        let strip = prefs(cx).on(prefs::HERO_STRIP) && !center && wide && self.featured.len() > 1;
        let words = self.words(&title, window, cx);
        hero.child(
            div()
                .absolute()
                .bottom(pt(44.))
                .left_0()
                .w_full()
                .px(pt(EDGE))
                .flex()
                .when(center, |place| place.justify_center())
                .child(words),
        )
        .when(strip, |hero| hero.child(self.strip(window, cx)))
    }

    /// The large picture and what darkens it. It stays while the rows pass over it.
    fn behind(&mut self, offset: f32, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let title = self.featured.get(self.hero);
        let url = title.and_then(|title| title.background.clone());
        look::follow(url.as_deref().and_then(|url| tones(url, cx)), cx);
        let page = look::page(cx);
        let gone = page.opacity(0.);
        let passed = (offset / f32::from(pts(420., window))).clamp(0., 1.) * 0.92;
        div()
            .absolute()
            .inset_0()
            .size_full()
            .overflow_hidden()
            .child(self.backdrop.draw(url.as_deref(), window, cx))
            .child(ui::veil(0., (page, 0.22), (gone, 0.72)))
            .child(ui::veil(0., (page.opacity(0.7), 0.24), (gone, 0.42)))
            .child(ui::veil(90., (page.opacity(0.72), 0.), (gone, 0.58)))
            .child(ui::veil(180., (black().opacity(0.55), 0.), (gone, 0.2)))
            .child(div().absolute().inset_0().bg(page.opacity(passed)))
    }

    fn rows(&self, before: f32, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let usual = prefs(cx).number(prefs::HOME_ROWS) as usize;
        let count = match self.all {
            true => self.rows.len(),
            false => usual.min(self.rows.len()),
        };
        let hidden = self.rows.len() - count;
        let one = f32::from(pts(1., window));
        let top = self.scroll.read(cx).offset() / one - before;
        let bottom = top + f32::from(window.viewport_size().height) / one;
        let mut at = 0.;
        let mut shown = Vec::new();
        for (n, row) in self.rows[..count].iter().enumerate() {
            let height = row.height(cx);
            // A little before it comes on screen, so that its pictures are there.
            if at + height > top - 200. && at < bottom + 300. {
                shown.push((n, at));
            }
            at += height;
        }
        let shown: Vec<_> = shown
            .into_iter()
            .map(|(n, at)| {
                let row = self.rows[n].draw(&self.tonight, window, cx);
                row.absolute().top(pt(at)).left_0()
            })
            .collect();
        let rows = div()
            .relative()
            .flex_none()
            .w_full()
            .h(pt(at))
            .children(shown);
        div()
            .flex_none()
            .w_full()
            .pb(pt(56.))
            .child(rows)
            .when(hidden > 0, |rows| {
                rows.child(div().px(pt(EDGE)).flex().child(
                    ui::small("more-rows", format!("Show {hidden} more rows"), cx).on_click(
                        cx.listener(|this, _, _, cx| {
                            this.all = true;
                            cx.notify();
                        }),
                    ),
                ))
            })
    }
}

/// What deserves to be seen today: live first, then the best that begins before tomorrow morning.
fn tonight(events: &[SportEvent], now: i64) -> Vec<SportEvent> {
    let soon = |event: &&SportEvent| match event.status {
        Status::Live => event.rank > 60.,
        Status::Planned => event.starts_at.is_some_and(|at| at < now + TONIGHT),
        Status::Over => false,
    };
    let known = |event: &&SportEvent| !matches!(event.shape, Shape::Show);
    let mut best: Vec<&SportEvent> = events.iter().filter(soon).filter(known).collect();
    best.sort_by(|a, b| b.rank.total_cmp(&a.rank));
    best.into_iter().take(MATCHES).cloned().collect()
}

fn sport(events: &[SportEvent], window: &mut Window, cx: &mut App) -> Div {
    let hide = prefs(cx).on(prefs::HIDE_SCORES);
    let shape = tile::shape(cx);
    let draw = |n: usize, window: &mut Window, cx: &mut App| {
        let event = &events[n];
        let id = ElementId::from(SharedString::from(format!("tonight-{}", event.id)));
        let to = event.id.clone();
        let open = move |window: &mut Window, cx: &mut App| {
            shell::go(Route::Match(to.clone()), window, cx);
        };
        tile::tile(id, event, hide, open, window, cx).into_any_element()
    };
    let rail = ui::rail(
        "tonight",
        events.len(),
        shape,
        tile::WORDS,
        draw,
        window,
        cx,
    );
    ui::row(
        "tonight-row",
        "Sport tonight",
        Some(Route::Sport(None)),
        rail,
        cx,
    )
}

/// In or out of "My list".
pub fn list_button(
    id: &'static str,
    title: &Title,
    listed: bool,
    window: &mut Window,
    cx: &mut App,
) -> Stateful<Div> {
    let (drawing, name) = match listed {
        true => (Icon::Check, "Remove from my list"),
        false => (Icon::Plus, "Add to my list"),
    };
    let (kind, title) = (title.r#type.clone(), title.id.clone());
    ui::round(id, drawing, name, window, cx).on_click(move |_, _, cx| {
        let (kind, title) = (kind.clone(), title.clone());
        tell(cx, move |core| async move {
            match listed {
                true => core.remove_from_library(&kind, &title).await,
                false => core.add_to_library(&kind, &title).await,
            }
        });
    })
}

/// The titles of the large picture: what is suggested first, then what everyone watches. Each needs
/// a picture as wide as the window.
fn featured(rows: &[Row]) -> Vec<Title> {
    let place = |kind: RowKind| match kind {
        RowKind::ForYou => 0,
        RowKind::Trending => 1,
        RowKind::Catalog => 2,
        RowKind::Because => 3,
        _ => 4,
    };
    let mut rows: Vec<&Row> = rows.iter().filter(|row| place(row.kind) < 4).collect();
    rows.sort_by_key(|row| place(row.kind));
    let mut titles: Vec<Title> = Vec::new();
    // One of each row in turn: not five of the same kind.
    let longest = rows.iter().map(|row| row.items.len()).max().unwrap_or(0);
    for n in 0..longest {
        for row in &rows {
            let Some(title) = row.items.get(n).map(|item| &item.title) else {
                continue;
            };
            if titles.len() == FEATURED {
                return titles;
            }
            let complete = title.background.is_some() && title.poster.is_some();
            if complete && titles.iter().all(|known| known.id != title.id) {
                titles.push(title.clone());
            }
        }
    }
    titles
}

fn shelf(row: &Row) -> Shelf {
    let top = row.kind == RowKind::Trending;
    let cards = row.items.iter().enumerate().map(|(n, item)| Card {
        title: item.title.clone(),
        action: item.action.clone(),
        note: item.reason.as_ref().map(words::why),
        // Nothing is known about the user yet: what they like starts the suggestions.
        asks: row.kind == RowKind::PickTitles,
        rank: top.then_some(n + 1),
        leaves: row.kind == RowKind::Continue,
    });
    let count = if top { TOP_TEN } else { usize::MAX };
    Shelf::new(
        row.id.clone(),
        name(row),
        cards.take(count).collect(),
        rest(row),
    )
}

fn rest(row: &Row) -> Option<Route> {
    if row.kind == RowKind::Library {
        return Some(Route::List);
    }
    let catalog = row.catalog.as_ref()?;
    Some(Route::Catalog {
        addon_id: catalog.addon_id.clone(),
        kind: catalog.r#type.clone(),
        id: catalog.id.clone(),
        name: name(row),
        genre: None,
    })
}

fn name(row: &Row) -> String {
    let setting = RowSetting {
        id: String::new(),
        kind: row.kind,
        name: row.name.clone(),
        renamed: row.renamed,
        catalog: row.catalog.clone(),
        hidden: false,
    };
    words::row(&setting, row.because.as_ref())
}

impl Render for Home {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let height = match prefs(cx).word(prefs::HERO_HEIGHT) {
            "small" => 540.,
            "full" => 820.,
            _ => 640.,
        };
        // In a small window, its buttons are still on screen, and the first row begins.
        let room = f32::from(window.viewport_size().height) / f32::from(pts(1., window));
        let height = f32::min(height, (room - 90.).max(440.));
        let offset = self.scroll.read(cx).offset();
        let page = div().size_full().relative();
        let home = cx.weak_entity();
        let again = move |_: &mut Window, cx: &mut App| {
            let _ = home.update(cx, |this, cx| this.load(cx));
        };
        let failed = match &self.page {
            Loaded::Failed(error) => Some(ui::failed(error, again, cx)),
            _ => None,
        };
        if let Some(failed) = failed {
            look::follow(None, cx);
            return page.child(div().pt(pt(TOP)).px(pt(EDGE)).child(failed));
        }
        if self.page.ready().is_none() {
            let shelves: Vec<_> = (0..3).map(|_| ui::blank_shelf(cx)).collect();
            return page
                .overflow_hidden()
                .child(
                    div()
                        .h(pt(height))
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(ui::coming(window, cx)),
                )
                .children(shelves);
        }
        if self.rows.is_empty() {
            look::follow(None, cx);
            return page.child(match first::filling(cx) {
                true => ui::waiting(cx),
                false => nothing(cx).into_any_element(),
            });
        }
        // Without any picture as wide as the window, the rows start at the top.
        let height = if self.featured.is_empty() {
            TOP
        } else {
            height
        };
        let behind = self.behind(offset, window, cx);
        let hero = self.hero(height, window, cx);
        let rows = self.rows(height, window, cx);
        page.child(behind)
            .child(
                ui::scrolling("home", &self.scroll, window, cx)
                    .size_full()
                    .child(hero)
                    .child(rows),
            )
            .child(ui::top_edge(offset, window, cx))
    }
}

/// Without any addon there is nothing to show: how to begin.
fn nothing(cx: &App) -> Div {
    div()
        .size_full()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(pt(18.))
        .child(ui::heading("Nothing here yet", cx))
        .child(ui::faint("Add an addon to begin"))
        .child(
            ui::go("to-addons", Icon::Puzzle, "Add an addon", cx).on_click(|_, window, cx| {
                shell::go(Route::Settings(Section::Addons), window, cx);
            }),
        )
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use film_core::catalog::home::Item;

    use super::*;

    fn row(kind: RowKind, ids: &[&str], background: bool) -> Row {
        let title = |id: &&str| -> Title {
            serde_json::from_value(serde_json::json!({
                "type": "movie", "id": id, "name": id, "poster": "https://p/x.jpg",
                "poster_shape": "poster", "genres": [],
                "background": background.then_some("https://p/y.jpg"),
            }))
            .unwrap()
        };
        Row {
            id: format!("{kind:?}"),
            kind,
            name: None,
            renamed: false,
            because: None,
            catalog: None,
            items: ids.iter().map(title).map(Item::from).collect(),
        }
    }

    #[test]
    fn the_large_picture_takes_turns_between_the_rows() {
        let rows = [
            row(RowKind::Continue, &["seen"], true),
            row(RowKind::Catalog, &["c1", "f1", "c3"], true),
            row(RowKind::ForYou, &["f1", "f2", "f3"], true),
            row(RowKind::Trending, &["t1", "t2"], false),
        ];
        let ids: Vec<String> = featured(&rows).into_iter().map(|title| title.id).collect();
        assert_eq!(ids, ["f1", "c1", "f2", "f3", "c3"]);
        assert!(featured(&[]).is_empty());
    }

    #[test]
    fn only_what_was_begun_can_be_removed() {
        let leaves = |kind| {
            let cards = shelf(&row(kind, &["a", "b"], true)).cards;
            cards.iter().map(|card| card.leaves).collect::<Vec<_>>()
        };
        assert_eq!(leaves(RowKind::Continue), [true, true]);
        for kind in [RowKind::NewEpisodes, RowKind::Library, RowKind::Catalog] {
            assert_eq!(leaves(kind), [false, false]);
        }
    }
}
