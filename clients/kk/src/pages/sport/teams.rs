//! Every team that can be followed: by competition, or by name.

use std::collections::HashSet;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use film_core::Core;
use film_core::error::Result;
use film_core::events::Event;
use film_core::sport::{Competition, Team};
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

use super::{club, tile};
use crate::engine::{Loaded, ask, on_change, tell};
use crate::icons::{Icon, icon};
use crate::look;
use crate::pages::Section;
use crate::pictures::picture;
use crate::shell::{self, Route};
use crate::ui::{self, EDGE, Scroll, TOP, pt, pts};

const PAUSE: Duration = Duration::from_millis(250);
const CELL: (f32, f32) = (126., 138.);
const SPACE: f32 = 12.;

/// The competitions with their teams.
type All = Vec<(Competition, Rc<Vec<Team>>)>;

pub struct Teams {
    all: Loaded<All>,
    chosen: usize,
    search: Entity<InputState>,
    found: Option<Rc<Vec<Team>>>,
    followed: HashSet<String>,
    scroll: Entity<Scroll>,
    asking: Task<()>,
    asking_found: Task<()>,
    asking_followed: Task<()>,
    _watching: [Subscription; 2],
}

async fn every(core: Core) -> Result<Vec<(Competition, Vec<Team>)>> {
    let mut all = Vec::new();
    for competition in core.sport_competitions().await? {
        // One that cannot be read is left out, the others are there.
        if let Ok(teams) = core.sport_teams(Some(&competition.id), None).await {
            all.push((competition, teams));
        }
    }
    Ok(all)
}

/// To where they are chosen.
fn more_leagues(cx: &App) -> Stateful<Div> {
    ui::bare("more-leagues", "More leagues", cx)
        .h(pt(38.))
        .px(pt(14.))
        .gap(pt(6.))
        .rounded_full()
        .text_size(pt(14.))
        .text_color(look::dim())
        .hover(|style| style.text_color(look::ink()))
        .child(icon(Icon::Plus, pt(16.)))
        .child("More leagues")
        .on_click(|_, window, cx| shell::go(Route::Settings(Section::Sport), window, cx))
}

/// How a club is kept, whatever the competition.
fn key(id: &str) -> String {
    club(id).map_or_else(|| id.to_owned(), |(sport, n)| format!("{sport}:{n}"))
}

impl Teams {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search teams"));
        let typing = cx.subscribe(&search, |this, _, event, cx| {
            if matches!(event, InputEvent::Change) {
                this.find(cx);
            }
        });
        let changes = on_change(cx, |this, event, cx| match event {
            Event::SportChanged => this.load_followed(cx),
            Event::SettingsChanged => this.load(cx),
            Event::Resync => {
                this.load(cx);
                this.load_followed(cx);
            }
            _ => {}
        });
        let mut teams = Self {
            all: Loaded::Waiting,
            chosen: 0,
            search,
            found: None,
            followed: HashSet::new(),
            scroll: cx.new(|_| Scroll::default()),
            asking: Task::ready(()),
            asking_found: Task::ready(()),
            asking_followed: Task::ready(()),
            _watching: [typing, changes],
        };
        teams.load(cx);
        teams.load_followed(cx);
        teams
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        self.asking = ask(cx, every, |this: &mut Self, all, _| {
            this.all.settle(all.map(|all| {
                let all = all.into_iter();
                all.map(|(one, teams)| (one, Rc::new(teams))).collect()
            }));
        });
    }

    fn load_followed(&mut self, cx: &mut Context<Self>) {
        self.asking_followed = ask(
            cx,
            |core| async move { core.sport_day().await },
            |this, day, _| {
                if let Ok(day) = day {
                    this.followed = day.followed.iter().map(|t| key(&t.id)).collect();
                }
            },
        );
    }

    fn find(&mut self, cx: &mut Context<Self>) {
        let text = self.search.read(cx).value().trim().to_owned();
        self.scroll.update(cx, |scroll, _| scroll.reset());
        if text.is_empty() {
            self.found = None;
            self.asking_found = Task::ready(());
            cx.notify();
            return;
        }
        let wait = cx.background_executor().timer(PAUSE);
        self.asking_found = ask(
            cx,
            move |core| async move {
                wait.await;
                core.sport_teams(None, Some(&text)).await
            },
            |this, found, _| this.found = found.ok().map(Rc::new),
        );
    }

    fn follow(&mut self, id: &str, cx: &mut Context<Self>) {
        let on = !self.followed.contains(&key(id));
        match on {
            true => self.followed.insert(key(id)),
            false => self.followed.remove(&key(id)),
        };
        let id = id.to_owned();
        tell(
            cx,
            move |core| async move { core.follow_team(&id, on).await },
        );
        cx.notify();
    }

    fn tags(&self, all: &All, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let tags: Vec<_> = all
            .iter()
            .enumerate()
            .map(|(n, (one, teams))| {
                let on = self.found.is_none() && n == self.chosen;
                let logo = one.logo.as_deref();
                let logo = logo.and_then(|url| picture(url, pts(30., window), window, cx));
                let logo = logo.map(|shown| {
                    canvas(
                        |_, _, _| {},
                        move |at, (), window, _| tile::contain(at, &shown, window),
                    )
                    .flex_none()
                    .w(pt(24.))
                    .h(pt(20.))
                });
                ui::bare(("competition", n), one.name.clone(), cx)
                    .aria_selected(on)
                    .h(pt(38.))
                    .px(pt(14.))
                    .gap(pt(8.))
                    .rounded_full()
                    .text_size(pt(14.))
                    .map(|tag| match on {
                        true => tag.bg(look::ink()).text_color(look::night()),
                        false => tag.bg(look::fill()).hover(|s| s.bg(look::fill_more())),
                    })
                    .children(logo)
                    .child(one.name.clone())
                    .child(div().opacity(0.66).child(teams.len().to_string()))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.chosen = n;
                        this.search
                            .update(cx, |input, cx| input.set_value("", window, cx));
                        this.found = None;
                        cx.notify();
                    }))
            })
            .collect();
        let tags = div().flex().flex_wrap().gap(pt(8.)).children(tags);
        tags.child(more_leagues(cx))
    }

    fn cell(
        &self,
        team: &Team,
        width: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let on = self.followed.contains(&key(&team.id));
        let logo = team.logo.as_deref();
        let logo = logo.and_then(|url| picture(url, pts(62., window), window, cx));
        let logo = logo.map(|shown| {
            canvas(
                |_, _, _| {},
                move |at, (), window, _| tile::contain(at, &shown, window),
            )
            .size_full()
        });
        let id = SharedString::from(format!("team-{}", team.id));
        let (drawing, says) = match on {
            true => (Icon::Check, format!("Stop following {}", team.name)),
            false => (Icon::Plus, format!("Follow {}", team.name)),
        };
        let followed = team.id.clone();
        let mark = ui::bare(SharedString::from(format!("{id}-follow")), says, cx)
            .absolute()
            .right(pt(8.))
            .top(pt(8.))
            .size(pt(28.))
            .rounded_full()
            .map(|mark| match on {
                true => mark.bg(look::ink()),
                false => mark
                    .bg(look::fill_more())
                    .opacity(0.01)
                    .group_hover("cell", |s| s.opacity(1.)),
            })
            .focus(|style| style.opacity(1.))
            .child(icon(drawing, pt(16.)).text_color(match on {
                true => look::night(),
                false => look::ink(),
            }))
            .on_click(cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                this.follow(&followed, cx);
            }));
        let picked = Arc::new(team.clone());
        ui::bare(id, team.name.clone(), cx)
            .relative()
            .flex_col()
            .gap(pt(10.))
            .w(pt(width))
            .h(pt(CELL.1))
            .rounded(pt(22.))
            .bg(look::fill())
            .hover(|style| style.bg(look::fill_more()))
            .group("cell")
            .child(div().size(pt(62.)).children(logo))
            .child(
                div()
                    .w_full()
                    .px(pt(8.))
                    .truncate()
                    .text_center()
                    .text_size(pt(14.))
                    .child(team.short_name.clone()),
            )
            .child(mark)
            .on_click(move |_, window, cx| shell::go(Route::Team(picked.clone()), window, cx))
    }

    /// The lines of the grid that are on screen.
    fn grid(&self, teams: &[Team], window: &mut Window, cx: &mut Context<Self>) -> Div {
        let one = f32::from(pts(1., window));
        let view = window.viewport_size().map(|side| f32::from(side) / one);
        let room = view.width - EDGE * 2.;
        let columns = (((room + SPACE) / (CELL.0 + SPACE)) as usize).max(1);
        let width = (room - SPACE * (columns as f32 - 1.)) / columns as f32;
        let tall = CELL.1 + SPACE;
        let lines = teams.len().div_ceil(columns);
        // What is above the grid is between 300 and 600 points: more lines are drawn, never fewer.
        let offset = self.scroll.read(cx).offset() / one;
        let shown = ui::on_screen(offset - 600., view.height + 500., tall, lines);
        let rows: Vec<_> = shown
            .map(|line| {
                let first = line * columns;
                let last = (first + columns).min(teams.len());
                let cells: Vec<_> = teams[first..last]
                    .iter()
                    .map(|team| self.cell(team, width, window, cx))
                    .collect();
                div()
                    .absolute()
                    .top(pt(tall * line as f32))
                    .left_0()
                    .flex()
                    .gap(pt(SPACE))
                    .children(cells)
            })
            .collect();
        div()
            .relative()
            .flex_none()
            .w_full()
            .h(pt(tall * lines as f32))
            .children(rows)
    }
}

impl Render for Teams {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        look::follow(None, cx);
        let offset = self.scroll.read(cx).offset();
        let this = cx.weak_entity();
        let again = move |_: &mut Window, cx: &mut App| {
            let _ = this.update(cx, |this, cx| {
                this.all = Loaded::Waiting;
                this.load(cx);
                cx.notify();
            });
        };
        let content = match &self.all {
            Loaded::Waiting => ui::waiting(cx),
            Loaded::Failed(error) => ui::failed(error, again, cx),
            Loaded::Ready(all) if all.is_empty() => div()
                .mt(pt(16.))
                .flex()
                .items_center()
                .gap(pt(16.))
                .child(ui::faint("No league is chosen, or none answers."))
                .child(more_leagues(cx))
                .into_any_element(),
            Loaded::Ready(all) => {
                let (name, teams) = match &self.found {
                    Some(found) => ("Results".to_owned(), found.clone()),
                    None => {
                        let (one, teams) = &all[self.chosen.min(all.len() - 1)];
                        (one.name.clone(), teams.clone())
                    }
                };
                let tags = self.tags(all, window, cx);
                let grid = match teams.is_empty() {
                    true => ui::faint("No team with this name."),
                    false => self.grid(&teams, window, cx),
                };
                div()
                    .child(tags.mt(pt(16.)))
                    .child(
                        div()
                            .mt(pt(30.))
                            .mb(pt(14.))
                            .text_size(pt(22.))
                            .font_weight(FontWeight::BOLD)
                            .child(name),
                    )
                    .child(grid)
                    .into_any_element()
            }
        };
        div()
            .size_full()
            .relative()
            .child(
                ui::scrolling("teams", &self.scroll, window, cx)
                    .size_full()
                    .pt(pt(TOP))
                    .px(pt(EDGE))
                    .pb(pt(56.))
                    .child(ui::heading("Teams", cx).pb(pt(20.)))
                    .child(ui::field(&self.search, "team-search", true).flex_none())
                    .child(div().flex_none().child(content)),
            )
            .child(ui::top_edge(offset, window, cx))
    }
}
