//! The movies that go together: the row of the well-known sagas, and the page of one of them.

use film_core::catalog::families::SagaName;
use gpui_kit::*;

use crate::engine::ask;
use crate::look;
use crate::pictures::{Finish, finished};
use crate::shell::{self, Route};
use crate::ui::{self, Card, EDGE, Grid, Hover, Scroll, TOP, pt, pts};
use crate::words;

/// Until its picture is there.
const NIGHT: u32 = 0x2a2f38;

pub fn row_height(cx: &App) -> f32 {
    ui::row_height(ui::wide(cx).1)
}

pub fn row(sagas: &[SagaName], window: &mut Window, cx: &mut App) -> Div {
    let shape = ui::wide(cx);
    let draw = |n: usize, window: &mut Window, cx: &mut App| {
        tile(&sagas[n], shape, window, cx).into_any_element()
    };
    let rail = ui::rail("sagas", sagas.len(), shape, 0., draw, window, cx);
    ui::row("sagas-row", "Sagas", None, rail, cx)
}

fn tile(saga: &SagaName, shape: (f32, f32), window: &mut Window, cx: &mut App) -> Stateful<Div> {
    let id = ElementId::from(SharedString::from(format!("saga-{}", saga.name)));
    let hover = window.use_keyed_state((id.clone(), "hover"), cx, |_, _| Hover::default());
    // The server of pictures that the addons use knows them by their IMDb id.
    let first = saga.movies.first().map(String::as_str).unwrap_or_default();
    let url = format!("https://images.metahub.space/background/small/{first}/img");
    let width = pts(shape.0 * 1.05, window);
    let picture = finished(&url, width, Finish::Plain, window, cx);
    let corner = pts(ui::corners(cx), window);
    let (shade, rim) = (ui::shade(0.75, 0.85, cx), ui::rim(cx));
    let count = words::movies(saga.movies.len());
    let title = div()
        .text_size(pt(18.))
        .line_height(relative(1.25))
        .font_weight(FontWeight::BOLD)
        .truncate()
        .child(saga.name.clone());
    let under = div()
        .text_size(pt(13.5))
        .text_color(look::ink().opacity(0.8))
        .child(count.clone());
    let face = ui::growing(
        &hover,
        shape,
        0.05,
        |frame| {
            frame
                .bg(rgb(NIGHT))
                .children(picture.map(|picture| ui::cover(picture, corner)))
                .child(shade)
                .child(rim)
                .child(
                    div()
                        .absolute()
                        .left(pt(16.))
                        .right(pt(16.))
                        .bottom(pt(12.))
                        .child(title)
                        .child(under),
                )
        },
        cx,
    );
    let route = Route::Saga(saga.clone());
    ui::bare(id, format!("{}, {count}", saga.name), cx)
        .rounded(pt(ui::corners(cx)))
        .hover(|style| style)
        .child(face)
        .on_click(move |_, window, cx| shell::go(route.clone(), window, cx))
}

/// The movies of a saga, in the order to watch them.
pub struct Saga {
    name: SharedString,
    grid: Entity<Grid>,
    scroll: Entity<Scroll>,
    /// How many are there. `None` until they come.
    count: Option<usize>,
    _asking: Task<()>,
}

impl Saga {
    pub fn new(saga: SagaName, cx: &mut Context<Self>) -> Self {
        let movies = saga.movies.into_iter().map(|id| ("movie".to_owned(), id));
        let movies: Vec<_> = movies.collect();
        let asking = ask(
            cx,
            |core| async move { Ok(core.pages_of(movies).await) },
            |this: &mut Self, titles, cx| {
                let cards = titles.into_iter().flatten().enumerate();
                let cards: Vec<Card> = cards
                    .map(|(n, title)| Card {
                        rank: Some(n + 1),
                        ..Card::from(title)
                    })
                    .collect();
                this.count = Some(cards.len());
                this.grid.update(cx, |grid, cx| grid.set(cards, cx));
            },
        );
        Self {
            name: saga.name.into(),
            grid: cx.new(|_| Grid::new()),
            scroll: cx.new(|_| Scroll::default()),
            count: None,
            _asking: asking,
        }
    }
}

impl Render for Saga {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        look::follow(None, cx);
        let before = TOP + 72.;
        let offset = self.scroll.read(cx).offset();
        let content = match self.count {
            None => ui::waiting(cx),
            Some(0) => ui::faint("No addon knows these movies.").into_any_element(),
            Some(_) => ui::grid(&self.grid, &self.scroll, before, window, cx).into_any_element(),
        };
        div()
            .size_full()
            .relative()
            .child(
                ui::scrolling("saga", &self.scroll, window, cx)
                    .size_full()
                    .px(pt(EDGE))
                    .child(
                        div()
                            .flex_none()
                            .h(pt(before))
                            .pt(pt(TOP))
                            .child(ui::heading(self.name.clone(), cx)),
                    )
                    .child(content)
                    .child(div().flex_none().h(pt(48.))),
            )
            .child(ui::top_edge(offset, window, cx))
    }
}
