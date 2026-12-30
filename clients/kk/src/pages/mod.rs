mod browse;
mod home;
mod list;
mod saga;
mod search;
mod settings;
pub mod sport;
mod title;

use gpui_kit::*;

pub use self::settings::outside;
pub use self::sport::{init as start_sport, watch};
pub use self::title::{Closed, TitlePage};

use crate::shell::Route;

/// A part of the settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Section {
    Look,
    Home,
    Player,
    Subtitles,
    Sound,
    Picture,
    Quality,
    Addons,
    Debrid,
    Sport,
    App,
    Shortcuts,
    About,
}

/// The page of a route. A title has its own way to open: see the shell.
pub fn open(route: &Route, window: &mut Window, cx: &mut App) -> AnyView {
    match route.clone() {
        Route::Home => cx.new(home::Home::new).into(),
        Route::Browse(kind) => cx.new(|cx| browse::Browse::new(kind, cx)).into(),
        Route::Catalog {
            addon_id,
            kind,
            id,
            name,
            genre,
        } => {
            let place = browse::Place {
                addon_id,
                kind,
                id,
                name,
            };
            cx.new(|cx| browse::Catalog::new(place, genre, cx)).into()
        }
        Route::Genre(name) => cx.new(|cx| browse::Catalog::of_genre(name, cx)).into(),
        Route::Saga(saga) => cx.new(|cx| saga::Saga::new(saga, cx)).into(),
        Route::List => cx.new(list::List::new).into(),
        Route::Search => cx.new(|cx| search::Search::new(window, cx)).into(),
        Route::Sport(filter) => sport_page(filter, sport::Pick::Best, cx),
        Route::Team(team) => sport_page(None, sport::Pick::Team(team), cx),
        Route::Teams => cx.new(|cx| sport::teams::Teams::new(window, cx)).into(),
        Route::Settings(section) => cx
            .new(|cx| settings::Settings::new(section, window, cx))
            .into(),
        Route::Title { .. } => cx.new(|_| gpui_kit::Empty).into(),
    }
}

fn sport_page(filter: Option<SharedString>, pick: sport::Pick, cx: &mut App) -> AnyView {
    cx.new(|cx| sport::Sport::new(filter, pick, cx)).into()
}
