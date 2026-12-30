//! The rows of Home: which ones, in what order, under what name.

use std::collections::HashSet;

use film_core::catalog::home::{RowChange, RowSetting};
use film_core::error::Result;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

use super::Settings;
use crate::engine::{Loaded, ask};
use crate::glass::Switch;
use crate::icons::{Icon, icon};
use crate::look;
use crate::shell::{self, Back};
use crate::ui::{self, pt, pts};
use crate::words;

/// The height of a row, in points.
const HIGH: f32 = 58.;

/// A row taken by its grip.
struct Drag {
    id: String,
    /// Where the mouse was when it was taken, and where it is.
    from: Pixels,
    at: Pixels,
}

struct Renaming {
    id: String,
    before: String,
    field: Entity<InputState>,
    _events: Subscription,
}

#[derive(Default)]
pub(super) struct Rows {
    rows: Loaded<Vec<RowSetting>>,
    /// Those that were on when the page opened stay where they are once switched off.
    kept: HashSet<String>,
    all: bool,
    renaming: Option<Renaming>,
    drag: Option<Drag>,
    /// Where the last one was let go: it goes to its place from there.
    dropped: Option<(String, f32)>,
    asking: Option<Task<()>>,
}

impl Settings {
    pub(super) fn load_rows(&mut self, cx: &mut Context<Self>) {
        self.rows.asking = Some(ask(
            cx,
            |core| async move { core.home_rows().await },
            |this, rows, _| this.rows.settle(rows),
        ));
    }

    fn change_row(&mut self, change: RowChange, cx: &mut Context<Self>) {
        // On screen at once.
        if let Loaded::Ready(rows) = &mut self.rows.rows
            && let Some(at) = rows.iter().position(|row| row.id == change.id)
        {
            if let Some(hidden) = change.hidden {
                rows[at].hidden = hidden;
            }
            if let Some(to) = change.position {
                let row = rows.remove(at);
                rows.insert(to.min(rows.len()), row);
            }
        }
        self.rows.asking = Some(ask(
            cx,
            |core| async move { core.change_home_rows(&[change]).await },
            |this, rows: Result<Vec<RowSetting>>, cx| match rows {
                Ok(rows) => this.rows.settle(Ok(rows)),
                Err(error) => {
                    let text = words::error(&error);
                    cx.defer(|cx| shell::say(cx, text));
                    this.load_rows(cx);
                }
            },
        ));
        cx.notify();
    }

    /// The row `id` takes the place of the row `target`.
    fn move_row(&mut self, id: String, target: &str, cx: &mut Context<Self>) {
        let rows = self.rows.rows.ready().into_iter().flatten();
        let position = rows.into_iter().position(|row| row.id == target);
        if position.is_some() && id != target {
            let change = RowChange {
                id,
                position,
                ..Default::default()
            };
            self.change_row(change, cx);
        }
    }

    /// The ids of the group of a row: those on screen first, or those behind "more".
    fn group_of(&self, id: &str) -> Vec<String> {
        let (on, rest) = self.rows.groups();
        let has = on.iter().any(|row| row.id == id);
        let group = if has { on } else { rest };
        group.into_iter().map(|row| row.id.clone()).collect()
    }

    fn let_go(&mut self, window: &Window, cx: &mut Context<Self>) {
        let Some(drag) = self.rows.drag.take() else {
            return;
        };
        let group = self.group_of(&drag.id);
        let Some(from) = group.iter().position(|id| *id == drag.id) else {
            return;
        };
        let moved = f32::from(drag.at - drag.from) / f32::from(pts(1., window));
        let to = place(from, moved, group.len());
        let before = self.rows.on_count(&drag.id);
        self.rows.dropped = Some((drag.id.clone(), (before + from) as f32 * HIGH + moved));
        self.move_row(drag.id, &group[to], cx);
        cx.notify();
    }

    fn rename(&mut self, row: &str, window: &mut Window, cx: &mut Context<Self>) {
        let rows = self.rows.rows.ready().into_iter().flatten();
        let Some(row) = rows.into_iter().find(|one| one.id == row) else {
            return;
        };
        let (id, name) = (row.id.clone(), words::row(row, None));
        let field = cx.new(|cx| InputState::new(window, cx).placeholder("Its usual name"));
        // Not `default_value`: it leaves the cursor before the name.
        field.update(cx, |field, cx| field.set_value(name.clone(), window, cx));
        let events = cx.subscribe(&field, |this, _, event, cx| {
            if matches!(event, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                this.save_name(cx);
            }
        });
        field.update(cx, |field, cx| field.focus(window, cx));
        self.rows.renaming = Some(Renaming {
            id,
            before: name,
            field,
            _events: events,
        });
        cx.notify();
    }

    fn save_name(&mut self, cx: &mut Context<Self>) {
        let Some(renaming) = self.rows.renaming.take() else {
            return;
        };
        let name = renaming.field.read(cx).value().trim().to_owned();
        // Saving the same name would keep it even when the addon changes it.
        if name != renaming.before {
            let change = RowChange {
                id: renaming.id,
                name: Some(name),
                ..Default::default()
            };
            self.change_row(change, cx);
        }
        cx.notify();
    }

    fn row_line(&self, row: &RowSetting, cx: &mut Context<Self>) -> Stateful<Div> {
        let name = words::row(row, None);
        let id = row.id.clone();
        let (page, keys) = (cx.weak_entity(), cx.weak_entity());
        let (taken, moved) = (id.clone(), id.clone());
        let grip = ui::bare(
            SharedString::from(format!("grip-{id}")),
            format!("Move {name}"),
            cx,
        )
        .size(pt(34.))
        .rounded(pt(9.))
        .cursor_grab()
        .hover(|style| style.bg(look::fill()))
        .child(icon(Icon::Grip, pt(18.)).opacity(0.55))
        .on_mouse_down(MouseButton::Left, move |event, window, cx| {
            let (id, y) = (taken.clone(), event.position.y);
            let _ = page.update(cx, |this, cx| {
                this.rows.drag = Some(Drag { id, from: y, at: y });
                cx.notify();
            });
            window.refresh();
        })
        .on_key_down(move |event, _, cx| {
            let by: isize = match event.keystroke.key.as_str() {
                "up" => -1,
                "down" => 1,
                _ => return,
            };
            cx.stop_propagation();
            let _ = keys.update(cx, |this, cx| {
                let group = this.group_of(&moved);
                let at = group.iter().position(|id| *id == moved);
                let to = at.and_then(|at| at.checked_add_signed(by));
                if let Some(target) = to.and_then(|to| group.get(to)) {
                    this.move_row(moved.clone(), target, cx);
                }
            });
        });
        let renaming = self.rows.renaming.as_ref().filter(|r| r.id == id);
        let middle = match renaming {
            Some(renaming) => {
                let cancel = cx.weak_entity();
                div()
                    .flex_1()
                    .min_w_0()
                    .on_action(move |_: &Back, _, cx| {
                        let _ = cancel.update(cx, |this, cx| {
                            this.rows.renaming = None;
                            cx.notify();
                        });
                    })
                    .child(ui::field(&renaming.field, "row-name", false).h(pt(40.)))
            }
            None => {
                let (page, renamed) = (cx.weak_entity(), id.clone());
                div().flex_1().min_w_0().flex().child(
                    ui::bare(
                        SharedString::from(format!("name-{id}")),
                        format!("Rename {name}"),
                        cx,
                    )
                    .flex_shrink(1.)
                    .min_w_0()
                    .h(pt(36.))
                    .px(pt(8.))
                    .rounded(pt(9.))
                    .hover(|style| style.bg(look::fill()))
                    .when(row.hidden, |name| name.text_color(look::dim()))
                    .child(div().truncate().child(name.clone()))
                    .on_click(move |_, window, cx| {
                        let _ = page.update(cx, |this, cx| this.rename(&renamed, window, cx));
                    }),
                )
            }
        };
        let (page, switched) = (cx.weak_entity(), id.clone());
        let switch = Switch::new(
            SharedString::from(format!("shown-{id}")),
            format!("Show {name}"),
            !row.hidden,
            move |on, _, cx| {
                let change = RowChange {
                    id: switched.clone(),
                    hidden: Some(!on),
                    ..Default::default()
                };
                let _ = page.update(cx, |this, cx| this.change_row(change, cx));
            },
        );
        div()
            .id(SharedString::from(format!("row-{id}")))
            .absolute()
            .left_0()
            .right_0()
            .h(pt(HIGH))
            .pl(pt(12.))
            .pr(pt(22.))
            .flex()
            .items_center()
            .gap(pt(6.))
            .font_weight(FontWeight::SEMIBOLD)
            .child(grip)
            .child(middle)
            .child(switch)
    }

    pub(super) fn home_rows(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        match &self.rows.rows {
            Loaded::Ready(rows) if !rows.is_empty() => {}
            Loaded::Ready(_) => return ui::faint("No row yet.").into_any_element(),
            Loaded::Waiting => {
                return ui::blank(relative(1.), pt(HIGH * 4.), cx).into_any_element();
            }
            Loaded::Failed(error) => {
                let page = cx.weak_entity();
                let again = move |_: &mut Window, cx: &mut App| {
                    let _ = page.update(cx, |this, cx| this.load_rows(cx));
                };
                return ui::failed(error, again, cx);
            }
        }
        let (on, rest) = self.rows.groups();
        let hidden = rest.len();
        let mut groups = vec![on];
        if self.rows.all {
            groups.push(rest);
        }
        let count: usize = groups.iter().map(Vec::len).sum();
        let one = f32::from(pts(1., window));
        let mut before = 0;
        let mut lines = Vec::new();
        let mut taken = None;
        for group in groups {
            let drag = self.rows.drag.as_ref().and_then(|drag| {
                let from = group.iter().position(|row| row.id == drag.id)?;
                let moved = f32::from(drag.at - drag.from) / one;
                Some((from, place(from, moved, group.len()), moved))
            });
            for (n, row) in group.iter().enumerate() {
                let line = self.row_line(row, cx).when(before + n > 0, |line| {
                    line.child(
                        div()
                            .absolute()
                            .top_0()
                            .left(pt(56.))
                            .right(pt(18.))
                            .h(px(1.))
                            .bg(look::line()),
                    )
                });
                if let Some((from, _, moved)) = drag.filter(|(from, ..)| *from == n) {
                    let top = (before + from) as f32 * HIGH + moved;
                    taken = Some(line.top(pt(top)).rounded(pt(16.)).bg(look::fill_more()));
                    continue;
                }
                // The others make room.
                let slot = match drag {
                    Some((from, to, _)) if n > from && n <= to => n - 1,
                    Some((from, to, _)) if n < from && n >= to => n + 1,
                    _ => n,
                };
                let wanted = (before + slot) as f32 * HIGH;
                let first = match &self.rows.dropped {
                    Some((id, at)) if *id == row.id => *at,
                    _ => wanted,
                };
                let id = SharedString::from(format!("top-{}", row.id));
                let top = ui::eased(id, first, wanted, 0.3, window, cx);
                lines.push(line.top(pt(top)));
            }
            before += group.len();
        }
        // Over the others.
        lines.extend(taken);
        let follow = self.rows.drag.is_some().then(|| {
            let page = cx.weak_entity();
            canvas(
                |_, _, _| {},
                move |_, (), window, _| {
                    let moving = page.clone();
                    window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                        if phase == DispatchPhase::Capture {
                            let y = event.position.y;
                            let _ = moving.update(cx, |this, cx| {
                                if let Some(drag) = &mut this.rows.drag {
                                    drag.at = y;
                                    cx.notify();
                                }
                            });
                            window.refresh();
                        }
                    });
                    window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
                        if phase == DispatchPhase::Capture && event.button == MouseButton::Left {
                            let _ = page.update(cx, |this, cx| this.let_go(window, cx));
                            window.refresh();
                        }
                    });
                },
            )
            .absolute()
            .size_0()
        });
        let more = (hidden > 0).then(|| {
            let name = match self.rows.all {
                true => "Show fewer rows".to_owned(),
                false if hidden == 1 => "Show 1 more row".to_owned(),
                false => format!("Show {hidden} more rows"),
            };
            div()
                .pt(pt(12.))
                .flex()
                .child(
                    ui::small("more-rows", name, cx).on_click(cx.listener(|this, _, _, cx| {
                        this.rows.all = !this.rows.all;
                        cx.notify();
                    })),
                )
        });
        div()
            .child(
                div()
                    .relative()
                    .h(pt(count as f32 * HIGH))
                    .rounded(pt(22.))
                    .bg(look::fill())
                    // shortcut: sixty rows are all drawn, cull them if there are ever hundreds.
                    .children(lines)
                    .children(follow),
            )
            .children(more)
            .into_any_element()
    }
}

/// The place a row of a group reaches when moved `by` points from its place `from`.
fn place(from: usize, by: f32, count: usize) -> usize {
    let moved = from as isize + (by / HIGH).round() as isize;
    moved.clamp(0, count.saturating_sub(1) as isize) as usize
}

impl Rows {
    fn settle(&mut self, rows: Result<Vec<RowSetting>>) {
        let first = self.rows.ready().is_none();
        self.rows.settle(rows);
        if first {
            let on = self.rows.ready().into_iter().flatten();
            self.kept = on.filter(|r| !r.hidden).map(|r| r.id.clone()).collect();
        }
    }

    /// Those on screen, then those behind "more".
    fn groups(&self) -> (Vec<&RowSetting>, Vec<&RowSetting>) {
        let rows = self.rows.ready().into_iter().flatten();
        rows.partition(|row| !row.hidden || self.kept.contains(&row.id))
    }

    /// How many rows are above the group of this one.
    fn on_count(&self, id: &str) -> usize {
        let (on, _) = self.groups();
        match on.iter().any(|row| row.id == id) {
            true => 0,
            false => on.len(),
        }
    }
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    #[test]
    fn a_dragged_row_stays_in_its_group() {
        assert_eq!(place(2, HIGH * 1.4, 5), 3);
        assert_eq!(place(2, -HIGH * 9., 5), 0);
        assert_eq!(place(2, HIGH * 9., 5), 4);
        assert_eq!(place(2, HIGH * 0.4, 5), 2);
    }
}
