//! The window: the page, the bar of glass above it, and the player in their place.

use std::sync::Arc;
use std::time::Duration;

use film_core::catalog::content::{SPORT, Title};
use film_core::error::{Code, Error};
use film_core::events::Event;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

use crate::engine::{ask, engine, on_change};
use crate::glass::{Choices, Clock, Glass, glass, still};
use crate::icons::{Icon, icon};
use crate::look;
use crate::pages::sport::sport_name;
use crate::pages::{self, Section, TitlePage};
use crate::player::{Ask, Player};
use crate::prefs::Prefs;
use crate::ui::{self, BAR, EDGE, pt, pts, ring};
use crate::{update, words};

const TOAST: Duration = Duration::from_secs(5);

actions!(
    shell,
    [
        Back,
        Find,
        Preferences,
        FullScreen,
        NextControl,
        LastControl
    ]
);

#[derive(Debug, Clone, PartialEq)]
pub enum Route {
    Home,
    /// What is on, or one sport.
    Sport(Option<SharedString>),
    /// All the teams, to follow some.
    Teams,
    Team(Arc<film_core::sport::Team>),
    /// `movie`, `series` or `anime`.
    Browse(&'static str),
    Catalog {
        addon_id: String,
        kind: String,
        id: String,
        name: String,
        genre: Option<String>,
    },
    /// Its movies, series and anime.
    Genre(&'static str),
    /// Its movies, in order.
    Saga(film_core::catalog::families::SagaName),
    List,
    Search,
    Title {
        kind: String,
        id: String,
        /// What the card already showed: on screen while the rest comes.
        known: Option<Arc<Title>>,
    },
    Settings(Section),
}

/// Where a page opens from: the picture of the card that was clicked grows into it.
#[derive(Debug, Clone, Default)]
pub struct Origin {
    pub at: Option<Bounds<Pixels>>,
    pub picture: Option<SharedString>,
}

const PAGES: [(&str, Route); 4] = [
    ("Movies", Route::Browse("movie")),
    ("Series", Route::Browse("series")),
    ("Anime", Route::Browse("anime")),
    ("My list", Route::List),
];

/// Sports with their own place in the bar, after "Today". The others are in "More".
const IN_BAR: usize = 4;

enum View {
    Page(AnyView),
    /// Opens from a card and closes back into it.
    Title(Entity<TitlePage>),
}

struct Opened {
    route: Route,
    view: View,
    _closed: Option<Subscription>,
}

struct Toast {
    text: SharedString,
    _gone: Task<()>,
}

/// One page leaves, another comes.
struct Turn {
    leaving: AnyView,
    /// 1 to the right, -1 to the left.
    way: f32,
    done: SpringState,
    clock: Clock,
}

pub struct Shell {
    /// The page on screen is the last one. The others keep their place for `Back`.
    pages: Vec<Opened>,
    turn: Option<Turn>,
    player: Option<Entity<Player>>,
    toasts: Vec<Toast>,
    focus: FocusHandle,
    /// Those the user wants to see and that have something to show.
    sports: Vec<&'static str>,
    asking_sports: Task<()>,
    asking: Vec<Task<()>>,
    _watching: [Subscription; 3],
}

/// How the bar at the top fits in the window.
#[derive(Clone, Copy, PartialEq, PartialOrd)]
enum Room {
    /// The pages are in a list.
    Little,
    /// Everything, one after the other.
    Enough,
    /// Home and Sport are in the middle of the window.
    Plenty,
}

impl Room {
    /// `tabs`: the names at the left.
    fn of(window: &Window, tabs: &[&str]) -> Self {
        let width = window.viewport_size().width / pts(1., window);
        let words: f32 = tabs.iter().map(|name| 32. + 8.4 * name.len() as f32).sum();
        // The logo before them, half of Home and Sport after them.
        let left = 126. + words;
        match () {
            () if width >= (left + 108.) * 2. => Self::Plenty,
            // Home and Sport, then the tools.
            () if width >= left + 450. => Self::Enough,
            () => Self::Little,
        }
    }
}

struct TheShell(WeakEntity<Shell>);
impl Global for TheShell {}

fn with_shell(cx: &mut App, change: impl FnOnce(&mut Shell, &mut Context<Shell>)) {
    // Not open yet, or closing: nothing to change.
    let shell = cx.try_global::<TheShell>().map(|shell| shell.0.clone());
    let _ = shell.map(|shell| shell.update(cx, change));
}

/// Whether there is a window to say something in.
pub fn is_open(cx: &App) -> bool {
    cx.has_global::<TheShell>()
}

pub fn go(route: Route, window: &mut Window, cx: &mut App) {
    go_from(route, Origin::default(), window, cx);
}

pub fn go_from(route: Route, origin: Origin, window: &mut Window, cx: &mut App) {
    with_shell(cx, |shell, cx| shell.go(route, origin, window, cx));
}

/// The page on screen now shows this route: it went there by itself.
pub fn now(route: Route, cx: &mut App) {
    with_shell(cx, |shell, _| {
        if let Some(page) = shell.pages.last_mut() {
            page.route = route;
        }
    });
}

pub fn play(wanted: Ask, window: &mut Window, cx: &mut App) {
    crate::mark("play");
    with_shell(cx, |shell, cx| {
        let player = cx.new(|cx| Player::new(wanted, window, cx));
        player.focus_handle(cx).focus(window, cx);
        if let Some(before) = shell.player.replace(player) {
            // The window belongs to the new one, which does not know that it is above the others.
            before.update(cx, |before, _| before.keep_on_top(false, window));
        }
        cx.notify();
    });
}

pub fn close_player(window: &mut Window, cx: &mut App) {
    with_shell(cx, |shell, cx| {
        shell.player = None;
        shell.focus.focus(window, cx);
        cx.notify();
    });
}

pub fn is_playing(cx: &App) -> bool {
    let shell = cx
        .try_global::<TheShell>()
        .and_then(|shell| shell.0.upgrade());
    shell.is_some_and(|shell| shell.read(cx).player.is_some())
}

/// A few words at the bottom of the window, for a moment.
pub fn say(cx: &mut App, text: impl Into<SharedString>) {
    let text = text.into();
    with_shell(cx, |shell, cx| {
        let gone = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(TOAST).await;
            let _ = this.update(cx, |this, cx| {
                this.toasts.remove(0);
                cx.notify();
            });
        });
        // The same words twice say nothing more.
        shell.toasts.retain(|toast| toast.text != text);
        shell.toasts.push(Toast { text, _gone: gone });
        cx.notify();
    });
}

pub fn init(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("alt-left", Back, None),
        KeyBinding::new("escape", Back, Some("Shell")),
        KeyBinding::new("ctrl-f", Find, None),
        KeyBinding::new("ctrl-,", Preferences, None),
        KeyBinding::new("f11", FullScreen, Some("Shell")),
        KeyBinding::new("tab", NextControl, Some("Shell")),
        KeyBinding::new("shift-tab", LastControl, Some("Shell")),
    ]);
}

/// The part of the bar a page belongs to: Home is on the left, Sport on the right.
fn is_sport(route: &Route) -> bool {
    matches!(route, Route::Sport(_) | Route::Teams | Route::Team(_))
}

impl Shell {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        crate::mark("window");
        cx.set_global(TheShell(cx.weak_entity()));
        let watching = [
            on_change(cx, Self::changed),
            // The place in the video is written, and the video is let go, before the program ends.
            cx.on_app_quit(|shell, cx| {
                shell.player = None;
                // When Windows itself stops, nothing runs after this: not even the end of `main`.
                engine(cx).finish();
                crate::player::settle();
                async {}
            }),
            cx.observe_global_in::<Prefs>(window, |_, window, _| window.refresh()),
        ];
        let mut shell = Self {
            pages: Vec::new(),
            turn: None,
            player: None,
            toasts: Vec::new(),
            focus: cx.focus_handle(),
            sports: Vec::new(),
            asking_sports: Task::ready(()),
            asking: Vec::new(),
            _watching: watching,
        };
        shell.load_sports(cx);
        shell.go(Route::Home, Origin::default(), window, cx);
        // A test opens a page directly: `KK_OPEN=series/tt1748166`.
        #[cfg(feature = "driver")]
        if let Ok(place) = std::env::var("KK_OPEN")
            && let Some((kind, id)) = place.split_once('/')
        {
            let (kind, id) = (kind.to_owned(), id.to_owned());
            let known = None;
            let route = Route::Title { kind, id, known };
            shell.go(route, Origin::default(), window, cx);
        }
        shell.focus.focus(window, cx);
        #[cfg(feature = "driver")]
        cloak(window);
        shell
    }

    fn here(&self) -> Option<&Route> {
        Some(&self.pages.last()?.route)
    }

    fn go(&mut self, route: Route, origin: Origin, window: &mut Window, cx: &mut Context<Self>) {
        // A shortcut would change the page under the player, where nobody sees it.
        if self.player.is_some() {
            return;
        }
        // A match has no page here: a click plays it, or says when it starts.
        if let Route::Title {
            known: Some(title), ..
        } = &route
            && title.r#type == SPORT
        {
            let title = title.clone();
            cx.defer_in(window, move |_, window, cx| {
                pages::watch(&title, window, cx)
            });
            return;
        }
        if self.here() == Some(&route) {
            return;
        }
        crate::mark("open");
        if let Route::Title { kind, id, known } = &route {
            let (kind, id, known) = (kind.clone(), id.clone(), known.clone());
            let page = cx.new(|cx| TitlePage::new(kind, id, known, origin, cx));
            let closed = cx.subscribe(&page, |shell, page, _: &pages::Closed, cx| {
                // Another one may be over it already.
                let gone = |view: &View| matches!(view, View::Title(title) if *title == page);
                shell.pages.retain(|opened| !gone(&opened.view));
                cx.notify();
            });
            self.pages.push(Opened {
                route,
                view: View::Title(page),
                _closed: Some(closed),
            });
            self.focus.focus(window, cx);
            cx.notify();
            return;
        }
        let from_sport = self.here().is_some_and(is_sport);
        let deeper = matches!(
            route,
            Route::Catalog { .. }
                | Route::Genre(_)
                | Route::Saga(_)
                | Route::Settings(_)
                | Route::Teams
                | Route::Team(_)
        );
        let way = match (from_sport, is_sport(&route)) {
            (true, false) => -1.,
            _ => 1.,
        };
        let leaving = self.pages.iter().rev().find_map(|page| match &page.view {
            View::Page(view) => Some(view.clone()),
            View::Title(_) => None,
        });
        if !deeper {
            self.pages.clear();
        }
        // One page of settings leads to another: only the last one is kept.
        if matches!(route, Route::Settings(_)) {
            self.pages
                .retain(|page| !matches!(page.route, Route::Settings(_)));
        }
        // Before the page: the search takes the keyboard for itself.
        self.focus.focus(window, cx);
        let view = pages::open(&route, window, cx);
        self.pages.push(Opened {
            route,
            view: View::Page(view),
            _closed: None,
        });
        self.turn = leaving.map(|leaving| Turn {
            leaving,
            way,
            done: still(0.),
            clock: Clock::default(),
        });
        cx.notify();
    }

    fn back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // What is on screen, not the page under it. The button of the mouse comes here.
        if let Some(player) = self.player.clone() {
            return player.update(cx, |player, cx| player.escape(window, cx));
        }
        if let Some(Opened {
            view: View::Title(page),
            ..
        }) = self.pages.last()
        {
            page.clone().update(cx, |page, cx| page.close(cx));
            // The control that had the keyboard goes away with the page, and the shortcuts with it.
            self.focus.focus(window, cx);
            return;
        }
        if self.pages.len() > 1
            && let Some(Opened {
                view: View::Page(leaving),
                ..
            }) = self.pages.pop()
        {
            self.turn = Some(Turn {
                leaving,
                way: -1.,
                done: still(0.),
                clock: Clock::default(),
            });
            self.focus.focus(window, cx);
            cx.notify();
        } else {
            self.go(Route::Home, Origin::default(), window, cx);
        }
    }

    fn load_sports(&mut self, cx: &mut Context<Self>) {
        self.asking_sports = ask(
            cx,
            |core| async move { core.sport_day().await },
            |this, day, _| {
                let Ok(day) = day else { return };
                let all = film_core::sport::SPORTS.into_iter();
                this.sports = all
                    .filter(|sport| day.sports.iter().any(|one| one == sport))
                    .collect();
            },
        );
    }

    fn changed(&mut self, event: &Event, cx: &mut Context<Self>) {
        let sport = match event {
            Event::SportChanged | Event::AddonsChanged | Event::Resync => true,
            Event::ContentUpdated { path } => path.contains("/sport"),
            _ => false,
        };
        if sport {
            self.load_sports(cx);
        }
        let Event::NewEpisodes {
            r#type,
            title_id,
            count,
            ..
        } = event
        else {
            return;
        };
        let (kind, id, count) = (r#type.clone(), title_id.clone(), *count);
        self.asking.retain(|task| !task.is_ready());
        self.asking.push(ask(
            cx,
            |core| async move { core.meta(&kind, &id).await },
            move |_, meta, cx| {
                if let Ok(meta) = meta {
                    let what = if count == 1 {
                        "a new episode"
                    } else {
                        "new episodes"
                    };
                    let text = format!("{} has {what}", meta.title.name);
                    cx.defer(|cx| say(cx, text));
                }
            },
        ));
    }

    /// Moves on to the next picture. Says whether something still moves.
    fn advance(&mut self, window: &Window, cx: &mut Context<Self>) -> bool {
        let beat = window.refresh_interval(cx);
        let colors = look::advance(beat, cx);
        let calm = cx.reduce_motion();
        let spring = look::motion(0.5, cx);
        let Some(turn) = &mut self.turn else {
            return colors;
        };
        if calm || spring.is_settled(turn.done, 1., 0.003) {
            self.turn = None;
        } else {
            let past = turn.clock.tick(beat);
            turn.done = spring.step(turn.done, 1., past);
        }
        true
    }

    fn in_sport(&self) -> bool {
        self.pages.first().is_some_and(|page| is_sport(&page.route))
    }

    fn left(&self, room: Room, cx: &mut Context<Self>) -> Div {
        let here = self.here();
        let deep = self.pages.len() > 1;
        let sport = self.in_sport();
        let left = div().occlude().flex().items_center().h(pt(44.));
        let left = match deep {
            true => left.child(
                div().relative().child(glass(px(999.), Glass::Bar)).child(
                    ui::tool("back", Icon::Back, "Back", 22., cx)
                        .on_click(cx.listener(|this, _, window, cx| this.back(window, cx))),
                ),
            ),
            false => left.child(
                div()
                    .id("logo")
                    .role(Role::Button)
                    .aria_label("KK, home")
                    .tab_index(0)
                    .h(pt(44.))
                    .flex()
                    .items_center()
                    .rounded(pt(8.))
                    .cursor_pointer()
                    .focus_visible(ring(cx))
                    .child(icon(Icon::Logo, pt(22.)).w(pt(61.6)).h(pt(22.)))
                    .on_click(|_, window, cx| go(Route::Home, window, cx)),
            ),
        };
        let left = left.child(div().w(pt(18.)));
        if !sport {
            let chosen = self
                .pages
                .iter()
                .rev()
                .find_map(|page| PAGES.iter().position(|(_, route)| *route == page.route));
            if room == Room::Little {
                let names = PAGES.map(|(name, _)| name);
                let open = |n: usize, window: &mut Window, cx: &mut App| {
                    go(PAGES[n].1.clone(), window, cx);
                };
                return left.child(self::list("Pages", "Browse", &names, chosen, open, cx));
            }
            return left.child(Choices::new(
                "pages",
                PAGES.map(|(name, _)| name),
                chosen,
                |n, window, cx| go(PAGES[n].1.clone(), window, cx),
            ));
        }
        let filter = match here {
            Some(Route::Sport(filter)) => filter.as_deref(),
            _ => None,
        };
        let wanted = self
            .sports
            .iter()
            .map(|sport| (sport_name(sport), Some(*sport)));
        let mut first: Vec<_> = std::iter::once(("Today", None)).chain(wanted).collect();
        // With little room, all of them are in one list.
        let rest = match room == Room::Little {
            true => std::mem::take(&mut first),
            false => first.split_off(first.len().min(IN_BAR + 1)),
        };
        let place = |of: &[(&str, Option<&str>)]| of.iter().position(|(_, one)| *one == filter);
        let names = |of: &[(&'static str, Option<&str>)]| -> Vec<&'static str> {
            of.iter().map(|(name, _)| *name).collect()
        };
        let opens = |of: Vec<(&'static str, Option<&'static str>)>| {
            move |n: usize, window: &mut Window, cx: &mut App| {
                go(Route::Sport(of[n].1.map(SharedString::from)), window, cx);
            }
        };
        let more = (!rest.is_empty()).then(|| {
            let (chosen, names) = (place(&rest), names(&rest));
            self::list("More sports", "More", &names, chosen, opens(rest), cx)
        });
        let tabs = (!first.is_empty()).then(|| {
            let (chosen, names) = (place(&first), names(&first));
            Choices::new("sports", names, chosen, opens(first))
        });
        left.children(tabs).children(more)
    }

    fn right(&self, room: Room, cx: &mut Context<Self>) -> Div {
        let look = match self.in_sport() {
            true => Section::Sport,
            false => Section::Look,
        };
        let update = update::says(cx);
        // In words when there is room for them.
        let (words, short) = match room == Room::Plenty {
            true => (update, None),
            false => (None, update),
        };
        let words = words.map(|says| {
            ui::go("update", Icon::Refresh, says, cx)
                .h(pt(44.))
                .px(pt(18.))
                .text_size(pt(15.))
                .on_click(|_, _, cx| update::go(cx))
        });
        let short = short.map(|says| {
            ui::tool("update", Icon::Refresh, says, 22., cx)
                .text_color(look::accent(cx))
                .on_click(|_, _, cx| update::go(cx))
        });
        let tools = capsule()
            .children(short)
            .child(
                ui::tool("nav-search", Icon::Search, "Search", 22., cx)
                    .on_click(|_, window, cx| go(Route::Search, window, cx)),
            )
            .child(
                ui::tool("nav-customize", Icon::Brush, "Customize", 22., cx)
                    .on_click(move |_, window, cx| go(Route::Settings(look), window, cx)),
            )
            .child(
                ui::tool("nav-settings", Icon::Settings, "Settings", 22., cx)
                    .on_click(|_, window, cx| go(Route::Settings(Section::Player), window, cx)),
            );
        div()
            .flex()
            .items_center()
            .gap(pt(10.))
            .children(words.map(|words| div().occlude().child(words)))
            .child(tools)
    }

    fn bar(&self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let sport = self.in_sport();
        let mut tabs = PAGES.map(|(name, _)| name).to_vec();
        if sport {
            let first = self
                .sports
                .iter()
                .take(IN_BAR)
                .map(|sport| sport_name(sport));
            tabs = std::iter::once("Today").chain(first).collect();
            if self.sports.len() > IN_BAR {
                tabs.push("More  ");
            }
        }
        let room = Room::of(window, &tabs);
        let world = Choices::new(
            "world",
            ["Home", "Sport"],
            Some(usize::from(sport)),
            |n, window, cx| {
                let route = match n {
                    0 => Route::Home,
                    _ => Route::Sport(None),
                };
                go(route, window, cx);
            },
        )
        .on_glass();
        let line = || {
            div()
                .absolute()
                .top(pt(BAR))
                .h(pt(44.))
                .flex()
                .items_center()
        };
        div()
            .absolute()
            .top_0()
            .left_0()
            .w_full()
            .child(drag_area())
            .map(|bar| match room == Room::Plenty {
                true => bar
                    .child(line().left(pt(EDGE)).child(self.left(room, cx)))
                    .child(
                        line()
                            .left(window.viewport_size().width / 2. - pts(100., window))
                            .child(div().occlude().child(world)),
                    ),
                false => bar.child(
                    line()
                        .left(pt(EDGE))
                        .gap(pt(16.))
                        .child(self.left(room, cx))
                        .child(div().occlude().child(world)),
                ),
            })
            .child(line().right(pt(EDGE)).child(self.right(room, cx)))
            .children(window_buttons(window))
    }

    /// The page on screen, and the one under it while it opens, closes or leaves.
    fn stage(&self, cx: &App) -> Vec<Div> {
        let layer = || div().absolute().inset_0().size_full();
        let mut stage = Vec::new();
        let Some((last, under)) = self.pages.split_last() else {
            return stage;
        };
        match &last.view {
            View::Title(page) => {
                let opened = page.read(cx).opened();
                let below = under.last().map(|page| match &page.view {
                    View::Page(view) => view.clone(),
                    View::Title(page) => page.clone().into(),
                });
                if opened < 0.97
                    && let Some(below) = below
                {
                    let left = (1. - opened * 1.7).clamp(0., 1.);
                    stage.push(layer().opacity(left).child(below));
                }
                stage.push(layer().child(page.clone()));
            }
            View::Page(view) => match &self.turn {
                Some(turn) => {
                    let done = turn.done.position.clamp(0., 1.);
                    let step = 36. * turn.way;
                    if done < 0.5 {
                        stage.push(
                            layer()
                                .left(pt(-step * done))
                                .opacity(1. - done * 2.)
                                .child(turn.leaving.clone()),
                        );
                    }
                    stage.push(
                        layer()
                            .left(pt(step * (1. - done)))
                            .opacity((done * 2. - 1.).max(0.02))
                            .child(view.clone()),
                    );
                }
                None => stage.push(layer().child(view.clone())),
            },
        }
        stage
    }

    fn toasts(&self) -> Div {
        div()
            .absolute()
            .bottom(pt(28.))
            .left_0()
            .w_full()
            .flex()
            .flex_col()
            .items_center()
            .gap(pt(8.))
            .children(self.toasts.iter().enumerate().map(|(n, toast)| {
                div()
                    .id(("toast", n))
                    .role(Role::Status)
                    .relative()
                    .max_w(pt(620.))
                    .px(pt(22.))
                    .py(pt(12.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(glass(px(24.), Glass::Panel))
                    .child(toast.text.clone())
            }))
    }
}

impl Render for Shell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(feature = "driver")]
        pace(true);
        look::fit(window, cx);
        let shell = cx.entity();
        let tick = canvas(
            |_, _, _| {},
            move |_, (), window, cx| {
                let sought = ui::sought(cx);
                if shell.update(cx, |shell, cx| shell.advance(window, cx)) || sought {
                    window.request_animation_frame();
                }
            },
        );
        let bar = self.bar(window, cx);
        let stage = self.stage(cx);
        div()
            .id("shell")
            .key_context("Shell")
            .size_full()
            .relative()
            .overflow_hidden()
            .track_focus(&self.focus)
            .font_family(look::font(cx))
            .font_weight(FontWeight::MEDIUM)
            .text_size(pt(15.))
            .line_height(relative(1.4))
            .text_color(look::ink())
            .on_action(cx.listener(|this, _: &Back, window, cx| this.back(window, cx)))
            .on_action(|_: &Find, window, cx| go(Route::Search, window, cx))
            .on_action(|_: &Preferences, window, cx| {
                go(Route::Settings(Section::Player), window, cx);
            })
            .on_action(|_: &FullScreen, window, _| window.toggle_fullscreen())
            .on_action(|_: &NextControl, window, cx| {
                window.focus_next(cx);
                ui::seek(cx);
            })
            .on_action(|_: &LastControl, window, cx| {
                window.focus_prev(cx);
                ui::seek(cx);
            })
            .on_mouse_down(
                MouseButton::Navigate(NavigationDirection::Back),
                cx.listener(|this, _, window, cx| this.back(window, cx)),
            )
            .map(|shell| match &self.player {
                // Nothing is painted behind: the video is under the interface.
                Some(player) => shell.child(player.clone()),
                None => shell.bg(look::page(cx)).children(stage).child(bar),
            })
            .child(self.toasts())
            .child(tick.absolute().size_0())
            .when(cfg!(feature = "driver"), |shell| {
                let painted = |_: Bounds<Pixels>, (), window: &mut Window, _: &mut App| {
                    crate::mark("painted");
                    #[cfg(feature = "driver")]
                    pace(false);
                    write_names(window);
                };
                let painted = canvas(|_, _, _| {}, painted).absolute();
                // After the lists that open above everything.
                shell.child(deferred(painted).with_priority(9))
            })
    }
}

/// Several buttons on one piece of glass. Like all that is over `drag_area`, it hides it from the
/// mouse: a click on a button would move the window.
fn capsule() -> Div {
    div()
        .occlude()
        .relative()
        .flex()
        .px(pt(4.))
        .child(glass(px(999.), Glass::Bar))
}

/// The window is moved by what is empty at its top.
pub fn drag_area() -> Div {
    div()
        .absolute()
        .top_0()
        .left_0()
        .w_full()
        .h(pt(BAR + 52.))
        .window_control_area(WindowControlArea::Drag)
}

/// Those of Windows, in the corner of the window, above everything that is KK's. Windows does what
/// they say. In full screen there is nothing to move or to reduce.
pub fn window_buttons(window: &Window) -> Option<Div> {
    let button = |name: &'static str, drawing: Icon, area: WindowControlArea, over: Rgba| {
        div()
            .id(name)
            .role(Role::Button)
            .aria_label(name)
            .window_control_area(area)
            .w(pt(46.))
            .h(pt(32.))
            .flex()
            .items_center()
            .justify_center()
            .hover(move |style| style.bg(over))
            .child(icon(drawing, pt(19.)))
    };
    let (size, name) = match window.is_maximized() {
        true => (Icon::Restore, "Restore"),
        false => (Icon::Maximize, "Maximize"),
    };
    let fill = white().opacity(0.16).into();
    let buttons = div()
        .absolute()
        .top_0()
        .right_0()
        .occlude()
        .flex()
        .child(button(
            "Minimize",
            Icon::Minimize,
            WindowControlArea::Min,
            fill,
        ))
        .child(button(name, size, WindowControlArea::Max, fill))
        .child(button(
            "Close",
            Icon::Close,
            WindowControlArea::Close,
            rgb(0xe0313f),
        ));
    (!window.is_fullscreen()).then_some(buttons)
}

/// Pages in a list: what is on screen, or `none`, on its button.
fn list(
    id: &'static str,
    none: &'static str,
    names: &[&'static str],
    chosen: Option<usize>,
    open: impl Fn(usize, &mut Window, &mut App) + 'static,
    cx: &App,
) -> ui::Menu {
    let face = ui::bare((id, 0usize), id, cx)
        .h(pt(44.))
        .pl(pt(16.))
        .pr(pt(10.))
        .gap(pt(4.))
        .rounded_full()
        .text_color(match chosen {
            Some(_) => look::ink(),
            None => look::dim(),
        })
        .when(chosen.is_some(), |face| face.bg(look::fill_more()))
        .hover(|style| style.text_color(look::ink()))
        .child(chosen.map_or(none, |n| names[n]))
        .child(icon(Icon::Down, pt(17.)).opacity(0.7));
    ui::Menu::new(id, face, names.iter().copied(), chosen, open)
}

/// For the tests: the time the program works for each picture, in microseconds.
#[cfg(feature = "driver")]
fn pace(begins: bool) {
    use std::cell::Cell;
    thread_local!(static BEGAN: Cell<Option<std::time::Instant>> = const { Cell::new(None) });
    if begins {
        return BEGAN.set(Some(std::time::Instant::now()));
    }
    if let Some(began) = BEGAN.take()
        && std::env::var_os("KK_PACE").is_some()
    {
        eprintln!("#{}", began.elapsed().as_micros());
    }
}

/// For the tests, with `KK_CLOAK`: a window that Windows composes as any other, without showing it
/// anywhere. What is under the interface, such as the video, can only be photographed this way.
#[cfg(feature = "driver")]
fn cloak(window: &Window) {
    use windows::Win32::Graphics::Dwm::{DWMWA_CLOAK, DwmSetWindowAttribute};
    use windows::Win32::UI::WindowsAndMessaging::{SW_SHOWNOACTIVATE, ShowWindow};
    let Some(window) =
        crate::player::handle(window).filter(|_| std::env::var_os("KK_CLOAK").is_some())
    else {
        return;
    };
    let on = windows::core::BOOL(1);
    // SAFETY: our own window, and a value of the size that is said.
    unsafe {
        let hidden = DwmSetWindowAttribute(window, DWMWA_CLOAK, (&raw const on).cast(), 4);
        // Never shown to the user when it cannot be hidden.
        if hidden.is_ok() {
            let _ = ShowWindow(window, SW_SHOWNOACTIVATE);
        }
    }
}

/// For the tests: the name and the place of everything on screen, in the file `KK_NAMES`.
fn write_names(window: &mut Window) {
    let Some(file) = std::env::var_os("KK_NAMES") else {
        return;
    };
    let named = window.named.get_or_insert_default().iter();
    let lines = named.map(|(label, id, at)| {
        let [x, y] = [at.center().x, at.center().y].map(f32::from);
        let [w, h] = [at.size.width, at.size.height].map(f32::from);
        format!("{x:.0}\t{y:.0}\t{w:.0}\t{h:.0}\t{id}\t{label}\n")
    });
    let _ = std::fs::write(file, lines.collect::<String>());
}

/// When the program cannot start: the reason, in the window.
pub struct Trouble(pub Error);

impl Trouble {
    /// The damaged file is kept beside. Then KK opens again, as after an update.
    fn recover(&mut self, cx: &mut Context<Self>) {
        match crate::engine::recover() {
            Ok(()) => {
                update::open_again();
                cx.quit();
            }
            Err(error) => {
                self.0 = error;
                cx.notify();
            }
        }
    }
}

impl Render for Trouble {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // The settings are not read: nothing here may ask for one.
        let recover = (self.0.code == Code::StorageCorrupt).then(|| {
            div()
                .id("recover")
                .role(Role::Button)
                .aria_label("Use the last backup")
                .tab_index(0)
                .self_start()
                .mt(pt(12.))
                .px(pt(22.))
                .py(pt(12.))
                .rounded_full()
                .bg(look::ink())
                .text_color(look::night())
                .font_weight(FontWeight::SEMIBOLD)
                .cursor_pointer()
                .child("Use the last backup")
                .on_click(cx.listener(|this, _, _, cx| this.recover(cx)))
        });
        div()
            .size_full()
            .p(pt(60.))
            .flex()
            .flex_col()
            .gap(pt(12.))
            .bg(look::night())
            .text_color(look::ink())
            .child(
                div()
                    .text_size(pt(28.))
                    .font_weight(FontWeight::BOLD)
                    .child("KK cannot start."),
            )
            .child(words::error(&self.0))
            .children(recover)
    }
}
