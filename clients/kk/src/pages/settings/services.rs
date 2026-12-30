//! The accounts on other services. A key goes in, and never comes out.

use film_core::error::{Error, Result};
use film_core::services::accounts::{Account, Provider};
use film_core::storage::secret::Secret;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

use super::addons::{empty, wrong};
use super::{Settings, part, surface};
use crate::engine::{Loaded, ask, tell};
use crate::icons::{Icon, icon};
use crate::look as theme;
use crate::ui::{self, pt};
use crate::words;

struct Service {
    provider: Provider,
    name: &'static str,
    about: &'static str,
    logo: &'static str,
    /// Where its key is shown, and that page as the user knows it.
    page: (&'static str, &'static str),
}

/// TMDB is the last one: it is not a debrid service.
const SERVICES: [Service; 5] = [
    Service {
        provider: Provider::Torbox,
        name: "TorBox",
        about: "Not connected",
        logo: "kk-service/torbox.png",
        page: ("https://torbox.app/settings", "torbox.app"),
    },
    Service {
        provider: Provider::RealDebrid,
        name: "Real-Debrid",
        about: "Not connected",
        logo: "kk-service/real-debrid.png",
        page: ("https://real-debrid.com/apitoken", "real-debrid.com"),
    },
    Service {
        provider: Provider::Premiumize,
        name: "Premiumize",
        about: "Not connected",
        logo: "kk-service/premiumize.png",
        page: ("https://www.premiumize.me/account", "premiumize.me"),
    },
    Service {
        provider: Provider::AllDebrid,
        name: "AllDebrid",
        about: "Not connected",
        logo: "kk-service/all-debrid.svg",
        page: ("https://alldebrid.com/apikeys", "alldebrid.com"),
    },
    Service {
        provider: Provider::Tmdb,
        name: "TMDB",
        about: "Photos of actors. Free",
        logo: "kk-service/tmdb.png",
        page: ("https://www.themoviedb.org/settings/api", "themoviedb.org"),
    },
];

pub(super) struct Services {
    accounts: Loaded<Vec<Account>>,
    /// The one being connected, and its key.
    pub(super) open: Option<Provider>,
    key: Entity<InputState>,
    /// Why the last key was refused.
    wrong: Option<String>,
    connecting: bool,
    asking: Task<()>,
    working: Task<()>,
}

impl Services {
    pub(super) fn new(
        window: &mut Window,
        cx: &mut Context<Settings>,
        watching: &mut Vec<Subscription>,
    ) -> Self {
        let key = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Paste your key here")
                .masked(true)
        });
        watching.push(cx.subscribe_in(&key, window, |this, _, event, window, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.connect(window, cx);
            }
        }));
        Self {
            accounts: Loaded::Waiting,
            open: None,
            key,
            wrong: None,
            connecting: false,
            asking: Task::ready(()),
            working: Task::ready(()),
        }
    }
}

impl Settings {
    pub(super) fn load_accounts(&mut self, cx: &mut Context<Self>) {
        self.services.asking = ask(
            cx,
            |core| async move { core.accounts().await },
            |this, accounts, _| this.services.accounts.settle(accounts),
        );
    }

    /// Shows the two steps to connect it, or hides them.
    fn open_service(&mut self, provider: Provider, window: &mut Window, cx: &mut Context<Self>) {
        let services = &mut self.services;
        services.open = (services.open != Some(provider)).then_some(provider);
        services.wrong = None;
        services.connecting = false;
        services.working = Task::ready(());
        services.key.update(cx, |key, cx| {
            key.set_value("", window, cx);
            key.focus(window, cx);
        });
        cx.notify();
    }

    fn connect(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let key = self.services.key.read(cx).value().trim().to_owned();
        let Some(provider) = self.services.open.filter(|_| !key.is_empty()) else {
            return;
        };
        if self.services.connecting {
            return;
        }
        self.services.connecting = true;
        self.services.wrong = None;
        let key = Secret::new(key);
        empty(&self.services.key, window.window_handle(), cx);
        self.services.working = ask(
            cx,
            |core| async move { core.connect(provider, &key).await },
            |this, account: Result<Account>, _| {
                this.services.connecting = false;
                match account {
                    Ok(_) => this.services.open = None,
                    Err(error) => this.services.wrong = Some(words::error(&error)),
                }
            },
        );
        cx.notify();
    }

    fn service(&self, service: &'static Service, cx: &mut Context<Self>) -> AnyElement {
        let (provider, name) = (service.provider, service.name);
        let accounts = self.services.accounts.ready().into_iter().flatten();
        let account = accounts
            .into_iter()
            .find(|account| account.provider == provider && account.connected);
        let open = self.services.open == Some(provider) && account.is_none();
        let logo = div()
            .flex_none()
            .size(pt(52.))
            .rounded(pt(13.5))
            .flex()
            .items_center()
            .justify_center()
            .bg(match provider {
                Provider::Tmdb => rgb(0x0d_25_3f),
                _ => rgb(0xfd_fd_fd),
            })
            .child(
                img(ImageSource::Resource(Resource::Embedded(
                    service.logo.into(),
                )))
                .size(pt(if provider == Provider::RealDebrid {
                    52.
                } else {
                    36.
                }))
                .rounded(pt(13.5))
                .object_fit(ObjectFit::Contain),
            );
        let problem = account.and_then(|account| account.problem);
        let state = match (account, problem) {
            (None, _) => service.about.to_owned(),
            (Some(_), Some(code)) => words::error(&Error::new(code, "")),
            (Some(account), None) => match account.expires_at {
                Some(end) => format!("Connected until {}", words::date(end)),
                None => "Connected".to_owned(),
            },
        };
        let state = div()
            .flex()
            .items_center()
            .gap(pt(6.))
            .text_size(pt(13.5))
            .text_color(match problem {
                Some(_) => theme::live(),
                None => theme::dim(),
            })
            .when(account.is_some() && problem.is_none(), |state| {
                state.child(icon(Icon::Check, pt(15.)))
            })
            .child(div().min_w_0().child(state));
        let button = match account {
            Some(_) => self.confirm(
                format!("disconnect-{name}"),
                "Disconnect",
                "Disconnect?",
                move |_, _, cx| {
                    tell(cx, |core| async move { core.disconnect(provider).await });
                },
                cx,
            ),
            None => div().child(
                ui::small(
                    ("connect", provider as usize),
                    if open { "Cancel" } else { "Connect" },
                    cx,
                )
                .aria_label(format!("Connect {name}"))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.open_service(provider, window, cx);
                })),
            ),
        };
        let head = div()
            .min_h(pt(78.))
            .px(pt(18.))
            .py(pt(13.))
            .flex()
            .items_center()
            .gap(pt(16.))
            .child(logo)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .text_size(pt(17.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(name),
                    )
                    .child(state),
            )
            .child(button);
        let steps = open.then(|| self.steps(service, cx));
        div().child(head).children(steps).into_any_element()
    }

    /// Get the key, then paste it.
    fn steps(&self, service: &'static Service, cx: &mut Context<Self>) -> Div {
        let (page, site) = service.page;
        let step = |n: &'static str, content: AnyElement| {
            div()
                .flex()
                .items_center()
                .gap(pt(14.))
                .child(
                    div()
                        .flex_none()
                        .size(pt(26.))
                        .rounded_full()
                        .bg(theme::fill_more())
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(pt(13.5))
                        .font_weight(FontWeight::BOLD)
                        .child(n),
                )
                .child(div().flex_1().min_w_0().child(content))
        };
        let get = div()
            .flex()
            .items_center()
            .gap(pt(12.))
            .child(
                ui::small("get-key", format!("Open {site}"), cx)
                    .gap(pt(7.))
                    .child(icon(Icon::Open, pt(16.)))
                    .on_click(move |_, _, cx| super::outside(|cx| cx.open_url(page), cx)),
            )
            .child(ui::faint("Copy your API key").text_size(pt(14.)));
        let busy = self.services.connecting;
        let paste = div()
            .flex()
            .items_center()
            .gap(pt(10.))
            .child(div().flex_1().min_w_0().child(ui::field(
                &self.services.key,
                "service-key",
                false,
            )))
            .child(
                ui::go(
                    "send-key",
                    Icon::Check,
                    if busy { "Checking…" } else { "Connect" },
                    cx,
                )
                .h(pt(46.))
                .on_click(cx.listener(|this, _, window, cx| this.connect(window, cx))),
            );
        let refused = self.services.wrong.clone();
        div()
            .pl(pt(86.))
            .pr(pt(18.))
            .pb(pt(20.))
            .flex()
            .flex_col()
            .gap(pt(12.))
            .child(step("1", get.into_any_element()))
            .child(step("2", paste.into_any_element()))
            .children(refused.map(|text| div().pl(pt(40.)).child(wrong(text))))
    }

    pub(super) fn debrid_page(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let heading = div()
            .pb(pt(24.))
            .child(ui::heading("Debrid", cx).text_size(pt(30.)));
        let content = match &self.services.accounts {
            Loaded::Waiting => ui::blank(relative(1.), pt(312.), cx).into_any_element(),
            Loaded::Failed(error) => {
                let page = cx.weak_entity();
                let again = move |_: &mut Window, cx: &mut App| {
                    let _ = page.update(cx, |this, cx| this.load_accounts(cx));
                };
                ui::failed(error, again, cx)
            }
            Loaded::Ready(accounts) => {
                let (others, debrid): (Vec<_>, Vec<_>) = SERVICES
                    .iter()
                    .partition(|service| service.provider == Provider::Tmdb);
                let connected = |service: &&&'static Service| {
                    let mut all = accounts.iter();
                    all.any(|account| account.connected && account.provider == service.provider)
                };
                let several = debrid.iter().filter(connected).count() > 1;
                let mut rows = |services: Vec<&'static Service>| {
                    let rows = services.into_iter().map(|one| self.service(one, cx));
                    surface(rows.collect())
                };
                let (debrid, others) = (rows(debrid), rows(others));
                div()
                    .child(div().pb(pt(34.)).child(debrid).when(several, |list| {
                        list.child(
                            ui::faint("Tried in this order")
                                .pt(pt(10.))
                                .pl(pt(4.))
                                .text_size(pt(13.5)),
                        )
                    }))
                    .child(part("Another account", others, cx))
                    .into_any_element()
            }
        };
        vec![heading.into_any_element(), content]
    }

    pub(super) fn found_services(
        &self,
        wanted: &str,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let lines: Vec<AnyElement> = SERVICES
            .iter()
            .filter(|service| {
                let all = format!(
                    "{} {} debrid services account key",
                    service.name, service.about
                );
                all.to_lowercase().contains(wanted)
            })
            .map(|service| self.service(service, cx))
            .collect();
        (!lines.is_empty()).then(|| part("Debrid", surface(lines), cx).into_any_element())
    }
}
