//! How to watch the matches, while no addon plays them. The usual one gives each person a link of
//! their own, after a sign-in: the three steps are said here, and the last one is done by KK.

use film_core::catalog::addons::Addon;
use film_core::error::Result;
use film_core::storage::secret::Secret;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

use crate::engine::ask;
use crate::icons::Icon;
use crate::look;
use crate::pages::outside;
use crate::shell;
use crate::ui::{self, EDGE, pt};
use crate::words;

const SITE: &str = "https://sports.highfly.to/";
/// How high it is with what is under it, in points, when its steps are side by side.
pub const HEIGHT: f32 = 236.;

pub struct Guide {
    link: Entity<InputState>,
    /// The page is open in the browser: the link may be copied when the user is back.
    away: bool,
    wrong: Option<String>,
    adding: bool,
    working: Task<()>,
    _watching: [Subscription; 2],
}

/// A link of this addon, and nothing else that was copied.
fn is_link(text: &str) -> bool {
    let own = text.trim().strip_prefix(SITE);
    own.and_then(|rest| rest.strip_suffix("/manifest.json"))
        .is_some_and(|id| !id.is_empty() && !id.contains(char::is_whitespace))
}

impl Guide {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let link = cx.new(|cx| InputState::new(window, cx).placeholder("Paste the link"));
        let typed = cx.subscribe(&link, |this, _, event, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.add(cx);
            }
        });
        let back = cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() && this.away {
                this.take_copied(window, cx);
            }
        });
        Self {
            link,
            away: false,
            wrong: None,
            adding: false,
            working: Task::ready(()),
            _watching: [typed, back],
        }
    }

    /// Back from the browser with the link: nothing left to do.
    fn take_copied(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let copied = cx.read_from_clipboard().and_then(|item| item.text());
        if let Some(copied) = copied.filter(|text| is_link(text)) {
            self.away = false;
            self.link
                .update(cx, |field, cx| field.set_value(copied, window, cx));
            self.add(cx);
        }
    }

    fn add(&mut self, cx: &mut Context<Self>) {
        let link = self.link.read(cx).value().trim().to_owned();
        if link.is_empty() || self.adding {
            return;
        }
        (self.adding, self.wrong) = (true, None);
        let link = Secret::new(link);
        self.working = ask(
            cx,
            |core| async move { core.add_addon(&link).await },
            |this, added: Result<Addon>, cx| {
                this.adding = false;
                match added {
                    // The page of sport hears about it, and this goes away.
                    Ok(addon) => {
                        let text = format!("{} added", addon.name);
                        cx.defer(|cx| shell::say(cx, text));
                    }
                    Err(error) => this.wrong = Some(words::error(&error)),
                }
            },
        );
        cx.notify();
    }
}

impl Render for Guide {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let step = |n: usize, name: &'static str, about: &'static str, what: AnyElement| {
            div()
                .flex_1()
                .min_w(pt(240.))
                .flex()
                .flex_col()
                .gap(pt(12.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(pt(12.))
                        .child(
                            div()
                                .flex_none()
                                .size(pt(30.))
                                .rounded_full()
                                .bg(look::fill_more())
                                .flex()
                                .items_center()
                                .justify_center()
                                .font_weight(FontWeight::BOLD)
                                .child(n.to_string()),
                        )
                        .child(
                            div()
                                .child(div().font_weight(FontWeight::SEMIBOLD).child(name))
                                .child(ui::faint(about).text_size(pt(13.5))),
                        ),
                )
                .child(what)
        };
        let open = ui::go("sport-site", Icon::Open, "Open the page", cx)
            .h(pt(46.))
            .self_start()
            .on_click(cx.listener(|this, _, _, cx| {
                this.away = true;
                outside(|cx| cx.open_url(&format!("{SITE}configure")), cx);
            }));
        let copy = ui::faint("Install, then “Copy link”")
            .h(pt(46.))
            .flex()
            .items_center();
        let add = ui::small("add-sport", if self.adding { "Adding…" } else { "Add" }, cx)
            .h(pt(46.))
            .on_click(cx.listener(|this, _, _, cx| this.add(cx)));
        let paste = div()
            .flex()
            .gap(pt(8.))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(ui::field(&self.link, "sport-link", false)),
            )
            .child(add);
        let wrong = self.wrong.clone();
        div().px(pt(EDGE)).pb(pt(28.)).child(
            div()
                .id("sport-guide")
                .role(Role::Group)
                .aria_label("Watch live matches")
                .p(pt(22.))
                .rounded(pt(22.))
                .bg(look::fill())
                .child(
                    div()
                        .pb(pt(18.))
                        .text_size(pt(20.))
                        .font_weight(FontWeight::BOLD)
                        .child("Watch live matches"),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap(pt(24.))
                        .child(step(
                            1,
                            "Sign in",
                            "Discord or Google",
                            open.into_any_element(),
                        ))
                        .child(step(
                            2,
                            "Copy your link",
                            "It is free",
                            copy.into_any_element(),
                        ))
                        .child(step(3, "Come back", "KK adds it", paste.into_any_element())),
                )
                .when_some(wrong, |card, wrong| {
                    card.child(ui::faint(wrong).pt(pt(12.)).text_color(look::live()))
                }),
        )
    }
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::is_link;

    #[test]
    fn only_a_link_of_the_addon_is_taken_from_what_was_copied() {
        assert!(is_link(
            " https://sports.highfly.to/abc-123/manifest.json\n"
        ));
        for other in [
            "",
            "my password",
            "https://sports.highfly.to/configure",
            "https://sports.highfly.to//manifest.json",
            "https://sports.highfly.to.evil.example/a/manifest.json",
            "https://other.example/a/manifest.json",
        ] {
            assert!(!is_link(other), "{other}");
        }
    }
}
