//! This PC: backup, imports, storage, the keys and what KK is.

use std::path::{Path, PathBuf};

use film_core::error::{Code, Error, Result};
use film_core::playback::people::KeptVideos;
use film_core::storage::secret::Secret;
use film_core::user::backup::{self, Backup};
use film_core::user::import::{Imported, StremioLogin};
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

use super::addons::empty;
use super::{Settings, line, outside, part, surface, text};
use crate::disks::{self, Disk};
use crate::engine::{ask, engine};
use crate::look;
use crate::pages::sport::reminders;
use crate::prefs;
use crate::ui::{self, Line, pt};
use crate::{shell, update, words};

/// The keys of the whole app: see `shell::init`. Those of the video are the player's own.
const EVERYWHERE: [(&str, &str); 5] = [
    ("Ctrl F", "Search"),
    ("Ctrl ,", "Settings"),
    ("Alt ←", "Back"),
    ("Tab", "Next control, with Shift the one before"),
    ("F11", "Full screen"),
];

pub(super) struct Computer {
    email: Entity<InputState>,
    password: Entity<InputState>,
    /// The fields of Stremio are on screen.
    stremio: bool,
    /// Something on the data is running.
    busy: bool,
    /// What the last thing done on the data gave.
    done: Option<String>,
    /// The bytes of the pictures kept on disk.
    pictures: Option<u64>,
    videos: Option<KeptVideos>,
    disks: Vec<Disk>,
    working: Task<()>,
    measuring: Task<()>,
}

impl Computer {
    pub(super) fn new(window: &mut Window, cx: &mut Context<Settings>) -> Self {
        let email = cx.new(|cx| InputState::new(window, cx).placeholder("Stremio email"));
        let password = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Stremio password")
                .masked(true)
        });
        cx.subscribe_in(&password, window, |this, _, event, window, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.stremio(window, cx);
            }
        })
        .detach();
        Self {
            email,
            password,
            stremio: false,
            busy: false,
            done: None,
            pictures: None,
            videos: None,
            disks: Vec::new(),
            working: Task::ready(()),
            measuring: Task::ready(()),
        }
    }
}

fn save_backup(backup: &Backup, path: &Path) -> Result<()> {
    let failed = |e: String| Error::invalid(format!("{}: {e}", path.display()));
    let bytes = serde_json::to_vec(backup).map_err(|e| failed(e.to_string()))?;
    std::fs::write(path, bytes).map_err(|e| failed(e.to_string()))
}

fn read_backup(path: &Path) -> Result<Backup> {
    let bytes =
        std::fs::read(path).map_err(|e| Error::invalid(format!("{}: {e}", path.display())))?;
    serde_json::from_slice(&bytes).map_err(|_| backup::damaged())
}

fn imported(found: &Imported) -> String {
    let mut text = format!(
        "Imported: {} watched, {} in progress, {} in My list, {} addons.",
        found.watched, found.in_progress, found.listed, found.addons
    );
    if !found.addons_refused.is_empty() {
        text = format!(
            "{text} Refused addons: {}.",
            found.addons_refused.join(", ")
        );
    }
    if found.unknown_series > 0 {
        text = format!("{text} Series nobody knows: {}.", found.unknown_series);
    }
    text
}

/// The bytes of the files of a folder.
fn size_of(folder: &Path) -> u64 {
    let files = std::fs::read_dir(folder).into_iter().flatten().flatten();
    files
        .filter_map(|file| file.metadata().ok())
        .map(|about| about.len())
        .sum()
}

/// A script that drives the hidden window cannot answer a window of Windows: it says the file.
fn scripted() -> Option<PathBuf> {
    std::env::var_os("KK_PICK").map(PathBuf::from)
}

impl Settings {
    pub(super) fn measure(&mut self, cx: &mut Context<Self>) {
        let folder = engine(cx).folder.join("pictures");
        self.computer.measuring = ask(
            cx,
            |core| async move {
                let videos = core.kept_videos().await;
                let read = move || (size_of(&folder), disks::all());
                let read = tokio::task::spawn_blocking(read).await;
                let (pictures, disks) = read.map_err(|e| Error::invalid(e.to_string()))?;
                Ok((pictures, disks, videos))
            },
            |this, read, _| {
                if let Ok((pictures, disks, videos)) = read {
                    this.computer.pictures = Some(pictures);
                    this.computer.disks = disks;
                    this.computer.videos = Some(videos);
                }
            },
        );
    }

    /// Runs one thing on the data, and says what it gave.
    fn work<T: Send + 'static, F: Future<Output = Result<T>> + Send + 'static>(
        &mut self,
        cx: &mut Context<Self>,
        work: impl FnOnce(film_core::Core) -> F,
        says: impl FnOnce(T, &mut App) -> String + 'static,
    ) {
        self.computer.busy = true;
        self.computer.done = None;
        self.computer.working = ask(cx, work, move |this, answer, cx| {
            this.computer.busy = false;
            let text = match answer {
                Ok(value) => says(value, cx),
                Err(error) => words::error(&error),
            };
            this.computer.done = Some(text.clone());
            this.measure(cx);
            cx.defer(|cx| shell::say(cx, text));
        });
        cx.notify();
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        // What is running would be forgotten, and never end.
        if self.computer.busy {
            return;
        }
        self.computer.working = ask(
            cx,
            |core| async move { core.export().await },
            |this, backup: Result<Backup>, cx| {
                let backup = match backup {
                    Ok(backup) => backup,
                    Err(error) => {
                        this.computer.done = Some(words::error(&error));
                        return;
                    }
                };
                if cfg!(feature = "driver") {
                    if let Some(path) = scripted() {
                        this.write_backup(backup, path, cx);
                    }
                    return;
                }
                let home = std::env::var_os("USERPROFILE")
                    .map(PathBuf::from)
                    .unwrap_or_default();
                let picked = cx.prompt_for_new_path(&home, Some(&backup.file_name()));
                this.computer.working = cx.spawn(async move |this, cx| {
                    let Ok(Ok(Some(path))) = picked.await else {
                        return;
                    };
                    let _ = this.update(cx, |this, cx| this.write_backup(backup, path, cx));
                });
            },
        );
    }

    fn write_backup(&mut self, backup: Backup, path: PathBuf, cx: &mut Context<Self>) {
        self.work(
            cx,
            |_| async move { save_backup(&backup, &path) },
            |(), _| "Backup saved.".to_owned(),
        );
    }

    fn restore(&mut self, cx: &mut Context<Self>) {
        if self.computer.busy {
            return;
        }
        if cfg!(feature = "driver") {
            if let Some(path) = scripted() {
                self.read(path, cx);
            }
            return;
        }
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: None,
        });
        self.computer.working = cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = picked.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let _ = this.update(cx, |this, cx| this.read(path, cx));
        });
    }

    fn read(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let data = engine(cx).folder.clone();
        self.work(
            cx,
            |core| async move {
                let found = core.import(read_backup(&path)?).await?;
                disks::settle(&core, &data).await;
                let own = (prefs::kept(&core).await, reminders::kept(&core).await);
                Ok((found, own))
            },
            |(found, (look, reminders)), cx| {
                // What is in memory would be written over them at the next change.
                prefs::put(cx, &look);
                reminders::put(reminders, cx);
                format!(
                    "Restored: {} viewings, {} titles, {} settings, {} addons \
                     ({} need their link again).",
                    found.viewings,
                    found.titles_decided,
                    found.settings,
                    found.addons,
                    found.addons_without_link
                )
            },
        );
    }

    fn stremio(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let email = self.computer.email.read(cx).value().trim().to_owned();
        let password = self.computer.password.read(cx).value().to_string();
        if email.is_empty() || password.is_empty() || self.computer.busy {
            return;
        }
        let login = StremioLogin::Password {
            email,
            password: Secret::new(password),
        };
        empty(&self.computer.password, window.window_handle(), cx);
        self.work(
            cx,
            |core| async move { core.import_stremio(&login, true).await },
            |found, _| imported(&found),
        );
    }

    fn keep_on(&mut self, disk: Disk, cx: &mut Context<Self>) {
        let data = engine(cx).folder.clone();
        let letter = disk.root.trim_end_matches('\\').to_owned();
        self.work(
            cx,
            |core| async move { disks::choose(&core, &data, &disk).await },
            move |(), _| format!("Videos are kept on {letter}"),
        );
    }

    fn clear_pictures(&mut self, cx: &mut Context<Self>) {
        let folder = engine(cx).folder.join("pictures");
        self.work(
            cx,
            |core| async move {
                // One held by Windows stays: it is only a picture.
                let _ = tokio::task::spawn_blocking(move || {
                    let files = std::fs::read_dir(folder).into_iter().flatten().flatten();
                    for file in files {
                        let _ = std::fs::remove_file(file.path());
                    }
                })
                .await;
                core.clear_cache().await
            },
            |(), _| "Cleared.".to_owned(),
        );
    }

    pub(super) fn computer_line(&self, id: &'static str, cx: &mut Context<Self>) -> AnyElement {
        let (name, about) = text(id);
        let busy = self.computer.busy;
        let button = |label: &'static str, cx: &mut Context<Self>| {
            ui::small(id, label, cx)
                .aria_label(format!("{label}: {name}"))
                .when(busy, |button| button.opacity(0.5))
        };
        match id {
            "save" => line(
                name,
                about,
                button("Save", cx).on_click(cx.listener(|this, _, _, cx| this.save(cx))),
            )
            .into_any_element(),
            "load" => {
                let load = self.confirm(id, "Load", "Replace?", |this, _, cx| this.restore(cx), cx);
                line(name, about, load).into_any_element()
            }
            "stremio" => {
                let open = self.computer.stremio;
                let toggle = button(if open { "Close" } else { "Import" }, cx).on_click(
                    cx.listener(|this, _, _, cx| {
                        this.computer.stremio = !this.computer.stremio;
                        cx.notify();
                    }),
                );
                let go = ui::small("stremio-go", "Sign in and import", cx)
                    .on_click(cx.listener(|this, _, window, cx| this.stremio(window, cx)));
                let field = |input: &Entity<InputState>, id| {
                    div().flex_1().min_w_0().child(ui::field(input, id, false))
                };
                div()
                    .child(line(name, about, toggle))
                    .when(open, |block| {
                        block.child(
                            div()
                                .px(pt(22.))
                                .pb(pt(16.))
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .gap(pt(10.))
                                .child(field(&self.computer.email, "stremio-email"))
                                .child(field(&self.computer.password, "stremio-password"))
                                .child(go),
                        )
                    })
                    .into_any_element()
            }
            "nuvio" => {
                let import = button("Import", cx).on_click(cx.listener(|this, _, _, cx| {
                    if !this.computer.busy {
                        this.work(
                            cx,
                            |core| async move {
                                let found = core.import_nuvio(None, 1, true).await;
                                // "Not found" alone says nothing.
                                found.map_err(|error| match error.code {
                                    Code::NotFound => {
                                        Error::invalid("there is no Nuvio data on this PC")
                                    }
                                    _ => error,
                                })
                            },
                            |found, _| imported(&found),
                        );
                    }
                }));
                line(name, about, import).into_any_element()
            }
            "videos" => {
                let kept = self.computer.videos.as_ref();
                let about = match kept.map(|kept| kept.bytes).filter(|bytes| *bytes > 0) {
                    Some(bytes) => words::size(bytes),
                    None => "None".to_owned(),
                };
                let erase = self.confirm(
                    id,
                    "Erase",
                    "Erase them?",
                    |this, _, cx| {
                        this.work(
                            cx,
                            |core| async move {
                                core.erase_videos().await;
                                Ok(())
                            },
                            |(), _| "Erased.".to_owned(),
                        );
                    },
                    cx,
                );
                line(name, about, erase).into_any_element()
            }
            "disk" => {
                let disks = self.computer.disks.clone();
                let folder = self.computer.videos.as_ref().map(|kept| &kept.folder);
                let chosen = folder.and_then(|folder| {
                    let folder = folder.to_string_lossy().to_uppercase();
                    disks.iter().position(|disk| folder.starts_with(&disk.root))
                });
                let lines = disks.iter().map(|disk| {
                    let letter = disk.root.trim_end_matches('\\');
                    Line::from(format!("{letter}  {} free", words::size(disk.free)))
                });
                let lines = lines.collect();
                let page = cx.weak_entity();
                let select = ui::select(id, name, lines, chosen, cx, move |n, _, cx| {
                    let disk = disks[n].clone();
                    let _ = page.update(cx, |this, cx| this.keep_on(disk, cx));
                });
                line(name, about, select).into_any_element()
            }
            "pictures" => {
                let size = self.computer.pictures.map(words::size);
                let about = match size {
                    Some(size) => size,
                    None => about.to_owned(),
                };
                let clear = self.confirm(
                    id,
                    "Clear",
                    "Clear?",
                    |this, _, cx| this.clear_pictures(cx),
                    cx,
                );
                line(name, about, clear).into_any_element()
            }
            _ => {
                let clear = self.confirm(
                    "history",
                    "Clear",
                    "Forget it all?",
                    |this, _, cx| {
                        this.work(
                            cx,
                            |core| async move { core.clear_history().await },
                            |(), _| "Watch history cleared.".to_owned(),
                        );
                    },
                    cx,
                );
                line(name, about, clear).into_any_element()
            }
        }
    }

    /// What the last thing done on the data gave.
    pub(super) fn done(&self) -> Option<AnyElement> {
        let done = self.computer.done.clone();
        let busy = self.computer.busy.then(|| "Working…".to_owned());
        busy.or(done)
            .map(|done| ui::faint(done).pb(pt(20.)).into_any_element())
    }

    pub(super) fn about(&self, cx: &mut Context<Self>) -> Div {
        let engine = engine(cx);
        let folder = engine.folder.clone();
        let paused = engine.core.net.paused_services();
        let shown = folder.display().to_string();
        let open = ui::small("open-folder", "Open", cx)
            .aria_label("Open the folder of your data")
            .on_click(move |_, _, cx| {
                let folder = folder.clone();
                outside(move |cx| cx.reveal_path(&folder), cx);
            });
        let update = match update::says(cx) {
            Some(says) => ui::small("update-kk", says, cx).on_click(|_, _, cx| update::go(cx)),
            None => ui::small("update-kk", "Check for updates", cx)
                .on_click(|_, _, cx| update::check(true, cx)),
        };
        let mut lines = vec![
            line("KK", env!("CARGO_PKG_VERSION"), update).into_any_element(),
            line("Your data", shown, open).into_any_element(),
        ];
        if !paused.is_empty() {
            let names = paused.join(", ");
            lines.push(line("Services taking a break", names, div()).into_any_element());
        }
        div().child(surface(lines)).child(
            ui::faint("Data: TMDB, Wikidata, anime-lists, ESPN, OpenF1, TheSportsDB")
                .pt(pt(18.))
                .px(pt(4.))
                .text_size(pt(13.5)),
        )
    }
}

/// The keys, drawn as the keys of a keyboard.
pub(super) fn shortcuts(cx: &App) -> Vec<AnyElement> {
    let caps = |keys: &str| {
        div()
            .flex()
            .gap(pt(5.))
            .children(keys.split_whitespace().map(|key| {
                div()
                    .min_w(pt(30.))
                    .h(pt(28.))
                    .px(pt(9.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(pt(8.))
                    .bg(look::fill_more())
                    .text_size(pt(13.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(key.to_owned())
            }))
    };
    let group = |keys: &[(&'static str, &'static str)]| {
        let lines = keys
            .iter()
            .map(|(key, does)| {
                line(*does, "", caps(key))
                    .min_h(pt(50.))
                    .py(pt(8.))
                    .into_any_element()
            })
            .collect();
        surface(lines)
    };
    vec![
        part("In the player", group(&crate::player::KEYS), cx).into_any_element(),
        part("Everywhere", group(&EVERYWHERE), cx).into_any_element(),
    ]
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use film_core::user::backup::{self, Backup};

    use super::{read_backup, save_backup};

    #[test]
    fn a_backup_is_read_back_and_a_damaged_one_is_refused() {
        let path = std::env::temp_dir().join(format!("kk-backup-{}.json", std::process::id()));
        let backup = Backup {
            format: "film-backup".to_owned(),
            version: 1,
            created_at: 0,
            app_version: "0".to_owned(),
            checksum: "sum".to_owned(),
            content: "{}".to_owned(),
        };
        save_backup(&backup, &path).unwrap();
        assert_eq!(read_backup(&path).unwrap().checksum, "sum");
        std::fs::write(&path, "not a backup").unwrap();
        assert_eq!(read_backup(&path).unwrap_err().code, backup::damaged().code);
        std::fs::remove_file(&path).unwrap();
    }
}
