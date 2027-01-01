//! The page of a title. It opens from the picture that was clicked and closes back into it: one
//! picture all the way, never a cut.

use std::sync::Arc;
use std::time::{Duration, Instant};

use film_core::catalog::content::{Episode, Meta, More, Title};
use film_core::error::Error;
use film_core::events::Event;
use film_core::playback::play::PlayRequest;
use film_core::services::tmdb::Person;
use film_core::watching::lists::{Feedback, TitleState, VideoState, Which};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

use crate::engine::{Loaded, ask, get_ready, on_change, tell};
use crate::glass::{Choices, Clock, Glass, glass, still};
use crate::icons::{Icon, icon};
use crate::look;
use crate::pages::home::list_button;
use crate::pictures::{picture, tones};
use crate::player::Ask;
use crate::prefs::{self, prefs};
use crate::shell::{self, Origin};
use crate::ui::{self, Card, EDGE, Hover, Line, Scroll, Shelf, TOP, pt, pts};
use crate::versions::{self, Chosen, Versions};
use crate::words;

/// Not for a page only passed through.
const GLANCE: Duration = Duration::from_millis(300);
/// A press outside a list closes it: the click that follows on its button does not open it again.
const SAME_CLICK: Duration = Duration::from_millis(300);
/// An episode, in points.
const SCENE: (f32, f32) = (248., 139.5);
/// Above this, the seasons are in a list.
const FEW_SEASONS: usize = 6;
/// Under the words of the first screen: the episodes.
const BELOW: f32 = 296.;

/// It is back in its card.
pub struct Closed;

pub struct TitlePage {
    kind: String,
    id: String,
    known: Option<Arc<Title>>,
    meta: Loaded<Arc<Meta>>,
    state: Option<TitleState>,
    more: Option<More>,
    similar: Option<Shelf>,
    /// The movies that go with it.
    saga: Option<Shelf>,
    /// The episode the buttons are about. The one to watch next until the user picks another.
    picked: Option<String>,
    season: Option<u32>,
    versions: Option<Entity<Versions>>,
    _chosen: Option<Subscription>,
    choosing: bool,
    closed_at: Option<Instant>,
    scroll: Entity<Scroll>,
    origin: Origin,
    opening: SpringState,
    clock: Clock,
    closing: bool,
    asking: [Task<()>; 4],
    hunting: Task<()>,
    /// The video already looked for.
    ready_for: Option<String>,
    _changes: Subscription,
}

impl EventEmitter<Closed> for TitlePage {}

fn ease(x: f32) -> f32 {
    let x = x.clamp(0., 1.);
    x * x * (3. - 2. * x)
}

impl TitlePage {
    pub fn new(
        kind: String,
        id: String,
        known: Option<Arc<Title>>,
        origin: Origin,
        cx: &mut Context<Self>,
    ) -> Self {
        let route = format!("/v1/meta/{kind}/{id}");
        let changes = on_change(cx, move |this, event, cx| match event {
            Event::ContentUpdated { path } if *path == route => this.load(cx),
            Event::Resync | Event::AddonsChanged | Event::AccountsChanged => {
                this.load(cx);
                this.load_more(cx);
                // What was found and opened in advance was thrown away.
                if let Some(request) = this.request().filter(|_| this.ready_for.is_some()) {
                    get_ready(request, cx);
                }
            }
            Event::LibraryChanged => this.load_state(cx),
            Event::WatchingChanged { title_id, .. } if *title_id == this.id => {
                // What was picked is watched: back to the one that follows.
                if !this.choosing {
                    this.picked = None;
                }
                this.load_state(cx);
            }
            _ => {}
        });
        let mut page = Self {
            kind,
            id,
            known,
            meta: Loaded::Waiting,
            state: None,
            more: None,
            similar: None,
            saga: None,
            picked: None,
            season: None,
            versions: None,
            _chosen: None,
            choosing: false,
            closed_at: None,
            scroll: cx.new(|_| Scroll::default()),
            origin,
            opening: still(0.),
            clock: Clock::default(),
            closing: false,
            asking: std::array::from_fn(|_| Task::ready(())),
            hunting: Task::ready(()),
            ready_for: None,
            _changes: changes,
        };
        page.load(cx);
        page.load_state(cx);
        page.load_more(cx);
        page
    }

    /// 0 in its card, 1 over the whole window.
    pub fn opened(&self) -> f32 {
        self.opening.position
    }

    /// What is open above it first, then itself.
    pub fn close(&mut self, cx: &mut Context<Self>) {
        match self.choosing {
            true => self.choosing = false,
            false => self.closing = true,
        }
        cx.notify();
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        let (kind, id) = (self.kind.clone(), self.id.clone());
        self.asking[0] = ask(
            cx,
            |core| async move { core.meta(&kind, &id).await },
            |this, meta, cx| {
                crate::mark("title here");
                this.meta.settle(meta);
                this.settle(cx);
            },
        );
    }

    fn load_state(&mut self, cx: &mut Context<Self>) {
        let (kind, id) = (self.kind.clone(), self.id.clone());
        self.asking[1] = ask(
            cx,
            |core| async move { core.title_state(&kind, &id).await },
            |this, state, cx| {
                this.state = state.ok().or(this.state.take());
                this.settle(cx);
            },
        );
    }

    fn load_more(&mut self, cx: &mut Context<Self>) {
        let (kind, id) = (self.kind.clone(), self.id.clone());
        self.asking[2] = ask(
            cx,
            |core| async move { core.more(&kind, &id).await },
            |this, more, _| {
                let Ok(mut more) = more else { return };
                let cards: Vec<Card> = more.similar.drain(..).map(Card::from).collect();
                if !cards.is_empty() {
                    let id = format!("similar-{}", this.id);
                    this.similar = Some(Shelf::new(id, "More like this", cards, None));
                }
                this.more = Some(more);
            },
        );
        let (kind, id) = (self.kind.clone(), self.id.clone());
        self.asking[3] = ask(
            cx,
            |core| async move { core.saga(&kind, &id).await },
            |this, saga, _| {
                let Ok(Some(saga)) = saga else { return };
                let movies = saga.titles.iter().filter(|t| t.r#type == "movie");
                let name = match this.kind == "series" {
                    true => saga.name,
                    false => format!("{} · {}", saga.name, words::movies(movies.count())),
                };
                let cards = saga.titles.into_iter().map(|title| Card {
                    note: (title.id == this.id).then(|| "This one".to_owned()),
                    ..Card::from(title)
                });
                let id = format!("saga-{}", this.id);
                this.saga = Some(Shelf::new(id, name, cards.collect(), None));
            },
        );
    }

    /// Something more is known: the season to show, and the best version. It is found and opened
    /// while the user reads, so that Play starts at once.
    fn settle(&mut self, cx: &mut Context<Self>) {
        // Without what was watched, the first episode would be taken for the next one.
        if self.state.is_none() {
            return;
        }
        if let (None, Some(meta), Some(video)) = (self.season, self.meta.ready(), self.video()) {
            let mut shown = meta
                .episodes
                .iter()
                .filter(|e| e.season == episode_of(meta, &video));
            let place = shown.position(|episode| episode.video_id == video);
            self.season = episode_of(meta, &video);
            // The one before is seen too: it is not the first.
            let first = place.unwrap_or(0).saturating_sub(1);
            ui::start_rail(rail_of(&self.id, self.season), first, cx);
        }
        let Some(request) = self
            .request()
            .filter(|r| self.ready_for.as_ref() != Some(&r.video_id))
        else {
            return;
        };
        self.ready_for = Some(request.video_id.clone());
        // Those of another episode.
        self.versions = None;
        self.hunting = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(GLANCE).await;
            let _ = this.update(cx, |this, cx| {
                get_ready(request.clone(), cx);
                let versions = cx.new(|cx| Versions::new(request.clone(), cx));
                // Another one than expected: it is opened now, not when Play is pressed.
                let chosen = cx.subscribe(&versions, move |_, _, chosen: &Chosen, cx| {
                    let source_id = Some(chosen.0.clone());
                    get_ready(
                        PlayRequest {
                            source_id,
                            ..request.clone()
                        },
                        cx,
                    );
                });
                this._chosen = Some(chosen);
                this.versions = Some(versions);
                cx.notify();
            });
        });
    }

    fn request(&self) -> Option<PlayRequest> {
        Some(PlayRequest {
            title_id: Some(self.id.clone()),
            ..PlayRequest::new(&self.kind, &self.video()?)
        })
    }

    /// The video the buttons are about.
    fn video(&self) -> Option<String> {
        let meta = match &self.meta {
            Loaded::Ready(meta) => meta,
            // A movie plays without its page.
            Loaded::Failed(_) if self.kind == "movie" => return Some(self.id.clone()),
            _ => return None,
        };
        if meta.episodes.is_empty() {
            return Some(meta.default_video_id.clone());
        }
        let next = || {
            let action = self.state.as_ref()?.action.as_ref()?;
            Some(action.video_id.clone())
        };
        let first = || Some(meta.episodes.first()?.video_id.clone());
        self.picked.clone().or_else(next).or_else(first)
    }

    fn play(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let source = self.versions.as_ref();
        let source = source.and_then(|versions| versions.read(cx).wanted());
        if let Some(video) = self.video() {
            self.play_video(video, source, window, cx);
        }
    }

    fn play_video(
        &mut self,
        video_id: String,
        source_id: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.choosing = false;
        let title = self.meta.ready().map(|meta| &meta.title);
        let name = title
            .or(self.known.as_deref())
            .map(|title| title.name.clone());
        let wanted = Ask {
            kind: self.kind.clone(),
            title_id: self.id.clone(),
            video_id,
            source_id,
            live: false,
            name: name.unwrap_or_default(),
        };
        cx.defer_in(window, move |_, window, cx| shell::play(wanted, window, cx));
    }

    /// An episode was clicked: which version, before anything plays. Two episodes do not have the
    /// same ones.
    fn choose_for(&mut self, video: String, cx: &mut Context<Self>) {
        if self.video().as_ref() != Some(&video) {
            self.picked = Some(video);
            self.settle(cx);
        }
        self.choosing = true;
        self.scroll.update(cx, |scroll, _| scroll.go(0.));
        cx.notify();
    }

    fn seen(&self, video: &str) -> Option<&VideoState> {
        let videos = &self.state.as_ref()?.videos;
        videos.iter().find(|state| state.video_id == video)
    }

    fn mark(&self, which: Which, watched: bool, cx: &mut App) {
        let (kind, title) = (self.kind.clone(), self.id.clone());
        tell(cx, move |core| async move {
            match watched {
                true => core.unmark_watched(&kind, &title, &which).await,
                false => core.mark_watched(&kind, &title, &which).await,
            }
        });
    }

    fn give_opinion(&self, value: Feedback, cx: &mut App) {
        let (kind, title) = (self.kind.clone(), self.id.clone());
        let now = self.state.as_ref().and_then(|state| state.feedback);
        let value = (now != Some(value)).then_some(value);
        tell(cx, move |core| async move {
            core.set_feedback(&kind, &title, value).await
        });
    }

    // ---- the first screen

    /// `Play S1 E2`, `Resume`...
    fn play_words(&self) -> String {
        let video = self.video();
        let next = self.state.as_ref().and_then(|state| state.action.as_ref());
        let next = next.filter(|action| Some(&action.video_id) == video.as_ref());
        let episode = video.as_ref().and_then(|video| {
            let meta = self.meta.ready()?;
            meta.episodes.iter().find(|e| e.video_id == *video)
        });
        match (next, episode) {
            (Some(action), _) => words::action(action),
            (None, Some(e)) => format!("Play {}", words::episode(e.season, e.episode)),
            (None, None) => "Play".to_owned(),
        }
    }

    fn buttons(&self, title: &Title, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let listed = self.state.as_ref().is_some_and(|state| state.in_library);
        let liked = self.state.as_ref().and_then(|state| state.feedback) == Some(Feedback::Like);
        let heart = match liked {
            true => icon(Icon::HeartFull, pt(20.)).text_color(look::accent(cx)),
            false => icon(Icon::Heart, pt(20.)),
        };
        let name = if liked { "You like it" } else { "I like it" };
        div()
            .flex()
            .gap(pt(10.))
            .mt(pt(22.))
            .child(
                ui::go("play", Icon::PlayFull, self.play_words(), cx)
                    .on_click(cx.listener(|this, _, window, cx| this.play(window, cx))),
            )
            .child(self.version_button(window, cx))
            .child(list_button("my-list", title, listed, window, cx))
            .children(self.watched_button(window, cx))
            .child(
                crate::glass::glass_button("like", window, cx)
                    .aria_label(name)
                    .aria_selected(liked)
                    .size(pt(48.))
                    .child(heart)
                    .tooltip(ui::tip(name))
                    .on_click(cx.listener(|this, _, _, cx| this.give_opinion(Feedback::Like, cx))),
            )
            .child(self.other_actions(window, cx))
    }

    fn version_button(&self, window: &mut Window, cx: &mut Context<Self>) -> Stateful<Div> {
        let versions = self.versions.as_ref();
        let label = versions.and_then(|versions| versions.read(cx).label());
        let button = crate::glass::glass_button("version", window, cx)
            .aria_label("Choose the version")
            .aria_expanded(self.choosing)
            .h(pt(48.))
            .pl(pt(20.))
            .pr(pt(14.))
            .gap(pt(9.))
            .text_size(pt(16.))
            .font_weight(FontWeight::SEMIBOLD)
            .whitespace_nowrap();
        let button = match label {
            Some((quality, language)) => button.child(quality).child(
                div()
                    .text_size(pt(14.))
                    .text_color(look::ink().opacity(0.72))
                    .child(language),
            ),
            None => button.child("Version"),
        };
        button
            .child(icon(Icon::Down, pt(20.)).opacity(0.8))
            .on_click(cx.listener(|this, _, _, cx| {
                let same = this.closed_at.is_some_and(|at| at.elapsed() < SAME_CLICK);
                this.choosing = !this.choosing && !same;
                cx.notify();
            }))
    }

    /// Only for a movie: the episodes have theirs.
    fn watched_button(&self, window: &mut Window, cx: &mut Context<Self>) -> Option<Stateful<Div>> {
        let meta = self.meta.ready().filter(|meta| meta.episodes.is_empty())?;
        let video = meta.default_video_id.clone();
        let watched = self.seen(&video).is_some_and(|state| state.watched);
        let name = match watched {
            true => "Watched. Take it back",
            false => "Mark as watched",
        };
        let drawing = icon(Icon::Eye, pt(20.));
        let drawing = match watched {
            true => drawing.text_color(look::accent(cx)),
            false => drawing,
        };
        let button = crate::glass::glass_button("watched", window, cx)
            .aria_label(name)
            .aria_selected(watched)
            .size(pt(48.))
            .child(drawing)
            .tooltip(ui::tip(name));
        Some(button.on_click(cx.listener(move |this, _, _, cx| {
            let which = Which {
                video_id: Some(video.clone()),
                season: None,
            };
            this.mark(which, watched, cx);
        })))
    }

    fn other_actions(&self, window: &mut Window, cx: &mut Context<Self>) -> ui::Menu {
        let feedback = self.state.as_ref().and_then(|state| state.feedback);
        let trailer = self.meta.ready().and_then(|meta| meta.trailers.first());
        let trailer = trailer.map(|id| format!("https://www.youtube.com/watch?v={id}"));
        let began = self
            .state
            .as_ref()
            .is_some_and(|state| !state.videos.is_empty());
        let mut lines = vec![
            (
                Other::Opinion(Feedback::Dislike),
                Icon::Dislike,
                "I don’t like it",
            ),
            (
                Other::Opinion(Feedback::NotForMe),
                Icon::Ban,
                "Never suggest it",
            ),
        ];
        if let Some(address) = trailer {
            lines.push((Other::Open(address), Icon::PlayBox, "Watch the trailer"));
        }
        if began {
            lines.push((Other::Forget, Icon::Trash, "Remove from what I watched"));
        }
        let chosen = lines.iter().position(|(what, ..)| match what {
            Other::Opinion(value) => feedback == Some(*value),
            _ => false,
        });
        let names: Vec<Line> = lines
            .iter()
            .map(|(_, drawing, name)| Line {
                name: (*name).into(),
                icon: Some(*drawing),
                ..Line::default()
            })
            .collect();
        let face = ui::round("other-actions", Icon::Dots, "More", window, cx);
        let this = cx.weak_entity();
        ui::Menu::new("other-menu", face, names, chosen, move |n, _, cx| {
            let what = lines[n].0.clone();
            let _ = this.update(cx, |this, cx| match what {
                Other::Opinion(value) => this.give_opinion(value, cx),
                Other::Open(address) => cx.open_url(&address),
                Other::Forget => {
                    let (kind, id) = (this.kind.clone(), this.id.clone());
                    tell(
                        cx,
                        |core| async move { core.forget_title(&kind, &id).await },
                    );
                }
            });
        })
    }

    /// The page of the versions, over the buttons: it has its own to play.
    fn versions_page(&self, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let wanted = if self.choosing { 1. } else { 0. };
        let shown = ui::eased("versions-shown", 0., wanted, 0.32, window, cx);
        if shown < 0.01 {
            return None;
        }
        let versions = self.versions.clone()?;
        let room = f32::from(window.viewport_size().height) / f32::from(pts(1., window));
        let room = room.max(700.);
        // Lower when the window has no room for it.
        let bottom = BELOW.min(room - 602.).max(24.);
        let play = cx.listener(|this, _: &ClickEvent, window, cx| this.play(window, cx));
        let play = versions::play_button(self.play_words(), cx, play);
        let page = div()
            .id("versions-page")
            .role(Role::Dialog)
            .aria_label("Choose the version")
            .occlude()
            .absolute()
            .left(pt(EDGE - 14.))
            .bottom(pt(bottom - 14. * (1. - shown)))
            .w(pt(versions::WIDTH))
            .opacity(shown.clamp(0., 1.))
            .child(glass(pts(26., window), Glass::Panel))
            .child(versions)
            .child(play)
            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                this.choosing = false;
                this.closed_at = Some(Instant::now());
                cx.notify();
            }));
        Some(deferred(page).with_priority(2).into_any_element())
    }

    /// Each part comes a little after the one before.
    fn part(&self, n: usize) -> Div {
        let shown = ease((self.opened() - 0.42 - n as f32 * 0.045) / 0.4);
        let low = (1. - self.opened().clamp(0., 1.)) * 26.;
        div().relative().top(pt(low)).opacity(shown)
    }

    fn head(&self, title: &Title, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let logo = ui::logo(title.logo.as_deref(), 440., 120., window, cx);
        let name = match logo {
            Some(logo) => self.part(0).child(logo),
            None => self.part(0).child(
                div()
                    .font_family(look::display(cx))
                    .text_size(pt(56.))
                    .line_height(relative(1.02))
                    .font_weight(FontWeight::EXTRA_BOLD)
                    .line_clamp(2)
                    .text_ellipsis()
                    .child(title.name.clone()),
            ),
        };
        let seasons = self.meta.ready().map(|meta| {
            let real = meta.seasons.iter().filter(|season| season.number > 0);
            real.count()
        });
        let seasons = seasons.filter(|count| *count > 0);
        let summary = title.description.clone().filter(|text| !text.is_empty());
        let buttons = self.buttons(title, window, cx);
        let failed = match &self.meta {
            Loaded::Failed(error) => Some(self.failed(error, cx)),
            _ => None,
        };
        div()
            .absolute()
            .left(pt(EDGE))
            .bottom(pt(BELOW))
            .w(pt(660.))
            .child(name)
            .child(
                self.part(1)
                    .child(ui::facts(title, seasons, cx).mt(pt(18.))),
            )
            .children(summary.map(|text| {
                self.part(2).child(
                    div()
                        .mt(pt(10.))
                        .max_w(pt(540.))
                        .text_size(pt(16.))
                        .line_height(relative(1.45))
                        .text_color(look::ink().opacity(0.88))
                        .line_clamp(3)
                        .text_ellipsis()
                        .child(text),
                )
            }))
            .child(self.part(3).child(buttons))
            .children(failed.map(|failed| self.part(3).mt(pt(18.)).child(failed)))
    }

    /// Why the page did not come, and a way to ask again.
    fn failed(&self, error: &Error, cx: &Context<Self>) -> AnyElement {
        let this = cx.weak_entity();
        let again = move |_: &mut Window, cx: &mut App| {
            let _ = this.update(cx, |this, cx| {
                this.meta = Loaded::Waiting;
                this.load(cx);
                cx.notify();
            });
        };
        ui::failed(error, again, cx)
    }

    // ---- the episodes

    fn seasons(&self, meta: &Meta, cx: &mut Context<Self>) -> Div {
        let numbers: Vec<u32> = meta.seasons.iter().map(|season| season.number).collect();
        let name = |number: &u32| match number {
            0 => "Specials".to_owned(),
            number => format!("Season {number}"),
        };
        let names: Vec<String> = numbers.iter().map(name).collect();
        let chosen = numbers
            .iter()
            .position(|number| Some(*number) == self.season);
        // What is not out yet cannot be watched: it does not count.
        let now = chrono::Utc::now().timestamp_millis();
        let shown = || meta.episodes.iter().filter(|e| e.season == self.season);
        let out = || shown().filter(|e| e.released_at.is_none_or(|at| at <= now));
        let seen = |e: &Episode| self.seen(&e.video_id).is_some_and(|state| state.watched);
        let all_seen = out().next().is_some() && out().all(seen);
        let count = match shown().count() {
            1 => "1 episode".to_owned(),
            count => format!("{count} episodes"),
        };
        let first = shown().find_map(|e| e.released_at);
        let year = first.and_then(chrono::DateTime::from_timestamp_millis);
        let about = match year {
            Some(day) => format!("{count} · {}", day.format("%Y")),
            None => count,
        };
        let season = self.season;
        let this = cx.weak_entity();
        let picked = move |n: usize, _: &mut Window, cx: &mut App| {
            let _ = this.update(cx, |this, cx| {
                this.season = numbers.get(n).copied();
                cx.notify();
            });
        };
        let few = names.len() <= FEW_SEASONS;
        let line = div()
            .ml(pt(EDGE - if few { 16. } else { 0. }))
            .h(pt(44.))
            .flex()
            .items_center()
            .gap(pt(10.));
        let line = match (names.len(), few) {
            (0 | 1, _) => line.child(
                ui::subheading("Episodes", cx)
                    .ml(pt(16.))
                    .text_size(pt(18.)),
            ),
            (_, true) => line.child(Choices::new("seasons", names, chosen, picked)),
            (_, false) => {
                let lines = names.into_iter().map(Line::from).collect();
                line.child(ui::select("seasons", "Season", lines, chosen, cx, picked))
            }
        };
        let name = match all_seen {
            true => "Season watched. Take it back",
            false => "Mark the season as watched",
        };
        let drawing = icon(Icon::Eye, pt(20.));
        let drawing = match all_seen {
            true => drawing.text_color(look::accent(cx)),
            false => drawing,
        };
        line.child(
            ui::bare("season-watched", name, cx)
                .size(pt(44.))
                .rounded_full()
                .opacity(0.8)
                .hover(|style| style.opacity(1.))
                .child(drawing)
                .tooltip(ui::tip(name))
                .on_click(cx.listener(move |this, _, _, cx| {
                    let which = Which {
                        video_id: None,
                        season,
                    };
                    this.mark(which, all_seen, cx);
                })),
        )
        .child(ui::faint(about).text_size(pt(14.)).truncate())
    }

    fn episodes(&self, meta: &Arc<Meta>, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let shown: Vec<usize> = (0..meta.episodes.len())
            .filter(|n| self.season.is_none() || meta.episodes[*n].season == self.season)
            .collect();
        let this = cx.weak_entity();
        let tile = |n: usize, window: &mut Window, cx: &mut App| {
            let episode = &meta.episodes[shown[n]];
            self.episode(episode, &this, window, cx).into_any_element()
        };
        let rail = ui::rail(
            rail_of(&self.id, self.season),
            shown.len(),
            (SCENE.0, SCENE.1 + 50.),
            50.,
            tile,
            window,
            cx,
        );
        div().w_full().child(self.seasons(meta, cx)).child(rail)
    }

    fn episode(
        &self,
        episode: &Episode,
        this: &WeakEntity<Self>,
        window: &mut Window,
        cx: &mut App,
    ) -> Div {
        let video = episode.video_id.clone();
        let state = self.seen(&video);
        let watched = state.is_some_and(|state| state.watched);
        let done = state.and_then(|state| {
            let at = state.resume_ms?;
            (state.duration_ms > 0).then_some(at as f32 / state.duration_ms as f32)
        });
        let chosen = self.video().as_ref() == Some(&video);
        let now = chrono::Utc::now().timestamp_millis();
        let coming = episode.released_at.filter(|at| *at > now);
        // What was not watched may say too much.
        let hide = prefs(cx).on(prefs::HIDE_UNSEEN) && !watched && done.is_none();
        let id = SharedString::from(format!("episode-{video}"));
        let hover = window.use_keyed_state((ElementId::from(id.clone()), "hover"), cx, |_, _| {
            Hover::default()
        });
        let width = pts(SCENE.0 * 1.05, window);
        let scene = episode.thumbnail.as_deref();
        let finish = match hide {
            true => crate::pictures::Finish::Hidden,
            false => crate::pictures::Finish::Plain,
        };
        let scene = scene.and_then(|url| crate::pictures::finished(url, width, finish, window, cx));
        let corner = pts(ui::corners(cx), window);
        let left = state.and_then(|state| {
            let left = state.duration_ms.checked_sub(state.resume_ms?)?;
            Some(format!("{} left", words::length(left)))
        });
        let mark = |drawing: Icon| {
            div()
                .absolute()
                .right(pt(8.))
                .top(pt(8.))
                .size(pt(26.))
                .rounded_full()
                .flex()
                .items_center()
                .justify_center()
                .bg(black().opacity(0.55))
                .child(icon(drawing, pt(15.)))
        };
        let number = episode
            .episode
            .map(|n| format!("{n}. "))
            .unwrap_or_default();
        let name = format!("{number}{}", episode.name);
        let (shade, rim, bar) = (
            ui::shade(0.5, 0.75, cx),
            ui::rim(cx),
            done.map(|done| ui::bar(done, cx)),
        );
        let face = ui::growing(
            &hover,
            SCENE,
            0.05,
            |frame| {
                frame
                    .children(scene.map(|scene| ui::cover(scene, corner)))
                    .children(done.map(|_| shade))
                    .child(rim)
                    .when(watched, |frame| frame.child(mark(Icon::Check)))
                    .children(bar.map(|bar| {
                        div()
                            .absolute()
                            .left(pt(12.))
                            .right(pt(12.))
                            .bottom(pt(11.))
                            .flex()
                            .items_center()
                            .gap(pt(8.))
                            .text_size(pt(13.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(bar.w(pt(44.)))
                            .children(left)
                    }))
            },
            cx,
        );
        let note = match (coming, episode.released_at) {
            (Some(at), _) => format!("Comes out {}", words::date(at)),
            (None, Some(at)) => words::date(at),
            (None, None) => String::new(),
        };
        let about = episode.overview.clone().filter(|_| !hide);
        let says = name.clone();
        let tools = episode_tools(&id, watched, &video, this, cx);
        let played = this.clone();
        div()
            .w(pt(SCENE.0))
            .group("episode")
            .child(
                ui::bare(id, name.clone(), cx)
                    .relative()
                    .rounded(pt(ui::corners(cx)))
                    .hover(|style| style)
                    .when(coming.is_some(), |scene| scene.opacity(0.55))
                    .when(chosen, |scene| {
                        scene.shadow(vec![BoxShadow {
                            color: look::ink(),
                            offset: point(px(0.), px(0.)),
                            blur_radius: px(0.),
                            spread_radius: px(2.5),
                            inset: false,
                        }])
                    })
                    .child(face)
                    .when(coming.is_none(), |scene| scene.child(tools))
                    .when_some(about, |scene, text| scene.tooltip(ui::tip_about(text)))
                    .on_click(move |_, _, cx| match coming {
                        Some(at) => {
                            shell::say(cx, format!("{says} comes out {}.", words::date(at)));
                        }
                        None => {
                            let video = video.clone();
                            let _ = played.update(cx, |this, cx| {
                                this.choose_for(video, cx);
                            });
                        }
                    }),
            )
            .child(
                div()
                    .mt(pt(10.))
                    .text_size(pt(14.))
                    .line_height(relative(1.3))
                    .font_weight(FontWeight::SEMIBOLD)
                    .truncate()
                    .child(name),
            )
            .child(
                ui::faint(note)
                    .text_size(pt(13.))
                    .line_height(relative(1.35)),
            )
    }

    // ---- under the first screen

    fn people(&self, window: &mut Window, cx: &mut Context<Self>) -> Option<Div> {
        let more = self.more.as_ref().filter(|more| !more.cast.is_empty())?;
        let people = &more.cast[..more.cast.len().min(24)];
        let tile = |n: usize, window: &mut Window, cx: &mut App| {
            face(&people[n], window, cx).into_any_element()
        };
        let id = SharedString::from(format!("people-{}", self.id));
        let rail = ui::rail(
            id.clone(),
            people.len(),
            (112., 168.),
            64.,
            tile,
            window,
            cx,
        );
        Some(ui::row(
            (ElementId::from(id), "row"),
            "Cast",
            None,
            rail,
            cx,
        ))
    }

    fn credits(&self, meta: &Meta) -> Div {
        // With their photos when they are known, else on one line.
        let photos = self.more.as_ref().is_some_and(|more| !more.cast.is_empty());
        let cast = match photos {
            true => String::new(),
            false => meta
                .cast
                .iter()
                .take(12)
                .cloned()
                .collect::<Vec<_>>()
                .join(", "),
        };
        let lines = [
            ("Cast", cast),
            ("Directed by", meta.directors.join(", ")),
            ("Written by", meta.writers.join(", ")),
            ("Country", country(meta)),
            ("Awards", meta.awards.clone().unwrap_or_default()),
        ];
        let from_tmdb = self.more.as_ref().is_some_and(|more| more.from_tmdb);
        let lines = lines.into_iter().filter(|(_, text)| !text.is_empty());
        div()
            .px(pt(EDGE))
            .pb(pt(60.))
            .flex()
            .flex_col()
            .gap(pt(8.))
            .children(lines.map(|(name, text)| {
                div()
                    .flex()
                    .gap(pt(16.))
                    .child(ui::faint(name).flex_none().w(pt(110.)))
                    .child(div().max_w(pt(760.)).child(text))
            }))
            .when(from_tmdb, |lines| {
                lines.child(
                    ui::faint("Some of this comes from TMDB.")
                        .mt(pt(8.))
                        .text_size(pt(13.)),
                )
            })
    }

    // ---- the picture

    /// Moves on to the next picture of the opening.
    fn advance(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let wanted = if self.closing { 0. } else { 1. };
        let spring = look::motion(0.7, cx);
        if cx.reduce_motion() || spring.is_settled(self.opening, wanted, 0.0012) {
            self.opening = still(wanted);
            self.clock.stop();
            if self.closing {
                cx.emit(Closed);
            }
            return;
        }
        let past = self.clock.tick(window.refresh_interval(cx));
        self.opening = spring.step(self.opening, wanted, past);
        window.request_animation_frame();
    }

    fn behind(&self, title: Option<&Title>, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let opened = self.opened().clamp(0., 1.);
        let room = window.viewport_size();
        let whole = Bounds::new(point(px(0.), px(0.)), room);
        let from = self.origin.at.unwrap_or(whole);
        let side = |from: Pixels, to: Pixels| from + (to - from) * self.opened();
        let place = Bounds::from_corners(
            point(side(from.left(), px(0.)), side(from.top(), px(0.))),
            point(
                side(from.right(), room.width),
                side(from.bottom(), room.height),
            ),
        );
        let corner = match self.origin.at {
            Some(_) => pts(ui::corners(cx), window) * (1. - opened),
            None => px(0.),
        };
        let card = self.origin.picture.clone().zip(self.origin.at);
        // The very picture of the card, at the size it had there: it is already in memory.
        let card = card.and_then(|(url, at)| picture(&url, at.size.width, window, cx));
        let device = f32::from(room.width) * window.scale_factor();
        let url = title.and_then(|title| {
            let large = title.background_large.as_ref().filter(|_| device > 2200.);
            large.or(title.background.as_ref())
        });
        let large = url.and_then(|url| picture(url, room.width, window, cx));
        // A slower and larger one comes over the usual one.
        let usual = title.and_then(|title| title.background.as_deref());
        let large = large.or_else(|| picture(usual?, room.width, window, cx));
        let blend = match (&card, self.origin.at) {
            (Some(_), Some(_)) => ease((self.opened() - 0.12) / 0.4),
            _ => 1.,
        };
        let there = match self.origin.at {
            Some(_) => 1.,
            None => ease(opened * 1.7),
        };
        let layer = || div().absolute().inset_0().size_full();
        let paint = move |picture: Arc<RenderImage>| {
            canvas(
                |_, _, _| {},
                move |_, (), window, _| ui::paint_cover(place, &picture, corner, window),
            )
            .size_full()
        };
        let page = look::page(cx);
        let gone = page.opacity(0.);
        let scrolled = self.scroll.read(cx).offset() / f32::from(pts(420., window));
        let shade = layer()
            .opacity(ease((self.opened() - 0.3) / 0.6))
            .child(ui::veil(0., (page, 0.2), (gone, 0.76)))
            .child(ui::veil(0., (page.opacity(0.75), 0.24), (gone, 0.46)))
            .child(ui::veil(90., (page.opacity(0.78), 0.), (gone, 0.62)))
            .child(ui::veil(180., (black().opacity(0.5), 0.), (gone, 0.2)))
            .child(layer().bg(page.opacity(scrolled.clamp(0., 1.) * 0.9)));
        layer()
            .opacity(there)
            .overflow_hidden()
            .children(
                card.filter(|_| blend < 1.)
                    .map(|card| layer().child(paint(card))),
            )
            .children(large.map(|large| layer().opacity(blend).child(paint(large))))
            .child(shade)
    }
}

/// Under the mouse, on an episode: watched or not.
fn episode_tools(
    id: &SharedString,
    watched: bool,
    video: &str,
    page: &WeakEntity<TitlePage>,
    cx: &App,
) -> Div {
    let tool = |name: &'static str, drawing: Icon| {
        ui::bare(SharedString::from(format!("{id}-{name}")), name, cx)
            .size(pt(32.))
            .rounded_full()
            .bg(black().opacity(0.55))
            .hover(|style| style.bg(black().opacity(0.8)))
            .child(icon(drawing, pt(18.)))
            .tooltip(ui::tip(name))
    };
    let seen = match watched {
        true => "Not watched",
        false => "Mark as watched",
    };
    let (marked, video) = (page.clone(), video.to_owned());
    div()
        .absolute()
        .left(pt(8.))
        .top(pt(8.))
        .flex()
        .gap(pt(6.))
        .opacity(0.)
        .group_hover("episode", |style| style.opacity(1.))
        .child(tool(seen, Icon::Eye).on_click(move |_, _, cx| {
            cx.stop_propagation();
            let which = Which {
                video_id: Some(video.clone()),
                season: None,
            };
            let _ = marked.update(cx, |this, cx| this.mark(which, watched, cx));
        }))
}

#[derive(Clone)]
enum Other {
    Opinion(Feedback),
    Open(String),
    Forget,
}

fn rail_of(title: &str, season: Option<u32>) -> SharedString {
    format!("episodes-{title}-{}", season.unwrap_or_default()).into()
}

fn episode_of(meta: &Meta, video: &str) -> Option<u32> {
    let episode = meta.episodes.iter().find(|e| e.video_id == video)?;
    episode.season
}

/// An actor: the photo, the name, the role.
fn face(person: &Person, window: &mut Window, cx: &mut App) -> Div {
    let photo = person.photo.as_deref();
    let photo = photo.and_then(|url| picture(url, pts(112., window), window, cx));
    let letters: String = person
        .name
        .split_whitespace()
        .filter_map(|word| word.chars().next())
        .take(2)
        .collect();
    let none = photo.is_none();
    div()
        .w(pt(112.))
        .child(
            div()
                .relative()
                .size(pt(104.))
                .rounded_full()
                .bg(look::fill())
                .flex()
                .items_center()
                .justify_center()
                .when(none, |face| {
                    face.child(
                        div()
                            .text_size(pt(26.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(look::dim())
                            .child(letters),
                    )
                })
                .children(photo.map(|photo| ui::cover(photo, px(999.)))),
        )
        .child(
            div()
                .mt(pt(10.))
                .text_size(pt(14.))
                .line_height(relative(1.3))
                .font_weight(FontWeight::SEMIBOLD)
                .truncate()
                .child(person.name.clone()),
        )
        .children(person.character.clone().map(|role| {
            ui::faint(role)
                .text_size(pt(13.))
                .line_height(relative(1.35))
                .truncate()
        }))
}

/// Addons write `usa` as well as `Canada`.
fn country(meta: &Meta) -> String {
    let country = meta.country.clone().unwrap_or_default();
    match country.len() {
        0..=3 => country.to_uppercase(),
        _ => country,
    }
}

impl Render for TitlePage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.advance(window, cx);
        let meta = self.meta.ready().cloned();
        let known = self.known.clone();
        let title = meta.as_ref().map(|meta| &meta.title).or(known.as_deref());
        // On its way back, the page below has its own colour.
        if !self.closing {
            let url = title.and_then(|title| title.background.as_deref());
            look::follow(url.and_then(|url| tones(url, cx)), cx);
        }
        let behind = self.behind(title, window, cx);
        let page = div().size_full().relative().overflow_hidden().child(behind);
        let failed = match &self.meta {
            Loaded::Failed(error) if title.is_none() => Some(self.failed(error, cx)),
            _ => None,
        };
        if let Some(failed) = failed {
            return page.child(self.part(0).pt(pt(TOP)).px(pt(EDGE)).child(failed));
        }
        let Some(title) = title.cloned() else {
            return page;
        };
        let head = self.head(&title, window, cx);
        let series = meta.as_ref().filter(|meta| !meta.episodes.is_empty());
        let episodes = series.map(|meta| self.episodes(meta, window, cx));
        let movie = meta.is_some() && episodes.is_none();
        let similar = self.similar.clone();
        // A movie has no episodes: its saga takes their place, or what is close to it.
        let mut rows: Vec<Shelf> = self.saga.iter().cloned().chain(similar).collect();
        let first = (movie && !rows.is_empty()).then(|| rows.remove(0));
        let first = first.map(|shelf| shelf.scenes(SCENE).draw(window, cx));
        let then: Vec<_> = rows.iter().map(|shelf| shelf.draw(window, cx)).collect();
        let people = self.people(window, cx);
        let credits = meta.as_ref().map(|meta| self.credits(meta));
        let versions = self.versions_page(window, cx);
        let offset = self.scroll.read(cx).offset();
        // In a small window, the page scrolls: nothing is over something else.
        let room = window.viewport_size().height.max(pts(700., window));
        let bottom = div()
            .absolute()
            .left_0()
            .right_0()
            .bottom(pt(8.))
            .child(self.part(4).children(episodes).children(first));
        page.child(
            ui::scrolling("title", &self.scroll, window, cx)
                .size_full()
                .child(
                    div()
                        .relative()
                        .flex_none()
                        .w_full()
                        .h(room)
                        .child(head)
                        .child(bottom)
                        .children(versions),
                )
                .child(
                    self.part(5)
                        .pt(pt(24.))
                        .children(then)
                        .children(people)
                        .children(credits),
                ),
        )
        .child(ui::top_edge(offset, window, cx))
    }
}
