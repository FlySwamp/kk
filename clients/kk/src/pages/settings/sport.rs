//! The sports and the leagues shown everywhere: in the bar, on Home, on the Sport page. The addons
//! have settings of their own: they say what can be played, and these say what is shown.

use film_core::sport::{LeagueChoice, SPORTS, SportDay, is_known, leagues_of};

use super::*;
use crate::pages::sport::{sport_name, tile::sport_icon};

/// What the sport addons give.
#[derive(Default)]
pub(super) struct Given {
    day: Option<Arc<SportDay>>,
    /// The sports they have a list for, when they say it.
    played: Option<Vec<&'static str>>,
    asking: Option<Task<()>>,
}

impl Settings {
    pub(super) fn load_given(&mut self, cx: &mut Context<Self>) {
        self.sport.asking = Some(ask(
            cx,
            |core| async move { Ok((core.sports_played().await?, core.sport_day().await?)) },
            |this, given, _| {
                if let Ok((played, day)) = given {
                    this.sport.played = played;
                    this.sport.day = Some(day);
                }
            },
        ));
    }

    fn sports_in(&self, setting: &str, cx: &App) -> Vec<String> {
        let value = self.value(setting, cx);
        let list = value.as_ref().and_then(Value::as_array);
        let words = list.into_iter().flatten().filter_map(Value::as_str);
        words.map(str::to_owned).collect()
    }

    /// Shows a sport or a league, or hides it. `usual`: it shows without being asked.
    fn turn(&mut self, id: &'static str, on: bool, usual: bool, cx: &mut Context<Self>) {
        let [mut shown, mut hidden] =
            [settings::SPORT_ON, settings::SPORT_OFF].map(|setting| self.sports_in(setting, cx));
        shown.retain(|one| one != id);
        hidden.retain(|one| one != id);
        match on {
            true if usual => {}
            true => shown.push(id.to_owned()),
            false => hidden.push(id.to_owned()),
        }
        let new = [
            (settings::SPORT_ON, json!(shown)),
            (settings::SPORT_OFF, json!(hidden)),
        ];
        self.change(new.into(), cx);
    }

    /// Why a sport that is on may have nothing to play.
    fn missing(&self, sport: &str) -> Option<&'static str> {
        let played = self.sport.played.as_ref().map(|all| all.contains(&sport));
        match (played, is_known(sport)) {
            (Some(true), _) | (None, true) => None,
            (Some(false), true) => Some("Scores only"),
            (Some(false), false) => Some("Your sport addon does not give it."),
            (None, false) => Some("Comes from a sport addon."),
        }
    }

    /// Each sport with its switch, and its leagues under it. `wanted`: only those with this name.
    pub(super) fn sports(&self, wanted: &str, cx: &mut Context<Self>) -> Option<AnyElement> {
        let shown = self.sports_in(settings::SPORT_ON, cx);
        let hidden = self.sports_in(settings::SPORT_OFF, cx);
        let is_on = |id: &str| shown.iter().any(|one| one == id);
        let is_off = |id: &str| hidden.iter().any(|one| one == id);
        // A league that an addon plays shows without being asked.
        let given = |league: &LeagueChoice, sport: &str| {
            let events = self.sport.day.iter().flat_map(|day| &day.events);
            let mut events = events.filter(|event| event.watch.is_some());
            events.any(|event| event.league == league.name && event.sport == sport)
        };
        let rows: Vec<AnyElement> = SPORTS
            .into_iter()
            .filter_map(|sport| {
                let name = sport_name(sport);
                let named = |name: &str| name.to_lowercase().contains(wanted);
                let leagues: Vec<_> = leagues_of(sport)
                    .filter(|league| named(name) || named(league.name))
                    .collect();
                if leagues.is_empty() && !named(name) {
                    return None;
                }
                let on = !is_off(sport);
                // A single one is the sport itself.
                let several = leagues_of(sport).count() > 1;
                let pills = leagues.into_iter().map(|league| {
                    let usual = league.usual || given(&league, sport);
                    let on = is_on(league.id) || (usual && !is_off(league.id));
                    ui::bare(league.id, league.name, cx)
                        .aria_selected(on)
                        .h(pt(36.))
                        .px(pt(14.))
                        .rounded_full()
                        .text_size(pt(14.))
                        .map(|pill| match on {
                            true => pill.bg(theme::ink()).text_color(theme::night()),
                            false => pill
                                .bg(theme::fill())
                                .text_color(theme::dim())
                                .hover(|style| style.bg(theme::fill_more())),
                        })
                        .child(league.name)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.turn(league.id, !on, league.usual, cx);
                        }))
                });
                let pills = (on && several).then(|| {
                    div()
                        .pl(pt(62.))
                        .pr(pt(22.))
                        .pb(pt(18.))
                        .flex()
                        .flex_wrap()
                        .gap(pt(8.))
                        .children(pills.collect::<Vec<_>>())
                });
                let page = cx.weak_entity();
                let switch = Switch::new(sport, name, on, move |on, _, cx| {
                    let _ = page.update(cx, |this, cx| this.turn(sport, on, true, cx));
                });
                let missing = self.missing(sport).filter(|_| on);
                let head = div()
                    .min_h(pt(62.))
                    .px(pt(22.))
                    .flex()
                    .items_center()
                    .gap(pt(14.))
                    .child(icon(sport_icon(sport), pt(26.)).opacity(if on { 1. } else { 0.5 }))
                    .child(
                        div()
                            .flex_1()
                            .child(
                                div()
                                    .text_size(pt(15.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(name),
                            )
                            .children(missing.map(|why| ui::faint(why).text_size(pt(13.5)))),
                    )
                    .child(switch);
                Some(div().child(head).children(pills).into_any_element())
            })
            .collect();
        if rows.is_empty() {
            return None;
        }
        let rule = div()
            .flex()
            .items_center()
            .gap(pt(16.))
            .pb(pt(14.))
            .pl(pt(4.))
            .child(div().flex_1())
            .child(
                ui::small("sport-addon", "Sport addon", cx)
                    .on_click(cx.listener(|this, _, window, cx| this.open_sport_addon(window, cx))),
            );
        Some(
            div()
                .when(wanted.is_empty(), |block| block.child(rule))
                .child(surface(rows))
                .into_any_element(),
        )
    }
}
