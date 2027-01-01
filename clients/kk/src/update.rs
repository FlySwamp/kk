//! A newer KK on GitHub: found by itself, put in the place of this one when the user asks.

use std::fs;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use film_core::Core;
use film_core::error::{Code, Error, Result};
use film_core::network::client::Call;
use gpui_kit::*;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use url::Url;
use windows::Win32::System::Threading::CREATE_NO_WINDOW;

use crate::engine::engine;
use crate::{shell, words};

const LATEST: &str = "https://api.github.com/repos/FlySwamp/kk/releases/latest";
const PACK: &str = "KK.zip";
const PROGRAM: &str = "kk.exe";
const PLAYER: &str = "libmpv-2.dll";
/// The first page comes before this.
const SOON: Duration = Duration::from_secs(5);
const AGAIN: Duration = Duration::from_secs(6 * 3600);
const BEAT: Duration = Duration::from_millis(250);
const LARGEST: u64 = 500 * 1024 * 1024;

#[derive(Clone, Default)]
pub enum State {
    #[default]
    Nothing,
    Ready(Release),
    /// Being received, in hundredths.
    Coming(u64),
    /// In its place: the next KK that opens is the new one.
    Installed,
}

impl Global for State {}

#[derive(Clone, Deserialize)]
pub struct Release {
    tag_name: String,
    assets: Vec<Asset>,
}

#[derive(Clone, Deserialize)]
struct Asset {
    name: String,
    browser_download_url: String,
    digest: Option<String>,
    size: u64,
}

impl Release {
    fn pack(&self) -> Option<&Asset> {
        self.assets.iter().find(|asset| asset.name == PACK)
    }
}

/// The program to open once this one has written everything.
static NEXT: OnceLock<PathBuf> = OnceLock::new();

pub fn init(cx: &mut App) {
    cx.set_global(State::default());
    cx.spawn(async move |cx| {
        cx.background_executor().timer(SOON).await;
        cx.update(|cx| {
            let Ok(program) = std::env::current_exe() else {
                return;
            };
            engine(cx).spawn(async { tokio::task::spawn_blocking(move || tidy(&program)).await });
        });
        loop {
            cx.update(|cx| check(false, cx));
            cx.background_executor().timer(AGAIN).await;
        }
    })
    .detach();
}

pub fn state(cx: &App) -> &State {
    cx.global::<State>()
}

fn set(state: State, cx: &mut App) {
    cx.set_global(state);
    cx.refresh_windows();
}

/// What the button says, when there is something to do.
pub fn says(cx: &App) -> Option<String> {
    Some(match state(cx) {
        State::Nothing => return None,
        State::Ready(_) => "Update".to_owned(),
        State::Coming(done) => format!("Updating {done} %"),
        State::Installed => "Restart".to_owned(),
    })
}

/// `asked`: by the user, who wants an answer.
pub fn check(asked: bool, cx: &mut App) {
    if !matches!(state(cx), State::Nothing | State::Ready(_)) {
        return;
    }
    let engine = engine(cx);
    let core = engine.core.clone();
    let work = engine.spawn(async move { latest(&core).await });
    cx.spawn(async move |cx| {
        let Ok(found) = work.await else { return };
        cx.update(|cx| match found {
            // Another check may have ended first, and the update begun.
            _ if !matches!(state(cx), State::Nothing | State::Ready(_)) => {}
            Ok(Some(release)) => set(State::Ready(release), cx),
            Ok(None) if asked => shell::say(cx, "KK is up to date."),
            Err(error) if asked => shell::say(cx, words::error(&error)),
            _ => {}
        });
    })
    .detach();
}

/// The button: installs, then opens the new one.
pub fn go(cx: &mut App) {
    let release = match state(cx) {
        State::Ready(release) => release.clone(),
        State::Installed => return cx.quit(),
        State::Nothing | State::Coming(_) => return,
    };
    set(State::Coming(0), cx);
    let engine = engine(cx);
    let core = engine.core.clone();
    let received = Arc::new(AtomicU64::new(0));
    let (wanted, count) = (release.clone(), received.clone());
    let work = engine.spawn(async move { install(&core, &wanted, &count).await });
    cx.spawn(async move |cx| {
        while !work.is_finished() {
            cx.background_executor().timer(BEAT).await;
            let done = received.load(Ordering::Relaxed);
            cx.update(|cx| set(State::Coming(done), cx));
        }
        let done = work
            .await
            .unwrap_or_else(|e| Err(Error::new(Code::Internal, format!("update: {e}"))));
        cx.update(|cx| match done {
            Ok(program) => {
                let _ = NEXT.set(program);
                set(State::Installed, cx);
                // Not in the middle of a film.
                if !shell::is_playing(cx) {
                    cx.quit();
                }
            }
            Err(error) => {
                set(State::Ready(release), cx);
                shell::say(cx, words::error(&error));
            }
        });
    })
    .detach();
}

/// This same program opens again once it is closed.
pub fn open_again() {
    if let Ok(program) = std::env::current_exe() {
        let _ = NEXT.set(program);
    }
}

/// The last thing this program does.
pub fn open_next() {
    if let Some(program) = NEXT.get() {
        // Not opened: the user does it, the new one is already there.
        let _ = Command::new(program).spawn();
    }
}

/// A test has its own server, and is older than it is.
fn told(name: &str, usual: &str) -> String {
    let own = std::env::var(name).ok();
    own.filter(|_| cfg!(feature = "driver"))
        .unwrap_or_else(|| usual.to_owned())
}

async fn latest(core: &Core) -> Result<Option<Release>> {
    let address = told("KK_LATEST", LATEST);
    let release: Release = core.net.send(call(&address)?).await?.ok()?.json()?;
    let here = told("KK_VERSION", env!("CARGO_PKG_VERSION"));
    let newer = is_newer(&release.tag_name, &here) && release.pack().is_some();
    Ok(newer.then_some(release))
}

fn call(address: &str) -> Result<Call> {
    let url = Url::parse(address)
        .map_err(|_| Error::new(Code::UpstreamInvalid, "not the address of an update"))?;
    Ok(Call::get(url))
}

/// `v0.10.0` comes after `0.9.3`.
fn is_newer(tag: &str, here: &str) -> bool {
    let numbers = |version: &str| -> Option<Vec<u32>> {
        let parts = version.trim_start_matches('v').split('.');
        parts.map(|part| part.parse().ok()).collect()
    };
    match (numbers(tag), numbers(here)) {
        (Some(tag), Some(here)) => tag > here,
        _ => false,
    }
}

async fn install(core: &Core, release: &Release, received: &AtomicU64) -> Result<PathBuf> {
    let program = std::env::current_exe()
        .map_err(|e| Error::new(Code::Internal, format!("where KK is: {e}")))?;
    let work = work_folder(&program);
    let fresh = work.clone();
    blocking(move || {
        let _ = fs::remove_dir_all(&fresh);
        fs::create_dir_all(&fresh).map_err(|_| Error::invalid("KK cannot write in its folder"))
    })
    .await?;
    let damaged = || Error::invalid("the update is damaged. Try again");
    let pack = release.pack().ok_or_else(damaged)?;
    let bytes = download(core, pack, received).await?;
    let hash: String = Sha256::digest(&bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    // What GitHub received is what is here, or nothing is touched.
    if pack.digest.as_deref() != Some(&format!("sha256:{hash}")) {
        return Err(damaged());
    }
    blocking(move || {
        unpack(&work, &bytes)?;
        let new = work.join("KK");
        let (player, kk) = (new.join(PLAYER), new.join(PROGRAM));
        pack_tight([&player, &kk]);
        let here = program.with_file_name(PLAYER);
        swap(&[(player, here), (kk, program.clone())])
            .map_err(|e| Error::invalid(format!("the update could not take its place: {e}")))?;
        let _ = fs::remove_dir_all(&work);
        Ok(program)
    })
    .await
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    tokio::task::spawn_blocking(work)
        .await
        .unwrap_or_else(|e| Err(Error::new(Code::Internal, format!("update: {e}"))))
}

async fn download(core: &Core, pack: &Asset, received: &AtomicU64) -> Result<Vec<u8>> {
    let cut = || Error::new(Code::UpstreamUnreachable, "the update was cut");
    let too_large = || Error::new(Code::UpstreamTooLarge, "the update is too large");
    if pack.size > LARGEST {
        return Err(too_large());
    }
    let mut answer = core.net.open(call(&pack.browser_download_url)?).await?;
    if !answer.status().is_success() {
        return Err(cut());
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = answer.chunk().await.map_err(|_| cut())? {
        bytes.extend_from_slice(&chunk);
        if bytes.len() as u64 > LARGEST {
            return Err(too_large());
        }
        let done = bytes.len() as u64 * 100 / pack.size.max(1);
        received.store(done.min(100), Ordering::Relaxed);
    }
    Ok(bytes)
}

/// Beside the program: on the same disk, a file changes place at once.
fn work_folder(program: &Path) -> PathBuf {
    program.with_file_name("kk-update")
}

fn of_windows(name: &str) -> Command {
    let windows = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
    let mut command = Command::new(Path::new(&windows).join("System32").join(name));
    command.creation_flags(CREATE_NO_WINDOW.0);
    command
}

/// Windows keeps the files packed and reads them as usual: 67 MB on the disk instead of 185, and KK
/// opens as fast. A disk that cannot do it keeps them as they are.
fn pack_tight(files: [&Path; 2]) {
    let _ = of_windows("compact.exe")
        .args(["/c", "/f", "/exe:lzx"])
        .args(files)
        .stdout(Stdio::null())
        .status();
}

/// Windows has its own `tar`, which reads zip files.
fn unpack(work: &Path, bytes: &[u8]) -> Result<()> {
    let failed = |what: String| Error::invalid(format!("the update could not be opened: {what}"));
    let pack = work.join(PACK);
    fs::write(&pack, bytes).map_err(|e| failed(e.to_string()))?;
    let done = of_windows("tar.exe")
        .arg("-xf")
        .arg(&pack)
        .arg("-C")
        .arg(work)
        .status()
        .map_err(|e| failed(e.to_string()))?;
    match done.success() {
        true => Ok(()),
        false => Err(failed(done.to_string())),
    }
}

fn old(file: &Path) -> PathBuf {
    let mut name = file.as_os_str().to_owned();
    name.push(".old");
    name.into()
}

/// Each new file takes the place of the one in use, which Windows lets move but not erase. All of
/// them, or none.
fn swap(files: &[(PathBuf, PathBuf)]) -> std::io::Result<()> {
    for (n, (new, place)) in files.iter().enumerate() {
        let moved = fs::metadata(new)
            .and_then(|_| fs::rename(place, old(place)))
            .and_then(|()| {
                fs::rename(new, place).inspect_err(|_| {
                    let _ = fs::rename(old(place), place);
                })
            });
        if let Err(error) = moved {
            for (new, place) in files[..n].iter().rev() {
                let _ = fs::rename(place, new).and_then(|()| fs::rename(old(place), place));
            }
            return Err(error);
        }
    }
    Ok(())
}

/// What the last update left. One that was cut, by a loss of power, may have moved a file away
/// without putting the new one in its place: it comes back.
fn tidy(program: &Path) {
    for place in [program.to_owned(), program.with_file_name(PLAYER)] {
        let _ = match place.exists() {
            true => fs::remove_file(old(&place)),
            false => fs::rename(old(&place), &place),
        };
    }
    let _ = fs::remove_dir_all(work_folder(program));
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    #[test]
    fn only_a_later_version_is_an_update() {
        for (tag, here) in [
            ("v0.1.2", "0.1.1"),
            ("v0.10.0", "0.9.3"),
            ("1.0.0", "0.9.9"),
        ] {
            assert!(is_newer(tag, here), "{tag} after {here}");
            assert!(!is_newer(here, tag), "{here} before {tag}");
        }
        assert!(!is_newer("v0.1.1", "0.1.1"));
        assert!(!is_newer("nightly", "0.1.1"));
    }

    #[test]
    fn an_update_cut_in_the_middle_loses_no_file() {
        let folder = std::env::temp_dir().join(format!("kk-tidy-{}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        let (program, player) = (folder.join(PROGRAM), folder.join(PLAYER));
        // The player was moved away, and the new one never came.
        for (file, text) in [(&program, "kk"), (&old(&program), "kk before")] {
            fs::write(file, text).unwrap();
        }
        fs::write(old(&player), "player").unwrap();
        tidy(&program);
        let left = fs::read_dir(&folder).unwrap().count();
        let read = [&program, &player].map(|file| fs::read_to_string(file).unwrap());
        fs::remove_dir_all(folder).unwrap();
        assert_eq!((left, read), (2, ["kk".to_owned(), "player".to_owned()]));
    }

    #[test]
    fn all_the_files_change_or_none() {
        let folder = std::env::temp_dir().join(format!("kk-swap-{}", std::process::id()));
        fs::create_dir_all(folder.join("new")).unwrap();
        let files = ["a", "b"].map(|name| (folder.join("new").join(name), folder.join(name)));
        for (_, place) in &files {
            fs::write(place, "before").unwrap();
        }
        fs::write(&files[0].0, "after").unwrap();
        let read = || {
            files
                .each_ref()
                .map(|(_, at)| fs::read_to_string(at).unwrap())
        };
        assert!(swap(&files).is_err());
        assert_eq!(read(), ["before", "before"]);
        fs::write(&files[1].0, "after").unwrap();
        swap(&files).unwrap();
        assert_eq!(read(), ["after", "after"]);
        fs::remove_dir_all(folder).unwrap();
    }
}
