//! The addons: where titles, videos and subtitles come from. Their links are secrets: never shown.

use film_core::catalog::addons::{Addon, AddonChanges};
use film_core::catalog::content::SPORT;
use film_core::error::{Error, Result};
use film_core::storage::secret::Secret;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

use super::{Settings, line, outside, part, surface};
use crate::engine::{Loaded, ask, tell};
use crate::glass::Switch;
use crate::icons::{Icon, icon};
use crate::look;
use crate::pictures::picture;
use crate::ui::{self, pt, pts};
use crate::{shell, words};

pub(super) struct Addons {
    list: Loaded<Vec<Addon>>,
    /// The addon whose own page is on screen.
    pub(super) open: Option<String>,
    link: Entity<InputState>,
    new_link: Entity<InputState>,
    adding: bool,
    /// Its settings are open in the browser.
    configuring: Option<String>,
    wrong: Option<String>,
    new_wrong: Option<String>,
    asking: Task<()>,
    working: Task<()>,
}

impl Addons {
    pub(super) fn new(
        window: &mut Window,
        cx: &mut Context<Settings>,
        watching: &mut Vec<Subscription>,
    ) -> Self {
        let link =
            cx.new(|cx| InputState::new(window, cx).placeholder("Paste the link of an addon"));
        let new_link = cx.new(|cx| InputState::new(window, cx).placeholder("Paste its new link"));
        watching.push(
            cx.subscribe_in(&link, window, |this, _, event, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.add(window, cx);
                }
            }),
        );
        watching.push(
            cx.subscribe_in(&new_link, window, |this, _, event, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.save_link(window, cx);
                }
            }),
        );
        // Back from the browser: what was changed there shows at once.
        watching.push(cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active()
                && let Some(id) = this.addons.configuring.take()
            {
                tell(cx, |core| async move { core.refresh_addon(&id).await });
            }
        }));
        Self {
            list: Loaded::Waiting,
            open: None,
            link,
            new_link,
            adding: false,
            configuring: None,
            wrong: None,
            new_wrong: None,
            asking: Task::ready(()),
            working: Task::ready(()),
        }
    }
}

/// Empties a field from where there is no window at hand.
pub(super) fn empty(field: &Entity<InputState>, window: AnyWindowHandle, cx: &mut App) {
    let field = field.clone();
    cx.defer(move |cx| {
        // Closing: nothing left to empty.
        let _ = window.update(cx, |_, window, cx| {
            field.update(cx, |field, cx| field.set_value("", window, cx));
        });
    });
}

/// Titles and pictures, videos, sport, subtitles: addons are asked in order within one of these.
fn group_of(addon: &Addon) -> usize {
    let gives = |what: &str| addon.resources.iter().any(|r| r == what);
    if addon.types.iter().any(|t| t == SPORT) || addon.name.to_lowercase().contains("sport") {
        2
    } else if gives("stream") {
        1
    } else if gives("subtitles") && !gives("catalog") {
        3
    } else {
        0
    }
}

fn gives(addon: &Addon) -> String {
    let words: Vec<&str> = [
        ("catalog", "lists"),
        ("meta", "details"),
        ("stream", "videos"),
        ("subtitles", "subtitles"),
    ]
    .into_iter()
    .filter(|(resource, _)| addon.resources.iter().any(|r| r == resource))
    .map(|(_, word)| word)
    .collect();
    let mut text = words.join(", ");
    if let Some(first) = text.get_mut(..1) {
        first.make_ascii_uppercase();
    }
    text
}

/// What an addon gives, or why it gives nothing.
fn state(addon: &Addon) -> String {
    if addon.needs_link {
        "Paste its link again".to_owned()
    } else if let Some(code) = addon.problem {
        words::error(&Error::new(code, ""))
    } else {
        gives(addon)
    }
}

/// The drawing of an addon, `side` points large. A piece of a puzzle for one without.
fn logo(addon: &Addon, side: f32, window: &mut Window, cx: &mut App) -> Div {
    let drawn = addon.logo.as_deref();
    let drawn = drawn.and_then(|url| picture(url, pts(side, window), window, cx));
    let none = drawn.is_none();
    div()
        .relative()
        .flex_none()
        .size(pt(side))
        .flex()
        .items_center()
        .justify_center()
        .when(none, |face| {
            face.rounded(pt(side * 0.26))
                .bg(look::fill_more())
                .child(icon(Icon::Puzzle, pt(side * 0.5)))
        })
        .children(drawn.map(|drawn| {
            img(drawn)
                .size_full()
                .rounded(pt(side * 0.26))
                .object_fit(ObjectFit::Contain)
        }))
}

/// The page where an addon is set up, from its link.
fn configure_page(link: &str) -> Option<String> {
    Some(format!("{}configure", link.strip_suffix("manifest.json")?))
}

fn change(id: &str, changes: AddonChanges, cx: &mut App) {
    let id = id.to_owned();
    tell(
        cx,
        |core| async move { core.change_addon(&id, changes).await },
    );
}

impl Settings {
    pub(super) fn load_addons(&mut self, cx: &mut Context<Self>) {
        self.addons.asking = ask(
            cx,
            |core| async move { core.addons().await },
            |this, addons, _| this.addons.list.settle(addons),
        );
    }

    fn add(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let link = self.addons.link.read(cx).value().trim().to_owned();
        if link.is_empty() || self.addons.adding {
            return;
        }
        self.addons.adding = true;
        self.addons.wrong = None;
        let link = Secret::new(link);
        let window = window.window_handle();
        self.addons.working = ask(
            cx,
            |core| async move { core.add_addon(&link).await },
            move |this, added: Result<Addon>, cx| {
                this.addons.adding = false;
                match added {
                    Ok(addon) => {
                        empty(&this.addons.link, window, cx);
                        let text = format!("{} added", addon.name);
                        cx.defer(|cx| shell::say(cx, text));
                    }
                    Err(error) => this.addons.wrong = Some(words::error(&error)),
                }
            },
        );
        cx.notify();
    }

    fn save_link(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let link = self.addons.new_link.read(cx).value().trim().to_owned();
        let Some(id) = self.addons.open.clone() else {
            return;
        };
        if link.is_empty() {
            return;
        }
        self.addons.new_wrong = None;
        let changes = AddonChanges {
            link: Some(Secret::new(link)),
            ..Default::default()
        };
        let window = window.window_handle();
        self.addons.working = ask(
            cx,
            |core| async move { core.change_addon(&id, changes).await },
            move |this, changed: Result<Addon>, cx| match changed {
                Ok(addon) => {
                    empty(&this.addons.new_link, window, cx);
                    let text = format!("{} has its new link", addon.name);
                    cx.defer(|cx| shell::say(cx, text));
                }
                Err(error) => this.addons.new_wrong = Some(words::error(&error)),
            },
        );
        cx.notify();
    }

    fn open_addon(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        // From a search result too.
        self.find
            .update(cx, |find, cx| find.set_value("", window, cx));
        self.show(crate::pages::Section::Addons, cx);
        self.addons.open = Some(id.to_owned());
        self.addons.new_wrong = None;
        self.addons
            .new_link
            .update(cx, |field, cx| field.set_value("", window, cx));
    }

    /// The page of the first sport addon, or the list when there is none.
    pub(super) fn open_sport_addon(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let addons = self.addons.list.ready().into_iter().flatten();
        let sport = addons.into_iter().find(|addon| group_of(addon) == 2);
        let sport = sport.map(|addon| addon.id.clone());
        self.show(crate::pages::Section::Addons, cx);
        if let Some(id) = sport {
            self.open_addon(&id, window, cx);
        }
    }

    /// Its own page, in the browser. The address has the keys of the user: it goes to nobody else.
    fn configure(&mut self, id: String, cx: &mut Context<Self>) {
        self.addons.configuring = Some(id.clone());
        self.addons.working = ask(
            cx,
            |core| async move { core.installed().await },
            move |_, installed, cx| {
                let page = installed.ok().and_then(|installed| {
                    let addon = installed.iter().find(|addon| addon.id == id)?;
                    configure_page(addon.link.as_ref()?.as_str())
                });
                if let Some(page) = page {
                    outside(move |cx| cx.open_url(&page), cx);
                }
            },
        );
    }

    /// Its logo, its name, its settings, and the way out: nothing else.
    fn addon_row(&self, addon: &Addon, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let id = SharedString::from(&addon.id);
        let (opened, removed) = (addon.id.clone(), addon.id.clone());
        let gear = ui::round(
            (ElementId::from("addon-settings"), id.clone()),
            Icon::Settings,
            format!("Settings of {}", addon.name),
            window,
            cx,
        )
        .size(pt(42.))
        .on_click(cx.listener(move |this, _, window, cx| this.open_addon(&opened, window, cx)));
        let remove = self.confirm(
            format!("uninstall-{id}"),
            "Uninstall",
            "Uninstall?",
            move |_, _, cx| {
                let id = removed.clone();
                tell(cx, |core| async move { core.remove_addon(&id).await });
            },
            cx,
        );
        // Only when something is wrong: everything else is on its own page.
        let wrong = (addon.needs_link || addon.problem.is_some()).then(|| state(addon));
        let name = div()
            .flex_1()
            .min_w_0()
            .child(
                div()
                    .text_size(pt(17.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .truncate()
                    .child(addon.name.clone()),
            )
            .children(wrong.map(|wrong| ui::faint(wrong).text_size(pt(13.5)).truncate()));
        div()
            .min_h(pt(78.))
            .px(pt(18.))
            .py(pt(13.))
            .flex()
            .items_center()
            .gap(pt(16.))
            .child(logo(addon, 52., window, cx))
            .child(name.when(!addon.enabled, |name| name.opacity(0.5)))
            .child(gear)
            .child(remove)
            .into_any_element()
    }

    pub(super) fn found_addons(
        &self,
        wanted: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let found: Vec<AnyElement> = self
            .addons
            .list
            .ready()
            .into_iter()
            .flatten()
            .filter(|addon| {
                let all = format!("{} {} addon", addon.name, gives(addon));
                all.to_lowercase().contains(wanted)
            })
            .map(|addon| self.addon_row(addon, window, cx))
            .collect();
        (!found.is_empty()).then(|| part("Addons", surface(found), cx).into_any_element())
    }

    pub(super) fn addons_page(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let addons = match &self.addons.list {
            Loaded::Ready(addons) => addons,
            Loaded::Waiting => return vec![ui::waiting(cx)],
            Loaded::Failed(error) => {
                let page = cx.weak_entity();
                let again = move |_: &mut Window, cx: &mut App| {
                    let _ = page.update(cx, |this, cx| this.load_addons(cx));
                };
                return vec![ui::failed(error, again, cx)];
            }
        };
        let open = self.addons.open.as_ref();
        if let Some(addon) = open.and_then(|id| addons.iter().find(|a| a.id == *id)) {
            return self.addon_page(addon, addons, window, cx);
        }
        let heading = div()
            .pb(pt(24.))
            .child(ui::heading("Addons", cx).text_size(pt(30.)))
            .into_any_element();
        let add = div()
            .pb(pt(26.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(pt(10.))
                    .child(div().flex_1().min_w_0().child(ui::field(
                        &self.addons.link,
                        "addon-link",
                        false,
                    )))
                    .child(
                        ui::go(
                            "add-addon",
                            Icon::Plus,
                            match self.addons.adding {
                                true => "Adding…",
                                false => "Add addon",
                            },
                            cx,
                        )
                        .h(pt(46.))
                        .on_click(cx.listener(|this, _, window, cx| this.add(window, cx))),
                    ),
            )
            .children(self.addons.wrong.clone().map(wrong))
            .into_any_element();
        let mut content = vec![heading, add];
        if addons.is_empty() {
            content.push(ui::faint("No addon yet.").pb(pt(34.)).into_any_element());
        }
        let rows: Vec<AnyElement> = addons
            .iter()
            .map(|addon| self.addon_row(addon, window, cx))
            .collect();
        if !rows.is_empty() {
            content.push(div().pb(pt(34.)).child(surface(rows)).into_any_element());
        }
        content
    }

    fn addon_page(
        &self,
        addon: &Addon,
        all: &[Addon],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let back = div()
            .flex()
            .pb(pt(14.))
            .child(
                ui::small("to-addons", "Addons", cx)
                    .pl(pt(10.))
                    .gap(pt(4.))
                    .flex_row_reverse()
                    .child(icon(Icon::Left, pt(18.)))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.show(crate::pages::Section::Addons, cx);
                    })),
            )
            .into_any_element();
        let heading = div()
            .pb(pt(24.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(pt(16.))
                    .child(logo(addon, 56., window, cx))
                    .child(
                        ui::heading(addon.name.clone(), cx)
                            .text_size(pt(30.))
                            .min_w_0()
                            .truncate(),
                    ),
            )
            .children(
                addon
                    .description
                    .clone()
                    .map(|text| ui::faint(text).pt(pt(6.)).line_clamp(3).text_ellipsis()),
            )
            .into_any_element();
        let id = addon.id.clone();
        let switched = id.clone();
        let mut lines = Vec::new();
        if let Some(code) = addon.problem {
            let id = id.clone();
            let again = ui::small("check-addon", "Try again", cx).on_click(move |_, _, cx| {
                let id = id.clone();
                tell(cx, |core| async move { core.refresh_addon(&id).await });
            });
            let problem = words::error(&Error::new(code, ""));
            lines.push(line("It has a problem", problem, again).into_any_element());
        }
        if addon.configurable && !addon.needs_link {
            let (id, changed) = (id.clone(), id.clone());
            let open = ui::small("configure-addon", "Open", cx)
                .on_click(cx.listener(move |this, _, _, cx| this.configure(id.clone(), cx)));
            let refresh = ui::small("refresh-addon", "Refresh", cx).on_click(move |_, _, cx| {
                let id = changed.clone();
                tell(cx, |core| async move { core.refresh_addon(&id).await });
            });
            lines.push(
                line(
                    "Change its settings",
                    "Opens in your browser",
                    div().flex().gap(pt(8.)).child(refresh).child(open),
                )
                .into_any_element(),
            );
        }
        let save = ui::small("save-link", "Save", cx)
            .on_click(cx.listener(|this, _, window, cx| this.save_link(window, cx)));
        lines.push(
            div()
                .px(pt(22.))
                .py(pt(14.))
                .child(
                    div()
                        .pb(pt(9.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_size(pt(15.5))
                        .child("Paste its new link"),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(pt(10.))
                        .child(div().flex_1().min_w_0().child(ui::field(
                            &self.addons.new_link,
                            "new-link",
                            false,
                        )))
                        .child(save),
                )
                .children(self.addons.new_wrong.clone().map(wrong))
                .into_any_element(),
        );
        lines.push(
            line(
                "On",
                "",
                Switch::new("this-addon-on", "On", addon.enabled, move |on, _, cx| {
                    let changes = AddonChanges {
                        enabled: Some(on),
                        ..Default::default()
                    };
                    change(&switched, changes, cx);
                }),
            )
            .into_any_element(),
        );
        // Those of its kind, in the order they are asked.
        let peers: Vec<&Addon> = all
            .iter()
            .filter(|other| group_of(other) == group_of(addon))
            .collect();
        if let Some(at) = peers.iter().position(|other| other.id == addon.id)
            && peers.len() > 1
        {
            let moved = |name: &'static str, to: Option<&&Addon>, cx: &mut Context<Self>| {
                let (id, position) = (id.clone(), to?.position);
                Some(ui::small(name, name, cx).on_click(move |_, _, cx| {
                    let changes = AddonChanges {
                        position: Some(position),
                        ..Default::default()
                    };
                    change(&id, changes, cx);
                }))
            };
            let up = moved("Up", at.checked_sub(1).and_then(|n| peers.get(n)), cx);
            let down = moved("Down", peers.get(at + 1), cx);
            let about = format!("Number {} of {} of its kind.", at + 1, peers.len());
            lines.push(
                line(
                    "Order",
                    about,
                    div().flex().gap(pt(8.)).children(up).children(down),
                )
                .into_any_element(),
            );
        }
        let removed = id.clone();
        let remove = self.confirm(
            "remove-addon",
            "Uninstall",
            "Uninstall?",
            move |this, _, cx| {
                let id = removed.clone();
                tell(cx, |core| async move { core.remove_addon(&id).await });
                this.show(crate::pages::Section::Addons, cx);
            },
            cx,
        );
        lines.push(line("Take it away", "", remove).into_any_element());
        vec![back, heading, surface(lines).flex_none().into_any_element()]
    }
}

/// Why something was refused, under its field.
pub(super) fn wrong(text: String) -> Div {
    div()
        .mt(pt(8.))
        .pt(pt(6.))
        .border_t_2()
        .border_color(look::live())
        .text_size(pt(13.5))
        .when(!text.is_empty(), |wrong| wrong.child(text))
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::configure_page;

    #[test]
    fn an_addon_is_set_up_beside_its_manifest() {
        assert_eq!(
            configure_page("https://a.example/key/manifest.json").as_deref(),
            Some("https://a.example/key/configure")
        );
        assert_eq!(configure_page("https://a.example/"), None);
    }
}
