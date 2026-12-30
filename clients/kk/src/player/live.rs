//! A match on now: the score at the top, how far behind it is, and the other matches on the side.

use std::sync::Arc;
use std::time::Duration;

use film_core::sport::{Shape, SportDay, SportEvent, Status};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

use super::view::stop;
use super::{Ask, Player};
use crate::engine::ask;
use crate::glass::{Glass, glass};
use crate::look;
use crate::pictures::picture;
use crate::prefs::{self, prefs};
use crate::shell;
use crate::ui::{self, BAR, pt, pts};

/// The score is asked again after this.
const AGAIN: Duration = Duration::from_secs(20);

impl Player {
    /// What is on, again and again: for the score and the other matches.
    pub(super) fn follow_day(&mut self, cx: &mut Context<Self>) {
        self.asking_day = ask(
            cx,
            |core| async move { core.sport_day().await },
            |this, day, cx| {
                this.day = day.ok().or(this.day.take());
                this.asking_day = cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(AGAIN).await;
                    let _ = this.update(cx, Self::follow_day);
                });
            },
        );
    }

    fn event(&self) -> Option<&SportEvent> {
        let id = &self.wanted.title_id;
        let mut events = self.day.as_ref()?.events.iter();
        events.find(|event| event.watch.as_ref().is_some_and(|title| title.id == *id))
    }

    /// The other events that can be watched now.
    fn others(&self) -> Vec<&SportEvent> {
        let id = &self.wanted.title_id;
        let events = self.day.iter().flat_map(|day| &day.events);
        let mut others: Vec<&SportEvent> = events
            .filter(|event| event.status == Status::Live)
            .filter(|event| event.watch.as_ref().is_some_and(|title| title.id != *id))
            .collect();
        others.sort_by(|a, b| b.rank.total_cmp(&a.rank));
        others
    }

    pub(super) fn has_other_matches(&self) -> bool {
        self.wanted.live && !self.others().is_empty()
    }

    /// Who plays, and the score: always there, small.
    pub(super) fn score(&self, window: &mut Window, cx: &mut Context<Self>) -> Option<Div> {
        let shows = self.shows_controls();
        let shown = ui::eased(
            "score-shown",
            0.,
            if shows { 1. } else { 0. },
            0.3,
            window,
            cx,
        );
        if shown < 0.01 {
            return None;
        }
        let event = self.event();
        let hidden = prefs(cx).on(prefs::HIDE_SCORES);
        let logo = event.and_then(|event| event.league_logo.clone());
        let logo = logo.and_then(|url| picture(&url, pts(40., window), window, cx));
        let name = match event.map(|event| &event.shape) {
            Some(Shape::Duel { home, away }) => {
                let score = home.score.clone().zip(away.score.clone());
                let score = match score.filter(|_| !hidden) {
                    Some((home, away)) => format!("{home} – {away}"),
                    None => "–".to_owned(),
                };
                let (home, away) = (&home.team.short_name, &away.team.short_name);
                format!("{home}   {score}   {away}")
            }
            Some(_) => event.map(|event| event.name.clone()).unwrap_or_default(),
            None => self.title(),
        };
        let clock = event
            .and_then(|event| event.clock.clone())
            .filter(|_| !hidden);
        Some(
            div()
                .absolute()
                .top(pt(BAR))
                .left_0()
                .w_full()
                .opacity(shown.clamp(0., 1.))
                .flex()
                .justify_center()
                .child(
                    div()
                        .relative()
                        .h(pt(48.))
                        .max_w(pt(620.))
                        .px(pt(20.))
                        .flex()
                        .items_center()
                        .gap(pt(12.))
                        .font_weight(FontWeight::BOLD)
                        .whitespace_nowrap()
                        .on_mouse_down(MouseButton::Left, stop)
                        .child(glass(px(999.), Glass::Bar))
                        .children(logo.map(|logo| {
                            let shape = logo.size(0).map(|side| side.0 as f32);
                            let wide = (28. * shape.width / shape.height.max(1.)).min(64.);
                            img(logo)
                                .w(pt(wide))
                                .h(pt(28.))
                                .object_fit(ObjectFit::Contain)
                        }))
                        .child(div().min_w_0().truncate().child(name))
                        .children(clock.map(ui::faint)),
                ),
        )
    }

    /// On what happens now, or how far behind.
    pub(super) fn live_button(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let behind = self.behind();
        let name = match behind {
            Some(_) => "Go live",
            None => "Live",
        };
        ui::bare("live", name, cx)
            .h(pt(34.))
            .px(pt(14.))
            .gap(pt(8.))
            .rounded_full()
            .bg(match behind {
                Some(_) => look::fill_more(),
                None => look::live(),
            })
            .text_size(pt(14.))
            .font_weight(FontWeight::BOLD)
            .child(div().size(pt(8.)).rounded_full().bg(if behind.is_some() {
                look::live()
            } else {
                look::ink()
            }))
            .child(match behind {
                Some(seconds) => format!("−{seconds} s · Go live"),
                None => "Live".to_owned(),
            })
            .on_click(cx.listener(|this, _, _, cx| this.go_live(cx)))
    }

    /// The other matches, on the side.
    pub(super) fn other_matches(&self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let hidden = prefs(cx).on(prefs::HIDE_SCORES);
        let others = self.others();
        let none = others.is_empty();
        let lines: Vec<_> = others
            .into_iter()
            .take(30)
            .filter_map(|event| {
                let title = event.watch.clone()?;
                let (name, score) = match &event.shape {
                    Shape::Duel { home, away } => (
                        format!("{} – {}", home.team.short_name, away.team.short_name),
                        home.score.clone().zip(away.score.clone()),
                    ),
                    _ => (event.name.clone(), None),
                };
                let score = score.filter(|_| !hidden);
                let score = score.map(|(home, away)| format!("{home} – {away}"));
                let clock = event.clock.clone().filter(|_| !hidden).unwrap_or_default();
                let note = [event.league.clone(), clock];
                let note: Vec<String> = note.into_iter().filter(|n| !n.is_empty()).collect();
                let logo = event.league_logo.clone();
                let logo = logo.and_then(|url| picture(&url, pts(36., window), window, cx));
                let id = SharedString::from(format!("match-{}", event.id));
                Some(
                    ui::bare(id, name.clone(), cx)
                        .w_full()
                        .p(pt(12.))
                        .gap(pt(14.))
                        .rounded(pt(16.))
                        .hover(|style| style.bg(look::fill()))
                        .child(
                            div()
                                .size(pt(36.))
                                .flex_none()
                                .flex()
                                .items_center()
                                .justify_center()
                                .children(logo.map(|logo| {
                                    img(logo).size_full().object_fit(ObjectFit::Contain)
                                })),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(div().truncate().child(name))
                                .child(
                                    ui::faint(note.join(" · "))
                                        .text_size(pt(13.))
                                        .font_weight(FontWeight::MEDIUM)
                                        .truncate(),
                                ),
                        )
                        .children(score.map(|score| div().flex_none().child(score)))
                        .on_click(move |_, window, cx| {
                            let wanted = Ask {
                                kind: title.r#type.clone(),
                                title_id: title.id.clone(),
                                video_id: title.id.clone(),
                                source_id: None,
                                live: true,
                                name: title.name.clone(),
                            };
                            shell::play(wanted, window, cx);
                        }),
                )
            })
            .collect();
        div()
            .child(ui::subheading("On now", cx).px(pt(10.)).pb(pt(12.)))
            .children(lines)
            .when(none, |list| {
                list.child(ui::faint("Nothing else is on.").px(pt(10.)))
            })
    }
}

/// Of a whole day, shared with the page of sport.
pub(super) type Day = Option<Arc<SportDay>>;
