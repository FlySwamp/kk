//! Posters and backgrounds: downloaded once, kept on the disk, and in memory at the size they are
//! drawn. A home page holds a thousand of them, only what is on screen is loaded.

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use film_core::Core;
use film_core::error::{Code, Error, Result};
use film_core::network::client::Call;
use gpui_kit::*;
use image::imageops::FilterType;
use tokio::sync::Semaphore;

use crate::engine::engine;

const MAX_MEMORY: usize = 96 * 1024 * 1024;
const MAX_DISK: u64 = 200 * 1024 * 1024;
/// A picture drawn this recently is still on screen.
const ON_SCREEN: Duration = Duration::from_secs(2);
/// A server that did not answer is asked again after this.
const TRY_AGAIN: Duration = Duration::from_secs(60);

static READING: Semaphore = Semaphore::const_new(6);

/// What is done to a picture before it is drawn.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Finish {
    Plain,
    /// A logo. One of a single colour becomes white, to be read on any picture. One of several
    /// colours stays as it is: its shape alone would say nothing.
    White,
    /// Out of focus, for what is behind words.
    Soft,
    /// Only spots of colour: nothing in it is recognized.
    Hidden,
    /// In one colour, from black to white.
    Tint(u32),
    /// Goes away towards the bottom: whole until `from`, gone at `to`, in hundredths of its height.
    /// `light`: how bright it is kept, in hundredths.
    Fade {
        from: u8,
        to: u8,
        light: u8,
    },
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct Key {
    url: SharedString,
    /// In pixels of the screen.
    width: u32,
    finish: Finish,
}

/// The two colours a page takes from its picture.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tones {
    /// Very dark: behind the words.
    pub deep: Hsla,
    /// Lively: for the marks and the buttons.
    pub accent: Hsla,
}

struct Ready {
    picture: Arc<RenderImage>,
    bytes: usize,
    tones: Tones,
}

enum State {
    /// The views to draw again when it arrives.
    Coming(Vec<EntityId>),
    Here(Arc<RenderImage>, usize),
    Missing(Instant),
}

struct Entry {
    state: State,
    used: Instant,
}

struct Pictures {
    entries: HashMap<Key, Entry>,
    tones: HashMap<SharedString, Tones>,
    bytes: usize,
    folder: PathBuf,
}
impl Global for Pictures {}

/// The colours of a picture already drawn once.
pub fn tones(url: &str, cx: &App) -> Option<Tones> {
    cx.global::<Pictures>().tones.get(url).copied()
}

pub fn init(cx: &mut App) {
    let engine = engine(cx);
    let folder = engine.folder.join("pictures");
    let old = folder.clone();
    engine.spawn(async move { tokio::task::spawn_blocking(move || tidy(&old, MAX_DISK)).await });
    cx.set_global(Pictures {
        entries: HashMap::new(),
        tones: HashMap::new(),
        bytes: 0,
        folder,
    });
}

/// The picture if it is there, else `None`: the view is drawn again when it arrives.
pub fn picture(
    url: &str,
    width: Pixels,
    window: &mut Window,
    cx: &mut App,
) -> Option<Arc<RenderImage>> {
    finished(url, width, Finish::Plain, window, cx)
}

pub fn finished(
    url: &str,
    width: Pixels,
    finish: Finish,
    window: &mut Window,
    cx: &mut App,
) -> Option<Arc<RenderImage>> {
    // By steps: a window being resized does not read each picture again for every pixel.
    let width = (f32::from(width) * window.scale_factor()).ceil() as u32;
    let key = Key {
        url: SharedString::from(url),
        width: width.next_multiple_of(if width > 600 { 160 } else { 32 }),
        finish,
    };
    let view = window.current_view();
    let now = Instant::now();
    let pictures = cx.global_mut::<Pictures>();
    if let Some(entry) = pictures.entries.get_mut(&key) {
        entry.used = now;
        match &mut entry.state {
            State::Here(picture, _) => return Some(picture.clone()),
            State::Coming(views) => {
                if !views.contains(&view) {
                    views.push(view);
                }
                return None;
            }
            State::Missing(since) if since.elapsed() < TRY_AGAIN => return None,
            State::Missing(_) => {}
        }
    }
    let state = State::Coming(vec![view]);
    pictures
        .entries
        .insert(key.clone(), Entry { state, used: now });
    let folder = pictures.folder.clone();
    let engine = engine(cx);
    let coming = engine.spawn(load(engine.core.clone(), folder, key.clone()));
    cx.spawn(async move |cx| {
        let loaded = coming.await.ok().and_then(Result::ok);
        cx.update(|cx| arrived(key, loaded, cx));
    })
    .detach();
    None
}

fn arrived(key: Key, loaded: Option<Ready>, cx: &mut App) {
    let pictures = cx.global_mut::<Pictures>();
    let Some(entry) = pictures.entries.get_mut(&key) else {
        return;
    };
    let state = match loaded {
        Some(ready) => {
            pictures.bytes += ready.bytes;
            pictures.tones.insert(key.url.clone(), ready.tones);
            State::Here(ready.picture, ready.bytes)
        }
        None => State::Missing(Instant::now()),
    };
    let State::Coming(views) = std::mem::replace(&mut entry.state, state) else {
        return;
    };
    let gone = pictures.make_room();
    for picture in gone {
        cx.drop_image(picture, None);
    }
    for view in views {
        cx.notify(view);
    }
}

impl Pictures {
    fn make_room(&mut self) -> Vec<Arc<RenderImage>> {
        let mut gone = Vec::new();
        if self.bytes <= MAX_MEMORY {
            return gone;
        }
        let mut old: Vec<(Instant, Key)> = self
            .entries
            .iter()
            .filter(|(_, e)| matches!(e.state, State::Here(..)) && e.used.elapsed() > ON_SCREEN)
            .map(|(key, e)| (e.used, key.clone()))
            .collect();
        old.sort_by_key(|(used, _)| *used);
        for (_, key) in old {
            // Some room in advance, not to do this for each new picture.
            if self.bytes <= MAX_MEMORY * 3 / 4 {
                break;
            }
            if let Some(Entry {
                state: State::Here(picture, bytes),
                ..
            }) = self.entries.remove(&key)
            {
                self.bytes -= bytes;
                gone.push(picture);
            }
        }
        gone
    }
}

async fn load(core: Core, folder: PathBuf, key: Key) -> Result<Ready> {
    let mut hash = DefaultHasher::new();
    key.url.hash(&mut hash);
    let path = folder.join(format!("{:016x}", hash.finish()));
    let (width, finish) = (key.width, key.finish);
    // Each one takes several megabytes and a thread while it is read.
    let turn = READING.acquire().await;
    let kept = tokio::fs::read(&path).await.ok();
    if let Some(bytes) = kept {
        let read = tokio::task::spawn_blocking(move || decode(&bytes, width, finish)).await;
        // Cut by a full disk or a loss of power: received again.
        if let Ok(Ok(ready)) = read {
            return Ok(ready);
        }
    }
    drop(turn);
    let bytes = download(&core, &key.url).await?;
    let _turn = READING.acquire().await;
    let work = move || {
        let decoded = decode(&bytes, width, finish)?;
        // Losing it only costs another download.
        if std::fs::create_dir_all(&folder).is_ok() {
            let _ = std::fs::write(&path, &bytes);
        }
        Ok(decoded)
    };
    tokio::task::spawn_blocking(work)
        .await
        .unwrap_or_else(|_| Err(unreadable()))
}

async fn download(core: &Core, url: &str) -> Result<Vec<u8>> {
    let url = url::Url::parse(url).map_err(|_| Error::invalid("not the address of a picture"))?;
    let mut call = Call::get(url);
    // The address comes from an addon: it may not lead inside the home network.
    call.given_by = url::Url::parse("https://addon.invalid").ok();
    Ok(core.net.send(call).await?.ok()?.body.to_vec())
}

fn unreadable() -> Error {
    Error::new(Code::UpstreamInvalid, "not a picture we can read")
}

fn decode(bytes: &[u8], width: u32, finish: Finish) -> Result<Ready> {
    let picture = image::load_from_memory(bytes).map_err(|_| unreadable())?;
    let picture = match finish {
        // Enough for something out of focus, and light.
        Finish::Soft => picture.thumbnail(320, 320).blur(9.),
        Finish::Hidden => {
            let spots = picture.resize_exact(12, 7, FilterType::Triangle).blur(1.1);
            spots.resize_exact(256, 144, FilterType::CatmullRom)
        }
        _ => picture,
    };
    let tones = tones_of(&picture);
    let picture = if picture.width() > width {
        let height = u64::from(picture.height()) * u64::from(width) / u64::from(picture.width());
        picture.resize_exact(width, (height as u32).max(1), FilterType::Triangle)
    } else {
        picture
    };
    let mut picture = picture.into_rgba8();
    if finish == Finish::White && is_plain(&picture) {
        for pixel in picture.pixels_mut() {
            pixel.0 = [255, 255, 255, pixel.0[3]];
        }
    }
    if let Finish::Tint(color) = finish {
        let [_, r, g, b] = color.to_be_bytes().map(f32::from);
        for pixel in picture.pixels_mut() {
            let [red, green, blue, alpha] = pixel.0;
            let light = |part: u8, share: f32| f32::from(part) / 255. * share;
            let light = light(red, 0.299) + light(green, 0.587) + light(blue, 0.114);
            let part = |of: f32| match light < 0.5 {
                true => of * light * 2.,
                false => of + (255. - of) * (light * 2. - 1.),
            };
            pixel.0 = [part(r) as u8, part(g) as u8, part(b) as u8, alpha];
        }
    }
    if let Finish::Fade { from, to, light } = finish {
        let high = picture.height().max(1) as f32;
        let (from, to) = (f32::from(from) / 100., f32::from(to) / 100.);
        for (_, y, pixel) in picture.enumerate_pixels_mut() {
            let kept = ((to - y as f32 / high) / (to - from).max(0.01)).clamp(0., 1.);
            let [r, g, b, a] = pixel.0;
            let lit = |part: u8| (u16::from(part) * u16::from(light) / 100).min(255) as u8;
            pixel.0 = [lit(r), lit(g), lit(b), (f32::from(a) * kept) as u8];
        }
    }
    // The graphics card wants blue first.
    for pixel in picture.pixels_mut() {
        pixel.0.swap(0, 2);
    }
    let bytes = picture.as_raw().len();
    let picture = RenderImage::new(vec![image::Frame::new(picture)]);
    Ok(Ready {
        picture: Arc::new(picture),
        bytes,
        tones,
    })
}

/// Whether a logo is only a shape: one colour, or too dark for a dark page.
fn is_plain(logo: &image::RgbaImage) -> bool {
    let lights = logo.pixels().filter(|pixel| pixel.0[3] > 200).map(|pixel| {
        let [r, g, b, _] = pixel.0.map(f32::from);
        (0.299 * r + 0.587 * g + 0.114 * b) / 255.
    });
    let (mut count, mut sum, mut squares, mut dark) = (0f32, 0f32, 0f32, 0f32);
    for light in lights {
        count += 1.;
        sum += light;
        squares += light * light;
        dark += f32::from(u8::from(light < 0.18));
    }
    // Without transparency, it is a photo.
    if count < 1. || count > logo.pixels().len() as f32 * 0.95 {
        return false;
    }
    let middle = sum / count;
    let spread = (squares / count - middle * middle).max(0.).sqrt();
    spread < 0.13 || dark > count * 0.6
}

/// The colour that is there the most, once grey, black and white are left aside.
fn tones_of(picture: &image::DynamicImage) -> Tones {
    let small = picture.thumbnail(48, 48).into_rgb8();
    let mut hues = [(0f32, 0f32, 0f32); 24];
    let (mut grey, mut count) = (0f32, 0f32);
    for pixel in small.pixels() {
        let [r, g, b] = pixel.0.map(|part| f32::from(part) / 255.);
        let color = Hsla::from(Rgba { r, g, b, a: 1. });
        // How lively it is: pale and dark parts weigh little.
        let weight = color.s * (1. - (2. * color.l - 1.).abs());
        let place = &mut hues[((color.h * 24.) as usize).min(23)];
        *place = (
            place.0 + weight,
            place.1 + color.h * weight,
            place.2 + color.s * weight,
        );
        grey += 1. - weight;
        count += 1.;
    }
    let best = hues.iter().copied().max_by(|a, b| a.0.total_cmp(&b.0));
    let (weight, hue, strength) = best.unwrap_or_default();
    if weight < 0.01 * count.max(1.) || grey <= 0. {
        return Tones {
            deep: hsla(0.61, 0.12, 0.05, 1.),
            accent: hsla(0., 0., 0.92, 1.),
        };
    }
    let (hue, strength) = (hue / weight, strength / weight);
    Tones {
        deep: hsla(hue, (strength * 0.75).min(0.55), 0.065, 1.),
        accent: hsla(hue, strength.clamp(0.55, 0.95), 0.62, 1.),
    }
}

/// Removes the pictures downloaded first when the folder is too large.
fn tidy(folder: &Path, max: u64) {
    let Ok(files) = std::fs::read_dir(folder) else {
        return;
    };
    let mut files: Vec<(SystemTime, u64, PathBuf)> = files
        .flatten()
        .filter_map(|file| {
            let about = file.metadata().ok()?;
            Some((about.modified().ok()?, about.len(), file.path()))
        })
        .collect();
    files.sort();
    let mut total: u64 = files.iter().map(|(_, size, _)| size).sum();
    for (_, size, path) in files {
        if total <= max {
            break;
        }
        if std::fs::remove_file(path).is_ok() {
            total -= size;
        }
    }
}

#[cfg(test)]
mod tests {
    // The interface library has a `test` of its own.
    use core::prelude::v1::test;

    use super::*;

    #[test]
    fn a_picture_is_kept_at_the_size_it_is_drawn() {
        let mut file = std::io::Cursor::new(Vec::new());
        image::RgbImage::from_pixel(500, 750, image::Rgb([200, 100, 50]))
            .write_to(&mut file, image::ImageFormat::Png)
            .unwrap();
        let ready = decode(file.get_ref(), 160, Finish::Plain).unwrap();
        assert_eq!(ready.bytes, 160 * 240 * 4);
        assert_eq!(
            &ready.picture.as_bytes(0).unwrap()[..4],
            [50, 100, 200, 255]
        );
        // Orange stays orange, dark behind words and lively on a button.
        assert!((ready.tones.accent.h - 20. / 360.).abs() < 0.02);
        assert!(ready.tones.deep.l < 0.1 && ready.tones.accent.l > 0.5);
        assert!(decode(b"<html>", 160, Finish::Plain).is_err());
    }

    #[test]
    fn a_logo_becomes_white_but_a_photo_does_not() {
        let png = |alpha: u8| {
            let mut file = std::io::Cursor::new(Vec::new());
            let mut logo = image::RgbaImage::from_pixel(40, 40, image::Rgba([10, 20, 30, 255]));
            for x in 0..20 {
                for y in 0..40 {
                    logo.put_pixel(x, y, image::Rgba([10, 20, 30, alpha]));
                }
            }
            logo.write_to(&mut file, image::ImageFormat::Png).unwrap();
            decode(file.get_ref(), 40, Finish::White).unwrap().picture
        };
        let last =
            |picture: Arc<RenderImage>| picture.as_bytes(0).unwrap()[39 * 4..40 * 4].to_vec();
        assert_eq!(last(png(0)), [255, 255, 255, 255]);
        assert_eq!(last(png(255)), [30, 20, 10, 255]);
        // Green squares with white letters: only their colours say what they are.
        let mut two = image::RgbaImage::from_pixel(40, 40, image::Rgba([0, 0, 0, 0]));
        for x in 0..20 {
            for y in 0..40 {
                let color = if y < 20 {
                    [20, 110, 50, 255]
                } else {
                    [255, 255, 255, 255]
                };
                two.put_pixel(x, y, image::Rgba(color));
            }
        }
        assert!(!is_plain(&two));
    }

    #[test]
    fn the_oldest_files_go_first() {
        let folder = std::env::temp_dir().join(format!("kk-pictures-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        for (n, name) in ["old", "middle", "new"].iter().enumerate() {
            let path = folder.join(name);
            std::fs::write(&path, [0; 10]).unwrap();
            let at = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000 + n as u64);
            let file = std::fs::File::options().write(true).open(&path).unwrap();
            file.set_modified(at).unwrap();
        }
        tidy(&folder, 20);
        let left = ["old", "middle", "new"].map(|name| folder.join(name).exists());
        std::fs::remove_dir_all(&folder).unwrap();
        assert_eq!(left, [false, true, true]);
    }
}
