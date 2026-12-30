//! A second player that shows nothing: it reads where the user points on the bar of the time. It gives
//! the small picture of that moment. With a torrent, this part is also already received when they
//! click.

use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};

use gpui_kit::RenderImage;
use tokio::sync::watch;

use super::mpv::{Event, Mpv};

const OPTIONS: [(&str, &str); 13] = [
    ("config", "no"),
    ("ytdl", "no"),
    ("vo", "null"),
    ("aid", "no"),
    ("sid", "no"),
    ("pause", "yes"),
    ("idle", "yes"),
    ("keep-open", "yes"),
    // The closest picture that stands alone: the exact one needs up to ten seconds of video before it.
    ("hr-seek", "no"),
    ("vd-lavc-threads", "1"),
    ("demuxer-max-bytes", "4MiB"),
    ("demuxer-max-back-bytes", "0"),
    // Small first, then the colors: HDR becomes ordinary colors, the others stay as they are. White
    // is what shines at 300 nits (1.5 times 203), brighter than that is white too.
    // shortcut: Dolby Vision without HDR10 inside has wrong colors, until a filter of mpv reads it.
    (
        "vf",
        "lavfi=[scale=320:trunc(160/dar)*2,setsar=1],format=sig-peak=1.5,\
         format=gamma=bt.1886:primaries=bt.709:colormatrix=bt.709:convert=yes",
    ),
];
/// A picture this far from a place still tells what happens there.
const NEAR: u64 = 10_000;

enum Word {
    Look(u64),
    Told(Event),
    Closed,
}

/// A small picture of the video.
pub struct Glimpse {
    picture: Arc<RenderImage>,
    at: u64,
    /// The place that was asked: `at` is the closest picture before it.
    asked: u64,
}

impl Glimpse {
    /// The very picture that would be found for this place.
    fn is_of(&self, ms: u64) -> bool {
        (self.at..=self.asked).contains(&ms)
    }

    fn is_near(&self, ms: u64) -> bool {
        self.is_of(ms) || self.at.abs_diff(ms) <= NEAR
    }
}

/// Where mpv goes. Only the last place asked counts.
#[derive(Default)]
struct Way {
    /// Not told to mpv yet.
    next: Option<u64>,
    /// Told, and whether mpv left for it: a picture that comes before is of an older place.
    going: Option<(u64, bool)>,
}

impl Way {
    fn left(&mut self) {
        if let Some((_, left)) = &mut self.going {
            *left = true;
        }
    }

    /// The place mpv arrived at.
    fn arrived(&mut self) -> Option<u64> {
        let (place, _) = self.going.take_if(|(_, left)| *left)?;
        Some(place)
    }

    /// The place to tell mpv now. It leaves an older one at once, but not before it said it left for
    /// it.
    fn go(&mut self) -> Option<u64> {
        if matches!(self.going, Some((_, false))) {
            return None;
        }
        let place = self.next.take()?;
        self.going = Some((place, false));
        Some(place)
    }
}

pub struct Scout {
    words: Sender<Word>,
    last: watch::Receiver<Option<Glimpse>>,
}

impl Scout {
    pub fn open(address: String) -> Self {
        let (words, heard) = channel();
        let (found, last) = watch::channel(None);
        let told = words.clone();
        std::thread::spawn(move || {
            let listener = move |event| {
                let _ = told.send(Word::Told(event));
            };
            // Without it, the bar tells the time alone.
            if let Ok(mpv) = Mpv::open(&OPTIONS, &[], listener) {
                explore(&mpv, &address, &heard, &found);
                mpv.close();
            }
        });
        Self { words, last }
    }

    pub fn look_at(&self, ms: u64) {
        let _ = self.words.send(Word::Look(ms));
    }

    /// Changes at each picture.
    pub fn news(&self) -> watch::Receiver<Option<Glimpse>> {
        self.last.clone()
    }

    /// The picture of this place, or of one close to it.
    pub fn picture(&self, ms: u64) -> Option<Arc<RenderImage>> {
        let last = self.last.borrow();
        let glimpse = last.as_ref().filter(|glimpse| glimpse.is_near(ms))?;
        Some(glimpse.picture.clone())
    }
}

impl Drop for Scout {
    fn drop(&mut self) {
        // mpv also holds the other end: the thread does not see that we are gone.
        let _ = self.words.send(Word::Closed);
    }
}

fn explore(
    mpv: &Mpv,
    address: &str,
    heard: &Receiver<Word>,
    found: &watch::Sender<Option<Glimpse>>,
) {
    let mut open = false;
    let mut way = Way::default();
    for word in heard {
        match word {
            Word::Look(ms) => way.next = Some(ms),
            Word::Told(Event::Seeking) => way.left(),
            Word::Told(Event::Restarted) => {
                if let Some(glimpse) = way.arrived().and_then(|asked| glimpse(mpv, asked)) {
                    crate::mark("glimpse");
                    found.send_replace(Some(glimpse));
                }
            }
            // The video itself may still play: no picture is better than asking again and again.
            Word::Told(Event::Failed(_)) | Word::Closed => return,
            Word::Told(_) => {}
        }
        if way.going.is_none() {
            let last = found.borrow();
            // It is on screen already.
            way.next = way
                .next
                .filter(|ms| !last.as_ref().is_some_and(|last| last.is_of(*ms)));
        }
        let Some(place) = way.go() else { continue };
        let place = format!("{:.3}", place as f64 / 1000.);
        let _ = if open {
            mpv.command(&["seek", &place, "absolute+keyframes"])
        } else {
            mpv.command(&[
                "loadfile",
                address,
                "replace",
                "-1",
                &format!("start={place}"),
            ])
        };
        open = true;
    }
}

fn glimpse(mpv: &Mpv, asked: u64) -> Option<Glimpse> {
    let at = mpv.get("time-pos")?.parse::<f64>().ok()?;
    let picture = image::Frame::new(mpv.picture()?);
    Some(Glimpse {
        picture: Arc::new(RenderImage::new(vec![picture])),
        at: (at.max(0.) * 1000.) as u64,
        asked,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_picture_of_the_last_place_is_kept() {
        let mut way = Way {
            next: Some(10),
            going: None,
        };
        assert_eq!(way.go(), Some(10));
        // Two places while mpv has not left yet: the first one is forgotten.
        way.next = Some(20);
        assert_eq!(way.go(), None);
        way.next = Some(30);
        way.left();
        assert_eq!(way.go(), Some(30));
        // The picture of 10 comes late.
        assert_eq!(way.arrived(), None);
        way.left();
        assert_eq!(way.arrived(), Some(30));
        assert_eq!((way.arrived(), way.go()), (None, None));
    }

    #[test]
    fn a_picture_is_never_of_somewhere_else() {
        let picture = Arc::new(RenderImage::new(Vec::<image::Frame>::new()));
        let (at, asked) = (100_000, 125_000);
        let glimpse = Glimpse { picture, at, asked };
        let near = [89_999, 90_000, 110_001, 125_000, 125_001].map(|ms| glimpse.is_near(ms));
        assert_eq!(near, [false, true, true, true, false]);
    }
}
