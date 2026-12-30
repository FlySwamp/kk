//! The first time KK opens, it fills itself: the addons that give posters, anime and subtitles, then
//! those of `addons.txt`, a file beside the program with one link on each line.

use film_core::Core;
use film_core::error::{Code, Result};
use film_core::storage::secret::Secret;
use gpui_kit::*;
use serde_json::json;

use crate::engine::engine;
use crate::prefs::CLIENT;

const KEY: &str = "first";
const BEGUN: &str = "begun";
const DONE: &str = "done";
const FILE: &str = "addons.txt";
const USUAL: [&str; 3] = [
    "https://v3-cinemeta.strem.io/manifest.json",
    "https://anime-kitsu.strem.fun/manifest.json",
    "https://opensubtitles-v3.strem.io/manifest.json",
];

struct Filling(bool);
impl Global for Filling {}

/// The first addons are on their way.
pub fn filling(cx: &App) -> bool {
    cx.global::<Filling>().0
}

pub fn init(cx: &mut App) {
    let engine = engine(cx);
    let core = engine.core.clone();
    // One that cannot be read is not a reason to add anything.
    let new = engine.wait(is_new(&core)).unwrap_or(false);
    cx.set_global(Filling(new));
    if !new {
        return;
    }
    let work = engine.spawn(async move { fill(&core).await });
    cx.spawn(async move |cx| {
        let _ = work.await;
        cx.update(|cx| {
            cx.set_global(Filling(false));
            cx.refresh_windows();
        });
    })
    .detach();
}

/// Never again once it was done, even when the user removes every addon.
async fn is_new(core: &Core) -> Result<bool> {
    let state = match core.client_state(CLIENT, KEY).await {
        Ok(state) => state,
        Err(error) if error.code == Code::NotFound => {
            // Closed before the end, or without a network, it goes on the next time.
            let empty = core.installed().await?.is_empty();
            let state = json!(if empty { BEGUN } else { DONE });
            core.set_client_state(CLIENT, KEY, &state).await?;
            state
        }
        Err(error) => return Err(error),
    };
    Ok(state == json!(BEGUN))
}

async fn fill(core: &Core) -> Result<()> {
    let file = std::env::current_exe().map(|program| program.with_file_name(FILE));
    let own = file.and_then(std::fs::read_to_string).unwrap_or_default();
    let mut added = false;
    for link in USUAL.into_iter().chain(links(&own)) {
        // One that does not answer leaves its place to the next.
        added |= core.add_addon(&Secret::new(link)).await.is_ok();
    }
    if added {
        core.set_client_state(CLIENT, KEY, &json!(DONE)).await?;
    }
    Ok(())
}

/// One on each line. The others are for people: empty, or after a `#`.
fn links(text: &str) -> impl Iterator<Item = &str> {
    let lines = text.trim_start_matches('\u{feff}').lines().map(str::trim);
    lines.filter(|line| !line.is_empty() && !line.starts_with('#'))
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    #[test]
    fn only_the_links_of_the_file_are_read() {
        // As the Notepad of Windows writes it.
        let text = "\u{feff}# Videos\r\nhttps://a.example/manifest.json\r\n\r\n  https://b.example/x/manifest.json  \r\n";
        let found: Vec<&str> = links(text).collect();
        let wanted = [
            "https://a.example/manifest.json",
            "https://b.example/x/manifest.json",
        ];
        assert_eq!(found, wanted);
        assert_eq!(links("").count(), 0);
    }
}
