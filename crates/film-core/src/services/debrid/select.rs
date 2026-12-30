// Porté de NuvioDesktop@56d73f7 : composeApp/src/commonMain/kotlin/com/nuvio/app/features/debrid/DebridFileSelectors.kt

use std::cmp::Reverse;

use regex::Regex;

/// One file of a torrent, as a debrid service lists it. Order matters: `file_idx` indexes the full list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DebridFile {
    pub id: String,   // the service's own file id
    pub path: String, // full path inside the torrent
    pub size: u64,
    pub playable: bool, // set by each provider: is_video_name(path) or a video/* mime type, and a usable link
}

/// What we are looking for.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Want {
    pub filenames: Vec<String>, // names given by the addon, best first
    pub season: Option<u32>,
    pub episode: Option<u32>,
    pub file_idx: Option<usize>,
}

const VIDEO_EXTENSIONS: [&str; 10] = [
    ".mp4", ".mkv", ".webm", ".avi", ".mov", ".m4v", ".ts", ".m2ts", ".wmv", ".flv",
];

pub fn select_file<'a>(files: &'a [DebridFile], want: &Want) -> Option<&'a DebridFile> {
    let playable: Vec<&DebridFile> = files.iter().filter(|f| f.playable).collect();
    if playable.is_empty() {
        return None;
    }

    let mut names: Vec<String> = Vec::new();
    for name in want.filenames.iter().map(|n| normalized_path(n)) {
        if !name.trim().is_empty() && !names.contains(&name) {
            names.push(name);
        }
    }
    for name in &names {
        let matches = matching_files(&playable, name);
        if !matches.is_empty() {
            return single(&matches);
        }
    }
    // Some addons send the release/folder name without an extension; try only after every strict match.
    for name in &names {
        let matches = matching_release_name(&playable, name);
        if !matches.is_empty() {
            return single(&matches);
        }
    }

    let wanted_episode = want.season.zip(want.episode);
    if let Some((season, episode)) = wanted_episode {
        let mut matches = matching_episode(&playable, season, episode);
        // Beyond Nuvio: multi-episode files, only when no file is named after the episode itself.
        if matches.is_empty() {
            matches = matching_multi_episode(&playable, season, episode);
        }
        if !matches.is_empty() {
            return single(&matches);
        }
    }

    // Beyond Nuvio: anime, whose files often carry a number without a season.
    if want.season.is_none()
        && let Some(episode) = want.episode
    {
        return single(&matching_number(&playable, episode));
    }

    if !names.is_empty() || wanted_episode.is_some() {
        return None;
    }

    if let Some(index) = want.file_idx {
        return files.get(index).filter(|f| f.playable);
    }

    // min_by_key on the reversed size keeps the first of equally large files.
    playable.into_iter().min_by_key(|f| Reverse(f.size))
}

/// `Title - 04 [1080p]`, `Title E04`, `Title Episode 4`, `[04]`, and also `S01E04`.
fn matching_number<'a>(files: &[&'a DebridFile], episode: u32) -> Vec<&'a DebridFile> {
    let pattern = format!(
        r"(?i)(?:\s-\s|\[|#|(?:^|[^a-z])(?:s\d+)?e(?:p(?:isode)?)?[ ._]?)0*{episode}(?:v\d+)?(?:[\s\]._)-]|$)"
    );
    let Ok(pattern) = Regex::new(&pattern) else {
        return Vec::new();
    };
    files
        .iter()
        .copied()
        .filter(|f| pattern.is_match(basename(&normalized_path(&f.path))))
        .collect()
}

pub fn is_video_name(path: &str) -> bool {
    stem_of_video(path).is_some()
}

fn stem_of_video(path: &str) -> Option<&str> {
    VIDEO_EXTENSIONS.iter().find_map(|extension| {
        let start = path.len().checked_sub(extension.len())?;
        let tail = path.as_bytes().get(start..)?;
        if tail.eq_ignore_ascii_case(extension.as_bytes()) {
            path.get(..start)
        } else {
            None
        }
    })
}

fn single<'a>(matches: &[&'a DebridFile]) -> Option<&'a DebridFile> {
    match matches {
        [only] => Some(only),
        _ => None,
    }
}

fn normalized_path(path: &str) -> String {
    let path = path.trim().replace('\\', "/");
    match path.strip_prefix('/') {
        Some(rest) => rest.to_string(),
        None => path,
    }
}

fn basename(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn normalize_ampersand(path: &str) -> String {
    path.replace(" & ", " and ")
}

fn same(a: &str, b: &str, ignore_case: bool) -> bool {
    if ignore_case {
        a.to_lowercase() == b.to_lowercase()
    } else {
        a == b
    }
}

/// Equal paths, or `name` is a multi-segment tail of `path`.
fn same_path(path: &str, name: &str, ignore_case: bool) -> bool {
    if same(path, name, ignore_case) {
        return true;
    }
    if !name.contains('/') {
        return false;
    }
    let tail = format!("/{name}");
    if ignore_case {
        path.to_lowercase().ends_with(&tail.to_lowercase())
    } else {
        path.ends_with(&tail)
    }
}

/// Files accepted by the first of the case-sensitive then case-insensitive passes that finds any.
fn by_case<'a>(
    files: &[&'a DebridFile],
    accepts: impl Fn(&str, bool) -> bool,
) -> Vec<&'a DebridFile> {
    for ignore_case in [false, true] {
        let matches: Vec<_> = files
            .iter()
            .copied()
            .filter(|f| accepts(&normalized_path(&f.path), ignore_case))
            .collect();
        if !matches.is_empty() {
            return matches;
        }
    }
    Vec::new()
}

fn matching_files<'a>(files: &[&'a DebridFile], name: &str) -> Vec<&'a DebridFile> {
    for ampersand in [false, true] {
        let form = |s: &str| {
            if ampersand {
                normalize_ampersand(s)
            } else {
                s.to_string()
            }
        };
        let name = form(name);
        let mut matches = by_case(files, |path, ic| same_path(&form(path), &name, ic));
        if matches.is_empty() {
            matches = by_case(files, |path, ic| {
                same(basename(&form(path)), basename(&name), ic)
            });
        }
        if !matches.is_empty() {
            return matches;
        }
    }
    Vec::new()
}

fn matching_release_name<'a>(files: &[&'a DebridFile], name: &str) -> Vec<&'a DebridFile> {
    for ampersand in [false, true] {
        let form = |s: &str| {
            if ampersand {
                normalize_ampersand(s)
            } else {
                s.to_string()
            }
        };
        let release = form(name);
        let matches = by_case(files, |path, ic| {
            let file = form(stem_of_video(path).unwrap_or(path));
            if release.contains('/') {
                same_path(&file, &release, ic)
            } else {
                same(basename(&file), &release, ic)
            }
        });
        if !matches.is_empty() {
            return matches;
        }
    }
    Vec::new()
}

/// Stands for the look-behind `(?<![a-z0-9])`, which the regex crate lacks.
fn starts_word(text: &str, at: usize) -> bool {
    let before = at.checked_sub(1).and_then(|i| text.as_bytes().get(i));
    !before.is_some_and(u8::is_ascii_alphanumeric)
}

fn matching_episode<'a>(
    files: &[&'a DebridFile],
    season: u32,
    episode: u32,
) -> Vec<&'a DebridFile> {
    let pattern = format!("(?i-u)(?:s0*{season}e0*{episode}|0*{season}x0*{episode})");
    let Ok(pattern) = Regex::new(&pattern) else {
        return Vec::new();
    };
    let contains = |name: &str| {
        let mut from = 0;
        while let Some(found) = pattern.find_at(name, from) {
            let after = name.as_bytes().get(found.end());
            if starts_word(name, found.start()) && !after.is_some_and(u8::is_ascii_digit) {
                return true;
            }
            // A match starts with an ASCII byte, so this stays on a char boundary.
            from = found.start() + 1;
        }
        false
    };
    files
        .iter()
        .copied()
        .filter(|f| contains(basename(&normalized_path(&f.path))))
        .collect()
}

fn matching_multi_episode<'a>(
    files: &[&'a DebridFile],
    season: u32,
    episode: u32,
) -> Vec<&'a DebridFile> {
    let head = Regex::new(&format!("(?i-u)s0*{season}e([0-9]+)"));
    let next = Regex::new("(?i-u)^(-?e|-)([0-9]+)");
    let (Ok(head), Ok(next)) = (head, next) else {
        return Vec::new();
    };
    let contains = |name: &str| {
        head.captures_iter(name).any(|found| {
            let (whole, [first]) = found.extract();
            let start = found.get_match().start();
            let Ok(mut last) = first.parse::<u32>() else {
                return false;
            };
            if !starts_word(name, start) {
                return false;
            }
            let mut rest = name.get(start + whole.len()..).unwrap_or_default();
            while let Some(more) = next.captures(rest) {
                let (chunk, [separator, digits]) = more.extract();
                let after = rest.get(chunk.len()..).unwrap_or_default();
                // A bare "-1080p" or "-720" is a resolution, not an episode.
                let resolution = separator == "-"
                    && (digits.len() > first.len().max(2)
                        || after.starts_with(|c: char| {
                            c.is_ascii_alphabetic() && c != 'e' && c != 'E'
                        }));
                let Ok(number) = digits.parse::<u32>() else {
                    break;
                };
                if resolution {
                    break;
                }
                let range = separator.starts_with('-') && (last..=number).contains(&episode);
                if number == episode || range {
                    return true;
                }
                last = number;
                rest = after;
            }
            false
        })
    };
    files
        .iter()
        .copied()
        .filter(|f| contains(basename(&normalized_path(&f.path))))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(id: u32, path: &str, size: u64) -> DebridFile {
        DebridFile {
            id: id.to_string(),
            path: path.to_string(),
            size,
            playable: is_video_name(path),
        }
    }

    /// A file whose mime type is video/*, whatever its name says.
    fn video_mime(id: u32, path: &str, size: u64) -> DebridFile {
        DebridFile {
            playable: true,
            ..file(id, path, size)
        }
    }

    fn want() -> Want {
        Want::default()
    }

    fn named(names: &[&str]) -> Want {
        Want {
            filenames: names.iter().map(|n| n.to_string()).collect(),
            ..want()
        }
    }

    fn index(file_idx: usize) -> Want {
        Want {
            file_idx: Some(file_idx),
            ..want()
        }
    }

    fn episode(season: u32, episode: u32) -> Want {
        Want {
            season: Some(season),
            episode: Some(episode),
            ..want()
        }
    }

    fn id(files: &[DebridFile], want: &Want) -> Option<u32> {
        select_file(files, want).and_then(|f| f.id.parse().ok())
    }

    #[test]
    fn torbox_selector_does_not_treat_torrent_index_as_provider_file_id() {
        let files = [file(1, "small.mkv", 1), file(8, "target.mkv", 2)];
        assert_eq!(id(&files, &index(8)), None);
    }

    #[test]
    fn torbox_selector_prefers_filename_match_before_provider_file_id() {
        let files = [
            file(0, "Request High Bitrate Stuff in Here.txt", 1),
            file(
                85,
                "The Office US S01-S09/The.Office.US.S01E01.Pilot.1080p.BluRay.Remux.mkv",
                5_303_936_915,
            ),
            file(
                1,
                "The Office US S01-S09/The.Office.US.S08E13.Jury.Duty.1080p.BluRay.Remux.mkv",
                5_859_312_140,
            ),
        ];
        let wanted = Want {
            file_idx: Some(1),
            filenames: vec!["The.Office.US.S01E01.Pilot.1080p.BluRay.Remux.mkv".to_string()],
            ..episode(1, 1)
        };
        assert_eq!(id(&files, &wanted), Some(85));
    }

    #[test]
    fn torbox_selector_treats_file_idx_as_source_list_index_before_provider_file_id() {
        let files = [
            file(0, "Request High Bitrate Stuff in Here.txt", 1),
            file(85, "Show.S01E01.mkv", 500),
            file(1, "Show.S08E13.mkv", 900),
        ];
        assert_eq!(id(&files, &index(1)), Some(85));
    }

    #[test]
    fn torbox_selector_uses_episode_pattern_before_broad_title() {
        let files = [
            file(1, "The.Office.US.S08E13.Jury.Duty.mkv", 900),
            file(85, "The.Office.US.S01E01.Pilot.mkv", 500),
        ];
        assert_eq!(id(&files, &episode(1, 1)), Some(85));
    }

    #[test]
    fn torbox_selector_falls_back_to_largest_playable_video() {
        let files = [
            file(1, "sample.txt", 999),
            file(2, "episode.mkv", 200),
            file(3, "episode-1080p.mp4", 500),
        ];
        assert_eq!(id(&files, &want()), Some(3));
    }

    #[test]
    fn torbox_selector_does_not_shift_an_out_of_range_index() {
        let files = [file(5, "first.mkv", 100), file(9, "second.mkv", 200)];
        assert_eq!(id(&files, &index(2)), None);
        assert_eq!(id(&files, &index(usize::MAX)), None);
        assert_eq!(id(&files, &index(0)), Some(5));
    }

    #[test]
    fn explicit_filename_takes_priority_over_raw_filename_and_episode() {
        let files = [
            file(4, "Show.S01E01.mkv", 200),
            file(8, "Show.S01E02.mkv", 100),
        ];
        let wanted = Want {
            filenames: named(&["Show.S01E02.mkv", "Show.S01E01.mkv"]).filenames,
            ..episode(1, 1)
        };
        assert_eq!(id(&files, &wanted), Some(8));
        assert_eq!(id(&files, &named(&["Show.S01E01.mkv"])), Some(4));
    }

    #[test]
    fn filename_matching_preserves_unicode_punctuation_and_extension() {
        let files = [
            file(1, "作品一.mkv", 300),
            file(2, "作品二.mp4", 200),
            file(3, "作品二.mkv", 100),
            file(4, "Show.S01E02.mkv", 400),
            file(5, "Show-S01E02.mkv", 100),
        ];
        assert_eq!(id(&files, &named(&["作品二.mkv"])), Some(3));
        assert_eq!(id(&files, &named(&["Show-S01E02.mkv"])), Some(5));
    }

    #[test]
    fn torbox_selector_matches_ampersand_filename_hint_to_and_in_provider_filename() {
        let files = [file(
            0,
            "Madhurame Jeevitham (2026) 1080p - (DD+5.1 - 640Kbps and AAC 2.0) - ESub.mkv",
            2_044_866_613,
        )];
        let wanted = Want {
            file_idx: Some(0),
            ..named(&["Madhurame Jeevitham (2026) 1080p - (DD+5.1 - 640Kbps & AAC 2.0) - ESub.mkv"])
        };
        assert_eq!(id(&files, &wanted), Some(0));
    }

    #[test]
    fn exact_path_distinguishes_repeated_basenames_and_handles_windows_separators() {
        let files = [
            file(1, "Show/Season 1/Episode 02.mkv", 200),
            file(2, "Show/Season 2/Episode 02.mkv", 100),
        ];
        assert_eq!(id(&files, &named(&["Season 2\\Episode 02.mkv"])), Some(2));
        let wanted = Want {
            file_idx: Some(0),
            ..named(&["Episode 02.mkv"])
        };
        assert_eq!(id(&files, &wanted), None);
    }

    #[test]
    fn exact_filename_case_wins_before_case_insensitive_fallback() {
        let files = [
            file(1, "Season 4/Attack on Titan - 02.mkv", 200),
            file(2, "Season 1/Attack On Titan - 02.mkv", 100),
        ];
        assert_eq!(id(&files, &named(&["Attack On Titan - 02.mkv"])), Some(2));
        let shouted = named(&["ATTACK ON TITAN - 02.MKV"]);
        assert_eq!(id(&files, &shouted), None);
        assert_eq!(id(&files[1..], &shouted), Some(2));
    }

    #[test]
    fn episode_fallback_respects_number_boundaries_and_ignores_parent_folder() {
        let files = [
            file(1, "Show.S01E02/Show.S01E20.mkv", 900),
            file(2, "Show.1x20.mkv", 800),
            file(3, "Show.1x02.mkv", 100),
        ];
        assert_eq!(id(&files, &episode(1, 2)), Some(3));
        let wanted = Want {
            file_idx: Some(0),
            ..episode(1, 2)
        };
        assert_eq!(id(&files[..2], &wanted), None);
    }

    #[test]
    fn missing_or_ambiguous_episodes_do_not_fall_back_to_another_file() {
        let files = [
            file(1, "Show.S01E01.mkv", 900),
            file(2, "Show.S01E02.720p.mkv", 200),
            file(3, "Show.S01E02.1080p.mkv", 400),
        ];
        assert_eq!(id(&files, &episode(1, 3)), None);
        assert_eq!(id(&files, &episode(1, 2)), None);
        let wanted = Want {
            file_idx: Some(0),
            ..named(&["missing.mkv"])
        };
        assert_eq!(id(&files, &wanted), None);
    }

    #[test]
    fn real_debrid_selector_matches_episode_pattern_before_largest_file() {
        let files = [
            file(1, "/Show.S01E01.mkv", 1_000),
            file(2, "/Show.S01E02.mkv", 2_000),
        ];
        assert_eq!(id(&files, &episode(1, 1)), Some(1));
    }

    #[test]
    fn premiumize_direct_download_selector_ignores_non_video_and_matches_episode() {
        let files = [
            file(1, "Show/Readme.txt", 9_000),
            file(2, "Show/Show.S01E02.mkv", 2_000),
            file(3, "Show/Show.S01E01.mkv", 1_000),
        ];
        assert_eq!(id(&files, &episode(1, 1)), Some(3));
    }

    #[test]
    fn premiumize_direct_download_selector_falls_back_to_largest_playable_file() {
        let without_link = DebridFile {
            playable: false,
            ..file(3, "large-without-link.mkv", 9_000)
        };
        let files = [
            file(1, "small.mp4", 1_000),
            file(2, "large.mkv", 3_000),
            without_link,
        ];
        assert_eq!(id(&files, &want()), Some(2));
    }

    #[test]
    fn folder_name_hint_without_extension_selects_nested_video() {
        let release = "Movie 2026 4K 2160p WEB DL DUAL DDP5.1 H 265-GRP";
        let files = [video_mime(0, &format!("{release}/{release}.mkv"), 19_000)];
        assert_eq!(id(&files, &named(&[release])), Some(0));
    }

    #[test]
    fn extensionless_release_hint_picks_main_video_over_sample() {
        let release = "Movie.2026.2160p.WEB-DL.DDP5.1.H.265-GRP";
        let files = [
            file(0, &format!("{release}/Sample/{release}.sample.mkv"), 50),
            file(1, &format!("{release}/{release}.mkv"), 19_000),
        ];
        assert_eq!(id(&files, &named(&[release])), Some(1));
    }

    #[test]
    fn missed_hint_does_not_fall_back_to_a_lone_playable_sample() {
        let files = [
            file(0, "Movie.2026/Movie.2026.rar", 19_000),
            file(1, "Movie.2026/Sample/Movie.2026.sample.mkv", 50),
        ];
        assert_eq!(id(&files, &named(&["Movie.2026.mkv"])), None);
    }

    #[test]
    fn missed_hint_does_not_select_another_episode_when_season_is_unknown() {
        let files = [file(0, "Show.S01E04.mkv", 900)];
        let wanted = Want {
            episode: Some(5),
            ..named(&["Show.S01E05.mkv"])
        };
        assert_eq!(id(&files, &wanted), None);
    }

    #[test]
    fn strict_match_on_any_hint_wins_over_extensionless_match() {
        let files = [
            file(0, "Rel/Rel.mkv", 900),
            file(1, "Rel/Sample/Rel.mkv", 50),
        ];
        assert_eq!(id(&files, &named(&["Rel", "Rel/Rel.mkv"])), Some(0));
    }

    #[test]
    fn extensionless_hint_with_folder_matches_only_that_folder() {
        let files = [
            file(1, "Show/Season 1/Episode 02.mkv", 900),
            file(2, "Show/Season 2/Episode 02.mkv", 900),
        ];
        assert_eq!(id(&files, &named(&["Season 2/Episode 02"])), Some(2));
    }

    #[test]
    fn extensionless_hint_matches_ampersand_renamed_file() {
        let files = [file(
            0,
            "Tom and Jerry 2021 1080p/Tom and Jerry 2021 1080p.mkv",
            900,
        )];
        assert_eq!(id(&files, &named(&["Tom & Jerry 2021 1080p"])), Some(0));
    }

    #[test]
    fn release_hint_ending_in_a_video_like_token_still_matches() {
        let release = "Movie.2026.720p.HD.TS";
        let files = [file(0, &format!("{release}/{release}.mkv"), 900)];
        assert_eq!(id(&files, &named(&[release])), Some(0));
    }

    #[test]
    fn extensionless_hint_ignores_unknown_suffixes_on_extensionless_files() {
        let files = [
            video_mime(0, "Movie.2026.1080p.Sample", 50),
            file(1, "Pack/Movie.2026.1080p.mkv", 900),
        ];
        assert_eq!(id(&files, &named(&["Movie.2026.1080p"])), Some(1));
    }

    #[test]
    fn recorded_releases_select_the_requested_file_across_providers_and_file_orders() {
        // (season, episode, file_idx, filename, expected id, files)
        type Release = (u32, u32, usize, &'static str, u32, [DebridFile; 2]);
        let releases: [Release; 6] = [
            (
                1,
                2,
                5,
                "The.Office.S01E02.720p.BluRay.x264.DUAL-WWW.BLUDV.TV.mkv",
                3,
                [
                    file(
                        11,
                        "Vida de Escritório (The Office) 2005 - 1ª Temporada Completa Acesse o ORIGINAL WWW.BLUDV.TV/BLUDV.TV.mp4",
                        53346313,
                    ),
                    file(
                        3,
                        "Vida de Escritório (The Office) 2005 - 1ª Temporada Completa Acesse o ORIGINAL WWW.BLUDV.TV/The.Office.S01E02.720p.BluRay.x264.DUAL-WWW.BLUDV.TV.mkv",
                        567375172,
                    ),
                ],
            ),
            (
                1,
                2,
                246,
                "Breaking Bad (2008) - S01E02 - Cat's in the Bag... (1080p BluRay x265 Silence).mkv",
                3,
                [
                    file(
                        78,
                        "Breaking Bad (2008) Season 1-5 S01-S05 (1080p BluRay x265 HEVC 10bit AAC 5.1 Silence)/Featurettes/Season 5/Featurettes 5.1/Deleted Scenes/1.mkv",
                        12515022,
                    ),
                    file(
                        3,
                        "Breaking Bad (2008) Season 1-5 S01-S05 (1080p BluRay x265 HEVC 10bit AAC 5.1 Silence)/Season 1/Breaking Bad (2008) - S01E02 - Cat's in the Bag... (1080p BluRay x265 Silence).mkv",
                        2185130378,
                    ),
                ],
            ),
            (
                1,
                2,
                6,
                "Game.Of.Thrones.S01E02.BluRay.720p.DUAL.WWW.COMANDOTORRENTS.COM.mkv",
                42,
                [
                    file(
                        5,
                        "[ACESSE COMANDOTORRENTS.COM] Game of Thrones 1ª a 7ª Temporada Completa [720p] [BluRay] [DUAL]/[COMANDOTORRENTS.COM] Game of Thrones 7ª Temporada Completa 2017 [1080p] [DUAL]/COMANDOTORRENTS.COM.mp4",
                        7767348,
                    ),
                    file(
                        42,
                        "[ACESSE COMANDOTORRENTS.COM] Game of Thrones 1ª a 7ª Temporada Completa [720p] [BluRay] [DUAL]/[COMANDOTORRENTS.COM] Game of Thrones 1ª Temporada Completa 2011 [720p] [DUAL]/Game.Of.Thrones.S01E02.BluRay.720p.DUAL.WWW.COMANDOTORRENTS.COM.mkv",
                        786979890,
                    ),
                ],
            ),
            (
                1,
                2,
                3,
                "[TatakaeFuniSubs] Attack on Titan - S01E02 (BD 1080p AV1) [Dual Audio] [7B6EA33D].mkv",
                15,
                [
                    file(
                        2,
                        "Attack on Titan S01-04 (BD 1080p) [Dual Audio] [TatakaeFuniSubs]/Season 1/[TatakaeFuniSubs] Attack on Titan - S01E14 (BD 1080p AV1) [Dual Audio] [6981699D].mkv",
                        356036376,
                    ),
                    file(
                        15,
                        "Attack on Titan S01-04 (BD 1080p) [Dual Audio] [TatakaeFuniSubs]/Season 1/[TatakaeFuniSubs] Attack on Titan - S01E02 (BD 1080p AV1) [Dual Audio] [7B6EA33D].mkv",
                        521477716,
                    ),
                ],
            ),
            (
                2,
                3,
                24,
                "Stranger.Things.S02E03.720p.WEB-DL.6CH.x264.DUAL-WWW.BLUDV.COM.mkv",
                6,
                [
                    file(
                        2,
                        "Stranger Things 2017 - 2ª Temporada Completa [WEB-DL] WWW.BLUDV.COM/BLUDV.mp4",
                        33957794,
                    ),
                    file(
                        6,
                        "Stranger Things 2017 - 2ª Temporada Completa [WEB-DL] WWW.BLUDV.COM/Stranger.Things.S02E03.720p.WEB-DL.6CH.x264.DUAL-WWW.BLUDV.COM.mkv",
                        922263595,
                    ),
                ],
            ),
            (
                1,
                2,
                1,
                "Sentenced to Be a Hero - S01E02 (BD 1080p x265 Opus) [Dual Audio] [PMR].mkv",
                4,
                [
                    file(
                        3,
                        "Sentenced to Be a Hero S01 (BD 1080p x265 Opus) [Dual Audio] [PMR]/Sentenced to Be a Hero - S01E01 (BD 1080p x265 Opus) [Dual Audio] [PMR].mkv",
                        12359794201,
                    ),
                    file(
                        4,
                        "Sentenced to Be a Hero S01 (BD 1080p x265 Opus) [Dual Audio] [PMR]/Sentenced to Be a Hero - S01E02 (BD 1080p x265 Opus) [Dual Audio] [PMR].mkv",
                        4817912734,
                    ),
                ],
            ),
        ];
        for (season, number, file_idx, filename, expected, mut files) in releases {
            let wanted = Want {
                filenames: vec![filename.to_string()],
                file_idx: Some(file_idx),
                ..episode(season, number)
            };
            for _ in 0..2 {
                assert_eq!(id(&files, &wanted), Some(expected), "{filename}");
                files.reverse();
            }
        }
    }

    #[test]
    fn multi_episode_files_contain_their_later_episodes() {
        for name in [
            "Show.S01E01E02.mkv",
            "Show.S01E01-E02.mkv",
            "Show.S01E01-02.mkv",
            "show.s01e01-02.1080p.mkv",
        ] {
            let files = [file(1, name, 900), file(2, "Show.S01E03.mkv", 100)];
            assert_eq!(id(&files, &episode(1, 2)), Some(1), "{name}");
        }
    }

    #[test]
    fn dash_means_a_range_and_e_means_a_list() {
        let range = [file(1, "Show.S01E01-E03.mkv", 900)];
        assert_eq!(id(&range, &episode(1, 2)), Some(1));
        assert_eq!(id(&range, &episode(1, 4)), None);
        let list = [file(1, "Show.S01E01E03.mkv", 900)];
        assert_eq!(id(&list, &episode(1, 3)), Some(1));
        assert_eq!(id(&list, &episode(1, 2)), None);
    }

    #[test]
    fn resolutions_after_a_dash_are_not_episodes() {
        for name in [
            "Show.S01E01-1080p.mkv",
            "Show.S01E01-720p.mkv",
            "Show.S01E01-480.mkv",
            "Show.S01E01-4K.mkv",
            "xS01E01E02.mkv",
            "Show.S11E01E02.mkv",
        ] {
            let files = [file(1, name, 900)];
            assert_eq!(id(&files, &episode(1, 2)), None, "{name}");
        }
    }

    #[test]
    fn single_episode_file_wins_over_multi_episode_file_and_two_multi_are_ambiguous() {
        let files = [
            file(1, "Show.S01E01E02.mkv", 900),
            file(2, "Show.S01E02.mkv", 100),
        ];
        assert_eq!(id(&files, &episode(1, 2)), Some(2));
        let files = [
            file(1, "Show.S01E01E02.mkv", 900),
            file(2, "Show.S01E02E03.mkv", 100),
            file(3, "Show.S01E01-02.mkv", 100),
        ];
        assert_eq!(id(&files[..1], &episode(1, 2)), Some(1));
        assert_eq!(
            id(&[files[0].clone(), files[2].clone()], &episode(1, 2)),
            None
        );
    }

    #[test]
    fn first_of_equally_large_files_wins() {
        let files = [file(1, "a.mkv", 5), file(2, "b.mkv", 5)];
        assert_eq!(id(&files, &want()), Some(1));
    }

    #[test]
    fn video_names_and_hostile_paths() {
        assert!(is_video_name("A.MKV"));
        assert!(is_video_name("é.m2ts"));
        assert!(!is_video_name("é"));
        assert!(!is_video_name("a.m\u{212A}v"));
        let files = [video_mime(1, "é/ſ01é02 😀", 1)];
        assert_eq!(id(&files, &episode(1, 2)), None);
        assert_eq!(id(&files, &named(&["É/ſ01É02 😀"])), Some(1));
    }
}
