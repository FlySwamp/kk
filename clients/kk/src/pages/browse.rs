//! Everything the addons hold: all the rows of movies, of series or of anime, one catalog to its
//! end, and one genre.

use std::sync::Arc;

use film_core::catalog::content::{self, Page, Title};
use film_core::catalog::families::SagaName;
use film_core::error::{Error, Result};
use film_core::events::Event;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

use crate::engine::{Loaded, ask, on_change};
use crate::glass::Choices;
use crate::look;
use crate::pages::saga;
use crate::pictures::{Finish, finished};
use crate::shell::{self, Route};
use crate::ui::{self, Card, EDGE, Grid, Hover, Line, NearEnd, Scroll, Shelf, TOP, pt, pts};
use crate::words;

/// Of a row, before "see all".
const FEW: usize = 24;

// ---- genres

struct Kind {
    name: &'static str,
    /// Addons do not write them the same way.
    written: &'static [&'static str],
    color: u32,
}

const fn kind(name: &'static str, written: &'static [&'static str], color: u32) -> Kind {
    Kind {
        name,
        written,
        color,
    }
}

const GENRES: [Kind; 14] = [
    kind("Action", &["Action", "Action & Adventure"], 0xb8471f),
    kind(
        "Sci-Fi",
        &["Sci-Fi", "Science Fiction", "Sci-Fi & Fantasy"],
        0x1f6fb8,
    ),
    kind("Thriller", &["Thriller"], 0x0f7f78),
    kind("Horror", &["Horror"], 0x9c2f22),
    kind("Comedy", &["Comedy"], 0xc98a12),
    kind("Fantasy", &["Fantasy", "Sci-Fi & Fantasy"], 0x4b7f35),
    kind("Crime", &["Crime"], 0x8a3f8f),
    kind("Family", &["Family", "Kids"], 0x2f63b0),
    kind("Romance", &["Romance"], 0xb03a66),
    kind("Animation", &["Animation"], 0xc4602a),
    kind("Drama", &["Drama"], 0x5b5fc0),
    kind("Mystery", &["Mystery"], 0x46507f),
    kind("Documentary", &["Documentary"], 0x4f7480),
    kind("War", &["War", "War & Politics"], 0x6b6a3a),
];

/// A genre, with the picture of one of its titles.
pub struct Genre {
    name: &'static str,
    color: u32,
    picture: String,
}

/// The genres of these titles that have a picture, each its own.
pub fn genres_of<'a>(titles: impl Iterator<Item = &'a Title>) -> Vec<Genre> {
    let titles: Vec<&Title> = titles.filter(|title| title.background.is_some()).collect();
    let mut used: Vec<&str> = Vec::new();
    let mut found = Vec::new();
    for genre in &GENRES {
        let is_one = |title: &&&Title| {
            let named = |name: &String| genre.written.contains(&name.as_str());
            title.genres.iter().any(named) && !used.contains(&title.id.as_str())
        };
        if let Some(title) = titles.iter().find(is_one) {
            used.push(&title.id);
            let small = title.background_small.clone();
            found.extend(small.or(title.background.clone()).map(|picture| Genre {
                name: genre.name,
                color: genre.color,
                picture,
            }));
        }
    }
    found
}

pub fn genres_height(cx: &App) -> f32 {
    ui::row_height(ui::wide(cx).1)
}

/// The genres on a row. A click opens one.
pub fn genres(id: &'static str, genres: &[Genre], window: &mut Window, cx: &mut App) -> Div {
    let shape = ui::wide(cx);
    let tile = |n: usize, window: &mut Window, cx: &mut App| {
        tile(&genres[n], shape, window, cx).into_any_element()
    };
    let rail = ui::rail(id, genres.len(), shape, 0., tile, window, cx);
    ui::row((ElementId::from(id), "row"), "Genres", None, rail, cx)
}

fn tile(genre: &Genre, shape: (f32, f32), window: &mut Window, cx: &mut App) -> Stateful<Div> {
    let (name, color) = (genre.name, genre.color);
    let id = ElementId::from(SharedString::from(format!("genre-{name}")));
    let hover = window.use_keyed_state((id.clone(), "hover"), cx, |_, _| Hover::default());
    let width = pts(shape.0 * 1.05, window);
    let picture = finished(&genre.picture, width, Finish::Tint(color), window, cx);
    let corner = pts(ui::corners(cx), window);
    let shade = ui::shade(0.6, 0.66, cx);
    let rim = ui::rim(cx);
    let face = ui::growing(
        &hover,
        shape,
        0.05,
        |frame| {
            frame
                .bg(rgb(color))
                .children(picture.map(|picture| ui::cover(picture, corner)))
                .child(shade)
                .child(rim)
                .child(
                    div()
                        .absolute()
                        .left(pt(16.))
                        .bottom(pt(13.))
                        .text_size(pt(18.))
                        .font_weight(FontWeight::BOLD)
                        .child(name),
                )
        },
        cx,
    );
    ui::bare(id, name, cx)
        .rounded(pt(ui::corners(cx)))
        .hover(|style| style)
        .child(face)
        .on_click(move |_, window, cx| shell::go(Route::Genre(name), window, cx))
}

/// The option of a catalog for a genre.
fn option_for(genre: &Kind, one: &content::Catalog) -> Option<String> {
    let filter = one.filters.iter().find(|filter| filter.name == "genre")?;
    let known = |written: &&&str| filter.options.iter().any(|option| option == **written);
    genre
        .written
        .iter()
        .find(known)
        .map(|written| (*written).to_owned())
}

// ---- all the rows of a kind

/// Every catalog of movies, of series, or of anime. Each row is asked when it comes on screen.
pub struct Browse {
    kind: &'static str,
    catalogs: Loaded<Vec<content::Catalog>>,
    rows: Vec<Lane>,
    /// Only among the movies.
    sagas: Arc<Vec<SagaName>>,
    scroll: Entity<Scroll>,
    asking: Task<()>,
    asking_sagas: Task<()>,
    _changes: Subscription,
}

struct Lane {
    place: Place,
    titles: Loaded<Shelf>,
    asked: bool,
    asking: Task<()>,
}

impl Browse {
    pub fn new(kind: &'static str, cx: &mut Context<Self>) -> Self {
        let changes = on_change(cx, |this, event, cx| {
            if matches!(event, Event::AddonsChanged | Event::Resync) {
                this.load(cx);
            }
        });
        let mut browse = Self {
            kind,
            catalogs: Loaded::Waiting,
            rows: Vec::new(),
            sagas: Arc::default(),
            scroll: cx.new(|_| Scroll::default()),
            asking: Task::ready(()),
            asking_sagas: Task::ready(()),
            _changes: changes,
        };
        browse.load(cx);
        if kind == "movie" {
            browse.asking_sagas = ask(
                cx,
                |core| async move { core.sagas().await },
                |this, sagas, _| this.sagas = sagas.unwrap_or_default(),
            );
        }
        browse
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        self.asking = ask(
            cx,
            |core| async move { core.catalogs().await },
            Self::loaded,
        );
    }

    fn loaded(&mut self, answer: Result<Vec<content::Catalog>>, cx: &mut Context<Self>) {
        let kind = self.kind;
        self.catalogs.settle(answer.map(|mut all| {
            all.retain(|one| holds(kind, &one.r#type) && opens(one));
            all.sort_by_key(content::Catalog::usual_place);
            all
        }));
        let Some(catalogs) = self.catalogs.ready() else {
            return;
        };
        // The rows that are there stay: an addon that comes or goes only changes its own.
        let mut before = std::mem::take(&mut self.rows);
        before.retain(|lane| lane.titles.ready().is_some());
        self.rows = catalogs
            .iter()
            .map(|one| {
                let place = Place::from(one);
                match before.iter().position(|lane| lane.place == place) {
                    Some(n) => before.swap_remove(n),
                    None => Lane {
                        place,
                        titles: Loaded::Waiting,
                        asked: false,
                        asking: Task::ready(()),
                    },
                }
            })
            .collect();
        cx.notify();
    }

    /// Why, when not one row came.
    fn all_failed(&self) -> Option<&Error> {
        let mut why = None;
        for lane in &self.rows {
            let Loaded::Failed(error) = &lane.titles else {
                return None;
            };
            why = Some(error);
        }
        why
    }

    fn load_row(&mut self, n: usize, cx: &mut Context<Self>) {
        let Some(lane) = self.rows.get_mut(n).filter(|lane| !lane.asked) else {
            return;
        };
        lane.asked = true;
        let place = lane.place.clone();
        lane.asking = ask(
            cx,
            move |core| async move {
                let few = content::Browse {
                    limit: Some(FEW),
                    ..content::Browse::default()
                };
                core.browse(&place.addon_id, &place.kind, &place.id, &few)
                    .await
            },
            move |this: &mut Self, page, _| {
                if let Some(lane) = this.rows.get_mut(n) {
                    let place = lane.place.clone();
                    lane.titles.settle(page.map(|page| {
                        let cards = page.items.into_iter().map(Card::from).collect();
                        let id = format!("{}-{}-{}", place.addon_id, place.kind, place.id);
                        Shelf::new(id, place.name.clone(), cards, Some(place.route(None)))
                    }));
                }
            },
        );
    }

    /// The genres of all these catalogs, to choose one.
    fn genres(&self, cx: &App) -> Option<ui::Menu> {
        let catalogs = self.catalogs.ready()?;
        let names: Vec<&'static str> = GENRES
            .iter()
            .filter(|genre| catalogs.iter().any(|one| option_for(genre, one).is_some()))
            .map(|genre| genre.name)
            .collect();
        if names.is_empty() {
            return None;
        }
        let lines = names.iter().map(|name| Line::from(*name)).collect();
        let face = ui::bare("genres-face", "Genres", cx)
            .h(pt(44.))
            .pl(pt(18.))
            .pr(pt(14.))
            .gap(pt(8.))
            .rounded_full()
            .bg(look::fill())
            .hover(|style| style.bg(look::fill_more()))
            .child("Genres")
            .child(crate::icons::icon(crate::icons::Icon::Down, pt(18.)).opacity(0.65));
        let lines: Vec<Line> = lines;
        Some(ui::Menu::new(
            "genres",
            face,
            lines,
            None,
            move |n, window, cx| shell::go(Route::Genre(names[n]), window, cx),
        ))
    }
}

impl Render for Browse {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        look::follow(None, cx);
        let (name, none) = match self.kind {
            "movie" => ("Movies", "No addon gives movies yet."),
            "anime" => ("Anime", "No addon gives anime yet."),
            _ => ("Series", "No addon gives series yet."),
        };
        let offset = self.scroll.read(cx).offset();
        let one = f32::from(pts(1., window));
        // The heading is above the rows.
        let before = TOP + 72.;
        let top = offset / one - before;
        let bottom = top + f32::from(window.viewport_size().height) / one;
        let usual = ui::row_height(ui::poster(cx).1);
        let mut at = 0.;
        let mut shown = Vec::new();
        let mut wanted = Vec::new();
        // After the first row, once they are known.
        let mut sagas = None;
        for (n, lane) in self.rows.iter().enumerate() {
            let height = match &lane.titles {
                Loaded::Ready(shelf) if shelf.cards.is_empty() => continue,
                Loaded::Ready(shelf) => shelf.height(cx),
                // One that does not answer takes no place: the others are there.
                Loaded::Failed(_) => continue,
                Loaded::Waiting => usual,
            };
            if at + height > top - 200. && at < bottom + 500. {
                shown.push((n, at));
                if !lane.asked {
                    wanted.push(n);
                }
            }
            at += height;
            if sagas.is_none() && !self.sagas.is_empty() {
                sagas = Some(at);
                at += saga::row_height(cx);
            }
        }
        for n in wanted {
            self.load_row(n, cx);
        }
        let rows: Vec<_> = shown
            .into_iter()
            .map(|(n, at)| {
                let lane = &self.rows[n];
                let row = match &lane.titles {
                    Loaded::Ready(shelf) => shelf.draw(window, cx),
                    _ => ui::blank_shelf(cx).w_full(),
                };
                row.absolute().top(pt(at)).left_0()
            })
            .collect();
        let sagas = sagas.map(|at| {
            let row = saga::row(&self.sagas, window, cx);
            row.absolute().top(pt(at)).left_0()
        });
        let browse = cx.weak_entity();
        let again = move |_: &mut Window, cx: &mut App| {
            let _ = browse.update(cx, |this, cx| this.load(cx));
        };
        let content = match &self.catalogs {
            Loaded::Waiting => div().children((0..3).map(|_| ui::blank_shelf(cx))),
            Loaded::Failed(error) => div().px(pt(EDGE)).child(ui::failed(error, again, cx)),
            Loaded::Ready(all) if all.is_empty() => {
                div().px(pt(EDGE)).child(ui::faint(none).text_size(pt(16.)))
            }
            // No network, most often: an empty page would say nothing.
            Loaded::Ready(_) if let Some(error) = self.all_failed() => {
                div().px(pt(EDGE)).child(ui::failed(error, again, cx))
            }
            Loaded::Ready(_) => div()
                .relative()
                .flex_none()
                .w_full()
                .h(pt(at))
                .children(rows)
                .children(sagas),
        };
        div()
            .size_full()
            .relative()
            .child(
                ui::scrolling("browse", &self.scroll, window, cx)
                    .size_full()
                    .child(
                        div()
                            .flex_none()
                            .h(pt(before))
                            .pt(pt(TOP))
                            .px(pt(EDGE))
                            .flex()
                            .items_start()
                            .justify_between()
                            .child(ui::heading(name, cx))
                            .children(self.genres(cx)),
                    )
                    .child(content)
                    .child(div().flex_none().h(pt(48.))),
            )
            .child(ui::top_edge(offset, window, cx))
    }
}

/// Addons write `anime`, `anime.series`, `anime.movie`.
fn holds(kind: &str, one: &str) -> bool {
    one == kind || (kind == "anime" && one.starts_with("anime."))
}

/// A required filter without choices cannot be filled here.
fn opens(one: &content::Catalog) -> bool {
    let mut filters = one.filters.iter();
    !one.only_search && filters.all(|f| !f.required || !f.options.is_empty())
}

// ---- one catalog

/// Where a catalog is.
#[derive(Clone, Debug, PartialEq)]
pub struct Place {
    pub addon_id: String,
    pub kind: String,
    pub id: String,
    pub name: String,
}

impl Place {
    fn is(&self, one: &content::Catalog) -> bool {
        self.addon_id == one.addon_id && self.kind == one.r#type && self.id == one.id
    }

    fn route(&self, genre: Option<String>) -> Route {
        Route::Catalog {
            addon_id: self.addon_id.clone(),
            kind: self.kind.clone(),
            id: self.id.clone(),
            name: self.name.clone(),
            genre,
        }
    }
}

impl From<&content::Catalog> for Place {
    fn from(one: &content::Catalog) -> Self {
        Self {
            addon_id: one.addon_id.clone(),
            kind: one.r#type.clone(),
            id: one.id.clone(),
            name: words::one_catalog(one),
        }
    }
}

/// The same genre among movies, series and anime.
#[derive(Clone, Debug, PartialEq)]
struct Tab {
    name: &'static str,
    place: Place,
    genre: String,
}

/// One catalog, to its end; or one genre, with its movies, series and anime.
pub struct Catalog {
    name: SharedString,
    place: Option<Place>,
    /// Only for a genre.
    of: Option<&'static Kind>,
    tabs: Vec<Tab>,
    tab: usize,
    /// The `genre` filter: whether one must be chosen, and the choices.
    genres: Option<(bool, Vec<String>)>,
    genre: Option<String>,
    described: bool,
    grid: Entity<Grid>,
    scroll: Entity<Scroll>,
    empty: bool,
    cursor: Option<String>,
    loading: bool,
    error: Option<Error>,
    asking: Task<()>,
    asking_again: Task<()>,
    _watching: [Subscription; 2],
}

impl Catalog {
    pub fn new(place: Place, genre: Option<String>, cx: &mut Context<Self>) -> Self {
        let name = place.name.clone().into();
        Self::start(name, Some(place), None, genre, cx)
    }

    pub fn of_genre(name: &'static str, cx: &mut Context<Self>) -> Self {
        let genre = GENRES.iter().find(|genre| genre.name == name);
        Self::start(name.into(), None, genre, None, cx)
    }

    fn start(
        name: SharedString,
        place: Option<Place>,
        of: Option<&'static Kind>,
        genre: Option<String>,
        cx: &mut Context<Self>,
    ) -> Self {
        let grid = cx.new(|_| Grid::new());
        let near_end = cx.subscribe(&grid, |this, _, _: &NearEnd, cx| this.load_more(cx));
        let changes = on_change(cx, |this, event, cx| {
            if matches!(event, Event::AddonsChanged | Event::Resync) {
                this.follow(cx);
            }
        });
        let mut catalog = Self {
            name,
            place,
            of,
            tabs: Vec::new(),
            tab: 0,
            genres: None,
            genre,
            described: false,
            grid,
            scroll: cx.new(|_| Scroll::default()),
            empty: true,
            cursor: None,
            loading: false,
            error: None,
            asking: Task::ready(()),
            asking_again: Task::ready(()),
            _watching: [near_end, changes],
        };
        catalog.describe(cx);
        catalog
    }

    /// The addons changed. What is on screen only moves when it comes from another place now.
    fn follow(&mut self, cx: &mut Context<Self>) {
        if self.error.is_some() {
            return self.describe(cx);
        }
        let Some(genre) = self.of else { return };
        self.asking_again = ask(
            cx,
            |core| async move { core.catalogs().await },
            move |this: &mut Self, all, cx| {
                let Ok(tabs) = all.map(|all| tabs(genre, all)) else {
                    return;
                };
                if tabs != this.tabs {
                    let shown = this.tabs.get(this.tab).map(|tab| tab.name);
                    let same = tabs.iter().position(|tab| Some(tab.name) == shown);
                    this.tabs = tabs;
                    this.open_tab(same.unwrap_or(0), cx);
                }
            },
        );
    }

    /// The filters come first: a required one decides the first page.
    fn describe(&mut self, cx: &mut Context<Self>) {
        self.loading = true;
        self.error = None;
        self.asking = ask(
            cx,
            |core| async move { core.catalogs().await },
            |this, answer, cx| match answer {
                Ok(all) => this.describe_with(all, cx),
                Err(error) => {
                    this.loading = false;
                    this.error = Some(error);
                }
            },
        );
    }

    fn describe_with(&mut self, all: Vec<content::Catalog>, cx: &mut Context<Self>) {
        self.described = true;
        if let Some(genre) = self.of {
            self.tabs = tabs(genre, all);
            self.loading = false;
            if self.tabs.is_empty() {
                cx.notify();
            } else {
                self.open_tab(0, cx);
            }
            return;
        }
        let place = &self.place;
        self.genres = all
            .into_iter()
            .find(|one| place.as_ref().is_some_and(|place| place.is(one)))
            .and_then(|one| one.filters.into_iter().find(|f| f.name == "genre"))
            .map(|filter| (filter.required, filter.options));
        if let (None, Some((true, options))) = (&self.genre, &self.genres) {
            self.genre = options.first().cloned();
        }
        self.load(cx);
    }

    fn open_tab(&mut self, n: usize, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get(n).cloned() else {
            return;
        };
        self.tab = n;
        self.place = Some(tab.place);
        self.again(Some(tab.genre), cx);
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        let Some(place) = self.place.clone() else {
            return;
        };
        self.loading = true;
        self.error = None;
        let wanted = content::Browse {
            search: None,
            genre: self.genre.clone(),
            cursor: self.cursor.clone(),
            limit: None,
        };
        self.asking = ask(
            cx,
            move |core| async move {
                core.browse(&place.addon_id, &place.kind, &place.id, &wanted)
                    .await
            },
            Self::loaded,
        );
        cx.notify();
    }

    fn loaded(&mut self, answer: Result<Page>, cx: &mut Context<Self>) {
        self.loading = false;
        match answer {
            Ok(page) => {
                self.cursor = page.next_cursor;
                self.empty &= page.items.is_empty();
                let cards = page.items.into_iter().map(Card::from).collect();
                self.grid.update(cx, |grid, cx| grid.add(cards, cx));
                // A page with nothing draws no line, so nothing would ask for the next one.
                if self.empty {
                    self.load_more(cx);
                }
            }
            Err(error) => self.error = Some(error),
        }
    }

    fn load_more(&mut self, cx: &mut Context<Self>) {
        if !self.loading && self.error.is_none() && self.cursor.is_some() {
            self.load(cx);
        }
    }

    fn retry(&mut self, cx: &mut Context<Self>) {
        if self.described {
            self.load(cx);
        } else {
            self.describe(cx);
        }
    }

    /// From the top, with another filter.
    fn again(&mut self, genre: Option<String>, cx: &mut Context<Self>) {
        self.genre = genre;
        self.grid.update(cx, |grid, cx| grid.set(Vec::new(), cx));
        self.scroll.update(cx, |scroll, _| scroll.reset());
        self.empty = true;
        self.cursor = None;
        self.load(cx);
    }

    fn filter(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let this = cx.weak_entity();
        if self.tabs.len() > 1 {
            let names: Vec<_> = self.tabs.iter().map(|tab| tab.name).collect();
            let picked = move |n: usize, _: &mut Window, cx: &mut App| {
                let _ = this.update(cx, |this, cx| this.open_tab(n, cx));
            };
            let tabs = Choices::new("genre-kinds", names, Some(self.tab), picked).groove();
            return Some(tabs.into_any_element());
        }
        let (required, options) = self.genres.as_ref()?;
        let mut lines: Vec<Option<String>> = options.iter().cloned().map(Some).collect();
        if !required {
            lines.insert(0, None);
        }
        let chosen = lines.iter().position(|line| *line == self.genre);
        let names = lines
            .iter()
            .map(|line| Line::from(line.clone().unwrap_or_else(|| "All".to_owned())))
            .collect();
        let picked = move |n: usize, _: &mut Window, cx: &mut App| {
            let genre = lines[n].clone();
            let _ = this.update(cx, |this, cx| {
                if this.genre != genre {
                    this.again(genre, cx);
                }
            });
        };
        Some(ui::select("filter", "Filter", names, chosen, cx, picked).into_any_element())
    }
}

/// The best known titles of a genre: the catalog of each kind that everyone watches.
fn tabs(genre: &Kind, mut all: Vec<content::Catalog>) -> Vec<Tab> {
    all.sort_by_key(|one| {
        let name = one.name.to_lowercase();
        (!name.contains("popular"), one.usual_place())
    });
    [
        ("Movies", "movie"),
        ("Series", "series"),
        ("Anime", "anime"),
    ]
    .into_iter()
    .filter_map(|(name, kind)| {
        let of_kind = all.iter().filter(|one| holds(kind, &one.r#type));
        let (one, option) = of_kind
            .filter(|one| opens(one))
            .find_map(|one| Some((one, option_for(genre, one)?)))?;
        Some(Tab {
            name,
            place: Place::from(one),
            genre: option,
        })
    })
    .collect()
}

impl Render for Catalog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        look::follow(None, cx);
        let filter = self.filter(cx);
        let catalog = cx.weak_entity();
        let failed = self.error.as_ref().map(|error| {
            let again = move |_: &mut Window, cx: &mut App| {
                let _ = catalog.update(cx, |this, cx| this.retry(cx));
            };
            ui::failed(error, again, cx)
        });
        let before = TOP + 72.;
        let offset = self.scroll.read(cx).offset();
        let content = match self.empty {
            false => ui::grid(&self.grid, &self.scroll, before, window, cx).into_any_element(),
            true if self.loading => ui::waiting(cx),
            true if self.error.is_none() => ui::faint("Nothing here.").into_any_element(),
            true => div().into_any_element(),
        };
        div()
            .size_full()
            .relative()
            .child(
                ui::scrolling("catalog", &self.scroll, window, cx)
                    .size_full()
                    .px(pt(EDGE))
                    .child(
                        div()
                            .flex_none()
                            .h(pt(before))
                            .pt(pt(TOP))
                            .flex()
                            .items_start()
                            .justify_between()
                            .child(ui::heading(self.name.clone(), cx))
                            .children(filter),
                    )
                    .child(content)
                    .when(self.loading && !self.empty, |page| {
                        page.child(ui::faint("More on the way…").py(pt(20.)))
                    })
                    .children(failed.map(|failed| div().py(pt(20.)).child(failed)))
                    .child(div().flex_none().h(pt(48.))),
            )
            .child(ui::top_edge(offset, window, cx))
    }
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    fn catalog(kind: &str, name: &str, options: &[&str]) -> content::Catalog {
        content::Catalog {
            addon_id: "a".to_owned(),
            addon_name: "A".to_owned(),
            r#type: kind.to_owned(),
            id: name.to_owned(),
            name: name.to_owned(),
            searchable: false,
            only_search: false,
            filters: vec![content::Filter {
                name: "genre".to_owned(),
                required: false,
                options: options.iter().map(|o| (*o).to_owned()).collect(),
            }],
        }
    }

    #[test]
    fn a_genre_is_found_whatever_the_addon_calls_it() {
        let all = vec![
            catalog("series", "Netflix", &["Sci-Fi & Fantasy"]),
            catalog("movie", "Netflix", &["Science Fiction"]),
            catalog("movie", "Popular", &["Sci-Fi"]),
            catalog("anime", "Rated", &["Action"]),
        ];
        let found = tabs(&GENRES[1], all);
        let found: Vec<_> = found
            .iter()
            .map(|tab| (tab.name, &*tab.place.id, &*tab.genre))
            .collect();
        assert_eq!(
            found,
            [
                ("Movies", "Popular", "Sci-Fi"),
                ("Series", "Netflix", "Sci-Fi & Fantasy")
            ]
        );
    }
}
