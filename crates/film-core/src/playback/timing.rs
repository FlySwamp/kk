// Inspiré de NuvioDesktop@56d73f7 : composeApp/src/commonMain/kotlin/com/nuvio/app/features/autosync/

//! Puts the subtitles of the addons at the right time. Most videos hold subtitles of their own, in one
//! language or another, and the index of the file says when each of their lines starts. The lines of
//! the other subtitles start at the same moments, once shifted by the right amount. It may change
//! along the video: a scene that one version does not have, or a clock that is not the same.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use futures::TryStreamExt;
use tokio::time::timeout;

use crate::error::{Error, Result};
use crate::playback::play::{Format, Session};
use crate::user::settings::FIX_TIMING;
use crate::{Core, lock};

/// Subtitles that come late are worse than subtitles that are a little off.
const WAIT: Duration = Duration::from_secs(8);
/// Enough for the start of a file: what it holds, and where its index is.
const HEAD: u64 = 512 * 1024;
const MAX_INDEX: u64 = 24 * 1024 * 1024;
/// Fewer lines than this prove nothing.
const FEW: usize = 30;
/// How far the right moment is looked for.
const FAR_MS: i64 = 180_000;
const BIN_MS: i64 = 100;
/// Lines looked for together: some minutes of a video.
const GROUP: usize = 50;
/// More than a clock can drift between two groups: a scene is missing.
const JUMP_MS: u64 = 700;
/// Nobody sees less than this.
const NOTHING_MS: i64 = 120;
/// A video made for one frequency, and subtitles for another.
const SPEEDS: [f64; 7] = [
    1.,
    25. / 23.976,
    23.976 / 25.,
    24. / 23.976,
    23.976 / 24.,
    25. / 24.,
    24. / 25.,
];

/// What was done to the last subtitles given for a playback.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Timing {
    /// The video has no subtitles of its own to compare with.
    Unknown,
    /// They do not look like those of the video: made for another one.
    Strange,
    Right,
    /// By this many milliseconds, in the middle of the video.
    Moved(i64),
}

/// Where each moment of the subtitles goes.
#[derive(Debug, Clone, PartialEq)]
struct Fix {
    speed: f64,
    /// Moments of the subtitles, once at the right speed, and what is added to them. Never empty.
    shifts: Vec<(i64, i64)>,
}

impl Fix {
    fn apply(&self, ms: i64) -> i64 {
        let at = (ms as f64 * self.speed).round() as i64;
        let after = self.shifts.partition_point(|(place, _)| *place <= at);
        let shift = match (
            after.checked_sub(1).map(|n| self.shifts[n]),
            self.shifts.get(after),
        ) {
            (Some((from, before)), Some(&(to, next))) if before.abs_diff(next) > JUMP_MS => {
                // Another scene: nothing in between makes sense.
                if at - from < to - at { before } else { next }
            }
            (Some((from, before)), Some(&(to, next))) => {
                before + (next - before) * (at - from) / (to - from).max(1)
            }
            (Some((_, only)), None) => only,
            (None, first) => first.map_or(0, |(_, shift)| *shift),
        };
        (at + shift).max(0)
    }

    fn middle(&self) -> i64 {
        let mut all: Vec<i64> = self.shifts.iter().map(|(_, shift)| *shift).collect();
        all.sort_unstable();
        all.get(all.len() / 2).copied().unwrap_or_default()
    }

    fn is_nothing(&self) -> bool {
        let seen = self
            .shifts
            .iter()
            .any(|(_, shift)| shift.abs() >= NOTHING_MS);
        (self.speed - 1.).abs() < 1e-9 && !seen
    }
}

impl Core {
    /// These subtitles, in WebVTT, at the time of the video when it is known.
    pub(crate) async fn put_on_time(&self, session: &Arc<Session>, vtt: String) -> String {
        if !self.settings().await.is_ok_and(|s| s.on(FIX_TIMING)) {
            *lock(&session.timing) = None;
            return vtt;
        }
        let lines = session.lines.get_or_init(async || {
            let read = self.lines_of(session).await;
            read.unwrap_or_else(|error| {
                tracing::debug!(%error, "no lines to compare with");
                Vec::new()
            })
        });
        let lines = timeout(WAIT, lines).await.ok();
        let (timing, vtt) = match lines.filter(|lines| !lines.is_empty()) {
            None => (Timing::Unknown, vtt),
            Some(lines) => match align(lines, &starts(&vtt)) {
                None => (Timing::Strange, vtt),
                Some(fix) if fix.is_nothing() => (Timing::Right, vtt),
                Some(fix) => {
                    let timing = match fix.middle() {
                        // Only somewhere, by next to nothing.
                        middle if middle.abs() < NOTHING_MS => Timing::Right,
                        middle => Timing::Moved(middle),
                    };
                    (timing, retime(&vtt, &fix))
                }
            },
        };
        tracing::debug!(?timing, "subtitles put on time");
        *lock(&session.timing) = Some(timing);
        vtt
    }

    /// `None` when the user does not want it, or before any subtitles.
    pub fn timing(&self, session: &str) -> Option<Timing> {
        let session = self.session(session).ok()?;
        *lock(&session.timing)
    }

    /// When each line of the subtitles inside the video starts.
    async fn lines_of(&self, session: &Arc<Session>) -> Result<Vec<i64>> {
        let size = {
            let link = session.link.lock().await;
            let whole = link.seekable && link.format == Format::File;
            link.size.filter(|_| whole)
        };
        let size = size.ok_or_else(|| Error::not_found("a file with an index"))?;
        let head = self.part_of(session, 0, HEAD.min(size)).await?;
        let place = Places::read(&head).ok_or_else(|| Error::not_found("a Matroska file"))?;
        let from = place.index;
        let start = self.part_of(session, from, (from + 16).min(size)).await?;
        let (id, long, before) =
            element(&start).ok_or_else(|| Error::not_found("the index of the video"))?;
        if id != CUES || long > MAX_INDEX {
            return Err(Error::not_found("the index of the video"));
        }
        let from = from + before as u64;
        let index = self.part_of(session, from, (from + long).min(size)).await?;
        place
            .lines(&index)
            .ok_or_else(|| Error::not_found("subtitles inside the video"))
    }

    async fn part_of(&self, session: &Arc<Session>, from: u64, to: u64) -> Result<Vec<u8>> {
        let range = format!("bytes={from}-{}", to.saturating_sub(1));
        let part = self.read_range(session.clone(), &range).await?;
        part.try_fold(Vec::new(), async |mut all, bytes| {
            all.extend_from_slice(&bytes);
            Ok(all)
        })
        .await
    }
}

// ---- Matroska: https://www.rfc-editor.org/rfc/rfc9559

const SEGMENT: u32 = 0x1853_8067;
const SEEK_HEAD: u32 = 0x114D_9B74;
const SEEK: u32 = 0x4DBB;
const SEEK_ID: u32 = 0x53AB;
const SEEK_POSITION: u32 = 0x53AC;
const INFO: u32 = 0x1549_A966;
const SCALE: u32 = 0x2A_D7B1;
const TRACKS: u32 = 0x1654_AE6B;
const TRACK: u32 = 0xAE;
const TRACK_NUMBER: u32 = 0xD7;
const TRACK_TYPE: u32 = 0x83;
const CODEC: u32 = 0x86;
const CUES: u32 = 0x1C53_BB6B;
const CUE_POINT: u32 = 0xBB;
const CUE_TIME: u32 = 0xB3;
const CUE_PLACE: u32 = 0xB7;
const CUE_TRACK: u32 = 0xF7;
const SUBTITLES: u64 = 0x11;

/// The number of bytes of a number, from its first byte.
fn width(first: u8) -> usize {
    first.leading_zeros() as usize + 1
}

/// The id, the length, and how many bytes they take.
fn element(bytes: &[u8]) -> Option<(u32, u64, usize)> {
    let wide = width(*bytes.first()?);
    if wide > 4 {
        return None;
    }
    let id = bytes.get(..wide)?;
    let id = id.iter().fold(0, |all, byte| all << 8 | u32::from(*byte));
    let rest = bytes.get(wide..)?;
    let first = *rest.first()?;
    let long = width(first);
    if long > 8 {
        return None;
    }
    let mut size = u64::from(first) & ((1 << (8 - long)) - 1);
    for byte in rest.get(1..long)? {
        size = size << 8 | u64::from(*byte);
    }
    // Only ones: nobody knows yet, as for a live video.
    if size == (1 << (7 * long)) - 1 {
        size = u64::MAX;
    }
    Some((id, size, wide + long))
}

/// The elements one after the other. The last one may be cut.
fn elements(mut bytes: &[u8]) -> impl Iterator<Item = (u32, &[u8])> {
    std::iter::from_fn(move || {
        let (id, long, before) = element(bytes)?;
        let rest = &bytes[before..];
        let long = usize::try_from(long).unwrap_or(usize::MAX).min(rest.len());
        let (inside, after) = rest.split_at(long);
        bytes = after;
        Some((id, inside))
    })
}

fn number(bytes: &[u8]) -> u64 {
    let last = &bytes[bytes.len().saturating_sub(8)..];
    last.iter().fold(0, |all, byte| all << 8 | u64::from(*byte))
}

/// What the start of a file says.
struct Places {
    /// Where the index begins in the file.
    index: u64,
    /// Nanoseconds.
    scale: u64,
    /// The subtitles, and how much their index says about the dialogue: pictures also say when they
    /// go, and the styled ones have every sign and every song.
    tracks: HashMap<u64, u8>,
}

impl Places {
    fn read(head: &[u8]) -> Option<Self> {
        // The header of the format, then the only segment.
        let (_, long, before) = element(head)?;
        let after = usize::try_from(long).ok()?.checked_add(before)?;
        let (id, _, wide) = element(head.get(after..)?)?;
        if id != SEGMENT {
            return None;
        }
        let begins = after + wide;
        let mut places = Self {
            index: 0,
            scale: 1_000_000,
            tracks: HashMap::new(),
        };
        for (id, inside) in elements(&head[begins..]) {
            match id {
                SEEK_HEAD => {
                    for (_, seek) in elements(inside).filter(|(id, _)| *id == SEEK) {
                        let of = |wanted| elements(seek).find(|(id, _)| *id == wanted);
                        let (what, at) = (of(SEEK_ID)?, of(SEEK_POSITION)?);
                        if number(what.1) == u64::from(CUES) {
                            places.index = (begins as u64).checked_add(number(at.1))?;
                        }
                    }
                }
                INFO => {
                    if let Some((_, scale)) = elements(inside).find(|(id, _)| *id == SCALE) {
                        places.scale = number(scale);
                    }
                }
                TRACKS => {
                    for (_, track) in elements(inside).filter(|(id, _)| *id == TRACK) {
                        let of = |wanted| {
                            let found = elements(track).find(|(id, _)| *id == wanted);
                            found.map(|(_, inside)| inside)
                        };
                        if of(TRACK_TYPE).map(number) == Some(SUBTITLES)
                            && let Some(n) = of(TRACK_NUMBER)
                        {
                            let worth = match of(CODEC).unwrap_or_default() {
                                b"S_TEXT/ASS" | b"S_TEXT/SSA" => 1,
                                codec if codec.starts_with(b"S_TEXT") => 2,
                                _ => 0,
                            };
                            places.tracks.insert(number(n), worth);
                        }
                    }
                }
                _ => {}
            }
        }
        (places.index > 0 && !places.tracks.is_empty()).then_some(places)
    }

    /// The starts of the richest subtitles, the texts before the pictures.
    fn lines(&self, index: &[u8]) -> Option<Vec<i64>> {
        let mut found: HashMap<u64, Vec<i64>> = HashMap::new();
        for (_, point) in elements(index).filter(|(id, _)| *id == CUE_POINT) {
            let time = elements(point).find(|(id, _)| *id == CUE_TIME);
            let time = time.map(|(_, time)| number(time)).unwrap_or_default();
            let ms = (time as f64 * self.scale as f64 / 1e6).round() as i64;
            for (_, place) in elements(point).filter(|(id, _)| *id == CUE_PLACE) {
                let track = elements(place).find(|(id, _)| *id == CUE_TRACK);
                let track = track.map(|(_, track)| number(track)).unwrap_or_default();
                if self.tracks.contains_key(&track) {
                    found.entry(track).or_default().push(ms);
                }
            }
        }
        let rich = found.into_iter().filter(|(_, lines)| lines.len() >= FEW);
        let (_, mut lines) = rich.max_by_key(|(track, lines)| (self.tracks[track], lines.len()))?;
        lines.sort_unstable();
        lines.dedup();
        Some(lines)
    }
}

// ---- finding the shift

/// What puts these lines at the time of the video. Each group of lines is looked for on its own, and
/// most of them must be found: a wrong time would be worse than nothing.
fn align(video: &[i64], ours: &[i64]) -> Option<Fix> {
    if video.len() < FEW || ours.len() < FEW {
        return None;
    }
    let mut best: Option<(u32, Fix)> = None;
    let groups = ours.len().div_ceil(GROUP / 2).saturating_sub(1).max(1);
    for speed in SPEEDS {
        let moved: Vec<i64> = ours.iter().map(|ms| (*ms as f64 * speed) as i64).collect();
        let mut same = 0;
        let mut shifts = Vec::with_capacity(groups);
        for n in 0..groups {
            let from = n * GROUP / 2;
            let group = &moved[from..(from + GROUP).min(moved.len())];
            if let Some((count, shift)) = common_shift(video, group) {
                same += count;
                shifts.push((group[group.len() / 2], shift));
            }
        }
        if shifts.len() * 5 >= groups * 3 && best.as_ref().is_none_or(|(most, _)| same > *most) {
            best = Some((same, Fix { speed, shifts }));
        }
        // Right as it is, as most of them are.
        if speed == 1. && best.is_some() {
            break;
        }
    }
    let (_, mut fix) = best?;
    // Alone against its two neighbours: found by chance.
    let shift = |n: usize| fix.shifts[n].1;
    let lost: Vec<usize> = (1..fix.shifts.len().saturating_sub(1))
        .filter(|n| {
            shift(n - 1).abs_diff(shift(n + 1)) < JUMP_MS
                && shift(*n).abs_diff(shift(n - 1)) > JUMP_MS
        })
        .collect();
    for n in lost.into_iter().rev() {
        fix.shifts.remove(n);
    }
    // The same everywhere: one exact value, and no line is longer than another.
    let middle = fix.middle();
    if fix
        .shifts
        .iter()
        .all(|(_, shift)| shift.abs_diff(middle) < NOTHING_MS as u64)
    {
        fix.shifts = vec![(0, middle)];
    }
    Some(fix)
}

/// The shift that makes the most lines start together, and how many. `None` when none stands out.
/// Two translations do not cut the sentences at the same places: a good third is a lot. Both lists
/// are sorted.
fn common_shift(video: &[i64], ours: &[i64]) -> Option<(u32, i64)> {
    let mut bins = vec![0_u32; (2 * FAR_MS / BIN_MS) as usize + 1];
    let pairs = |start: i64| {
        let first = video.partition_point(|v| *v < start - FAR_MS);
        let close = video[first..].iter().map(move |v| v - start);
        close.take_while(|apart| *apart <= FAR_MS)
    };
    for start in ours {
        for apart in pairs(*start) {
            bins[((apart + FAR_MS) / BIN_MS) as usize] += 1;
        }
    }
    // A real shift is spread over neighbours: they count together.
    let around = |n: usize| {
        bins[n.saturating_sub(1)..(n + 2).min(bins.len())]
            .iter()
            .sum()
    };
    // Of two that are as good, the smaller one.
    let zero = (FAR_MS / BIN_MS) as usize;
    let (peak, count): (usize, u32) = (0..bins.len())
        .map(|n| (n, around(n)))
        .max_by_key(|(n, count)| (*count, std::cmp::Reverse(n.abs_diff(zero))))?;
    let second = (0..bins.len()).filter(|n| n.abs_diff(peak) > 15);
    let second = second.map(around).max().unwrap_or_default();
    if (count as usize) * 100 < ours.len() * 36 || count * 2 < second * 3 {
        return None;
    }
    let middle = peak as i64 * BIN_MS - FAR_MS + BIN_MS / 2;
    let exact = ours.iter().flat_map(|start| pairs(*start));
    let mut exact: Vec<i64> = exact
        .filter(|apart| (apart - middle).abs() <= 200)
        .collect();
    exact.sort_unstable();
    Some((count, *exact.get(exact.len() / 2)?))
}

// ---- WebVTT

/// `01:02:03.456`, or `02:03.456`.
fn read_clock(text: &str) -> Option<i64> {
    let (clock, ms) = text.trim().split_once('.')?;
    let mut seconds = 0;
    for part in clock.split(':') {
        seconds = seconds * 60 + part.parse::<i64>().ok()?;
    }
    Some(seconds * 1000 + ms.get(..3)?.parse::<i64>().ok()?)
}

fn clock(ms: i64) -> String {
    let (hours, minutes, seconds) = (ms / 3_600_000, ms / 60_000 % 60, ms / 1000 % 60);
    format!("{hours:02}:{minutes:02}:{seconds:02}.{:03}", ms % 1000)
}

/// The two times of a line, and what follows them.
fn times(line: &str) -> Option<(i64, i64, &str)> {
    let (start, rest) = line.split_once("-->")?;
    let rest = rest.trim_start();
    let (end, place) = rest.split_at(rest.find(char::is_whitespace).unwrap_or(rest.len()));
    Some((read_clock(start)?, read_clock(end)?, place))
}

fn starts(vtt: &str) -> Vec<i64> {
    let times = vtt.lines().filter_map(times);
    let mut starts: Vec<i64> = times.map(|(start, ..)| start).collect();
    starts.sort_unstable();
    starts.dedup();
    starts
}

fn retime(vtt: &str, fix: &Fix) -> String {
    let mut moved = String::with_capacity(vtt.len());
    for line in vtt.lines() {
        match times(line) {
            Some((start, end, place)) => {
                let begins = fix.apply(start);
                // A line lasts as long as before.
                let [start, end] = [begins, begins + end - start].map(clock);
                moved += &format!("{start} --> {end}{place}");
            }
            None => moved += line,
        }
        moved.push('\n');
    }
    moved
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Lines at irregular moments, always the same ones.
    fn lines(count: usize) -> Vec<i64> {
        let mut seed = 7_u64;
        let mut at = 20_000;
        let next = |_| {
            seed = seed
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            at += 1_200 + (seed >> 40) as i64 % 6_000;
            at
        };
        (0..count).map(next).collect()
    }

    /// Another translation: some lines are missing, some are cut elsewhere, none is exact.
    fn translated(video: &[i64], speed: f64, offset: i64) -> Vec<i64> {
        let kept = video.iter().enumerate().filter(|(n, _)| n % 4 != 0);
        let mut ours: Vec<i64> = kept
            .map(|(n, ms)| {
                let cut = if n % 5 == 0 { 1_300 } else { 0 };
                let ms = ms + cut + (n as i64 * 37) % 90 - 45;
                ((ms - offset) as f64 / speed) as i64
            })
            .collect();
        ours.sort_unstable();
        ours
    }

    #[test]
    fn finds_the_shift_between_two_translations() {
        let video = lines(900);
        for (speed, offset) in [(1., 0), (1., 2_400), (1., -41_000), (25. / 23.976, 700)] {
            let ours = translated(&video, speed, offset);
            let fix = align(&video, &ours).unwrap();
            assert_eq!(fix.speed, speed);
            assert!((fix.middle() - offset).abs() < 60, "{fix:?} for {offset}");
        }
        let right = align(&video, &translated(&video, 1., 0)).unwrap();
        assert!(right.is_nothing());
    }

    #[test]
    fn follows_a_clock_that_drifts_and_a_scene_that_is_missing() {
        let video = lines(900);
        let ours = translated(&video, 1., 0);
        let off = |change: &dyn Fn(usize, i64) -> i64| {
            let changed: Vec<i64> = ours
                .iter()
                .enumerate()
                .map(|(n, ms)| change(n, *ms))
                .collect();
            let fix = align(&video, &changed).unwrap();
            let wrong = |(n, ms): &(usize, &i64)| (fix.apply(**ms) - ours[*n]).abs() > 250;
            changed.iter().enumerate().filter(wrong).count()
        };
        // One second and a half late at the end.
        assert_eq!(off(&|_, ms| ms + ms / 2_600), 0);
        // Forty-five seconds more after the middle. Only the lines around the cut can be wrong.
        let cut = off(&|n, ms| ms + if n > 330 { 45_000 } else { 0 });
        assert!(cut <= GROUP / 2, "{cut}");
    }

    #[test]
    fn another_video_gives_no_shift() {
        let video = lines(900);
        let mut other: Vec<i64> = lines(1800).split_off(900);
        let first = other[0] - 20_000;
        other.iter_mut().for_each(|ms| *ms -= first);
        assert_eq!(align(&video, &other), None);
        assert_eq!(align(&video[..20], &video[..20]), None, "too few");
    }

    #[test]
    fn moves_the_times_and_nothing_else() {
        let vtt = "WEBVTT\n\n1\n00:00:01.000 --> 00:00:02.500 line:0\nIt is 10:30 --> now\n\n\
                   01:00.000 --> 01:01.000\nBye\n";
        assert_eq!(starts(vtt), [1_000, 60_000]);
        let late = Fix {
            speed: 1.,
            shifts: vec![(0, -1_200)],
        };
        let moved = "WEBVTT\n\n1\n00:00:00.000 --> 00:00:01.500 line:0\nIt is 10:30 --> now\n\n\
                     00:00:58.800 --> 00:00:59.800\nBye\n";
        assert_eq!(retime(vtt, &late), moved);
    }

    fn made(id: u32, inside: &[u8]) -> Vec<u8> {
        let id = id.to_be_bytes();
        let mut all = id[id.iter().position(|b| *b != 0).unwrap()..].to_vec();
        all.extend((inside.len() as u32 | 0x1000_0000).to_be_bytes());
        all.extend(inside);
        all
    }

    #[test]
    fn reads_the_index_of_a_matroska_file() {
        let of = |id, n: u64| made(id, &n.to_be_bytes());
        let track = |n, kind, codec: &[u8]| {
            let inside = [
                of(TRACK_NUMBER, n),
                of(TRACK_TYPE, kind),
                made(CODEC, codec),
            ];
            made(TRACK, &inside.concat())
        };
        let tracks = [
            track(1, 1, b"V_MPEGH/ISO/HEVC"),
            track(2, SUBTITLES, b"S_HDMV/PGS"),
            track(3, SUBTITLES, b"S_TEXT/UTF8"),
        ];
        let tracks = made(TRACKS, &tracks.concat());
        let info = made(INFO, &of(SCALE, 1_000_000));
        let seek_of = |at| {
            let inside = [made(SEEK_ID, &CUES.to_be_bytes()), of(SEEK_POSITION, at)];
            made(SEEK_HEAD, &made(SEEK, &inside.concat()))
        };
        let at = seek_of(0).len() + info.len() + tracks.len();
        let head = [seek_of(at as u64), info, tracks].concat();
        let point = |ms, track| {
            let place = made(CUE_PLACE, &of(CUE_TRACK, track));
            made(CUE_POINT, &[of(CUE_TIME, ms), place].concat())
        };
        let points = (0..120_u64).map(|n| point(n * 1_000, if n < 80 { 2 } else { 3 }));
        let index: Vec<u8> = points.flatten().collect();
        let mut file = made(0x1A45_DFA3, b"matroska");
        file.extend(made(SEGMENT, &[head, made(CUES, &index)].concat()));

        let places = Places::read(&file[..file.len() - 900]).unwrap();
        let (id, long, before) = element(&file[places.index as usize..]).unwrap();
        assert_eq!((id, long as usize), (CUES, index.len()));
        let from = places.index as usize + before;
        let lines = places.lines(&file[from..]).unwrap();
        assert_eq!(lines.len(), 40, "the text, even if the pictures have more");
        assert_eq!(lines[0], 80_000);
        for broken in [&file[..3], &file[..40], b"\0\0\0\x18ftypmp42", b""] {
            assert!(Places::read(broken).is_none());
        }
    }
}
