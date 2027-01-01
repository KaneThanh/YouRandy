use std::cmp::Reverse;
use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::Value;
use unicode_normalization::{char::is_combining_mark, UnicodeNormalization};

use crate::catalog::{Track, VideoId};
use crate::source::{Source, SourceError};

const MAX_CANDIDATES: usize = 5;
// Each of these rows needs its own metadata lookup.
const MAX_MUSIC_CANDIDATES: usize = 3;

#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Candidate {
    pub video_id: VideoId,
    pub title: String,
    pub artists: Vec<String>,
    pub channel: Option<String>,
    pub duration_ms: Option<u64>,
    pub official: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum MatchDecision {
    Accepted(VideoId),
    NeedsReview(Vec<Candidate>),
}

pub fn choose_recording(track: &Track, candidates: &[Candidate]) -> MatchDecision {
    let artists = track_artists(track);
    let reference = parse_title(split_composer(&track.title, track).1, &artists);
    let mut choices: Vec<_> = candidates
        .iter()
        .map(|candidate| {
            (
                recording_evidence(track, &reference, &artists, candidate),
                candidate,
            )
        })
        .collect();

    // Keep the strongest observation of each video and make review independent
    // of the extractor's result order.
    choices.sort_by(|(left_support, left), (right_support, right)| {
        left.video_id
            .0
            .cmp(&right.video_id.0)
            .then_with(|| right_support.cmp(left_support))
            .then_with(|| right.official.cmp(&left.official))
            .then_with(|| right.artists.len().cmp(&left.artists.len()))
            .then_with(|| left.title.cmp(&right.title))
            .then_with(|| left.artists.cmp(&right.artists))
            .then_with(|| left.channel.cmp(&right.channel))
            .then_with(|| right.duration_ms.cmp(&left.duration_ms))
    });
    choices.dedup_by(|(_, left), (_, right)| left.video_id == right.video_id);

    // Equal scores keep the first entry in video ID order.
    if let Some((_, video)) = choices
        .iter()
        .filter_map(|(score, row)| score.filter(|s| s.points >= 75).map(|s| (s, row)))
        .min_by_key(|(score, _)| Reverse(*score))
    {
        return MatchDecision::Accepted(video.video_id.clone());
    }
    MatchDecision::NeedsReview(
        choices
            .into_iter()
            .map(|(_, candidate)| candidate.clone())
            .collect(),
    )
}

#[derive(Clone, Copy, Eq, PartialEq, Ord, PartialOrd)]
struct Score {
    points: u8,
    official: bool,
    proximity: Option<Reverse<u64>>,
    artist_channel: bool,
}

fn without_accents(value: &str) -> String {
    value
        .nfd()
        .filter(|c| !is_combining_mark(*c))
        .map(|c| if c == 'đ' { 'd' } else { c })
        .collect()
}

fn recording_evidence(
    track: &Track,
    reference: &RecordingTitle,
    artists: &BTreeSet<String>,
    candidate: &Candidate,
) -> Option<Score> {
    let (composer, name) = split_composer(&candidate.title, track);
    let mut title = parse_title(name, artists);
    if reference.base.is_empty() || artists.is_empty() {
        return None;
    }
    let same_core = title.project_base.as_ref() == Some(&reference.base)
        || reference.project_base.as_ref() == Some(&title.base);
    let name_points = if title.base == reference.base {
        35
    } else if candidate.official
        && (same_core || without_accents(&title.base) == without_accents(&reference.base))
    {
        30
    } else if same_core {
        25
    } else {
        return None;
    };

    // Extra names in an official release's metadata can be writers or producers.
    let extra_in_title = !title.artists.is_subset(artists);
    for artist in &candidate.artists {
        title.artists.extend(split_credits(artist, artists));
    }
    // Every performance of a work credits its composer.
    if let Some(composer) = composer.filter(|_| artists.len() > 1) {
        if title.artists.intersection(artists).eq([&composer]) {
            return None;
        }
    }
    let artist_points = if &title.artists == artists {
        30
    } else if candidate.official && !extra_in_title && title.artists.is_superset(artists) {
        25
    } else if !title.artists.is_disjoint(artists) {
        20
    } else {
        return None;
    };

    let delta = track
        .duration_ms
        .zip(candidate.duration_ms)
        .map(|(a, b)| a.abs_diff(b));
    let duration_points = match delta {
        Some(0..=5_000) => 20,
        Some(5_001..=15_000) => 15,
        Some(15_001..=30_000) => 10,
        _ => 5,
    };
    // Two ordinary releases both have an empty set of edition labels.
    let edition_points = if reference.editions == title.editions {
        15
    } else {
        0
    };
    Some(Score {
        points: name_points + artist_points + duration_points + edition_points,
        official: candidate.official,
        proximity: delta.map(Reverse),
        artist_channel: candidate
            .channel
            .as_deref()
            .is_some_and(|channel| channel_credits(channel, artists).is_some()),
    })
}

#[derive(Default)]
struct RecordingTitle {
    base: String,
    project_base: Option<String>,
    editions: BTreeSet<String>,
    artists: BTreeSet<String>,
}

fn track_artists(track: &Track) -> BTreeSet<String> {
    track
        .artists
        .iter()
        .map(|artist| artist_key(artist))
        .filter(|artist| !artist.is_empty())
        .collect()
}

/// Splits "Sibelius: Violin Concerto" when the track credits Sibelius, by surname or full name.
fn split_composer<'a>(title: &'a str, track: &Track) -> (Option<String>, &'a str) {
    let Some((prefix, work)) = title.split_once(": ") else {
        return (None, title);
    };
    let prefix = normalized(prefix);
    let composer = track.artists.iter().find(|artist| {
        let artist = normalized(artist);
        !prefix.is_empty() && (artist == prefix || artist.ends_with(&format!(" {prefix}")))
    });
    match composer {
        Some(composer) => (Some(artist_key(composer)), work),
        None => (None, title),
    }
}

fn parse_title(title: &str, artists: &BTreeSet<String>) -> RecordingTitle {
    let title = title
        .nfkc()
        .collect::<String>()
        .replace(['–', '—', '−'], "-");
    let mut result = RecordingTitle::default();
    let title = title.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut rest = title.as_str();
    loop {
        rest = rest.trim_matches(|c: char| {
            c.is_whitespace() || matches!(c, '🎵' | '🎶' | '🎧' | '♫' | '♪' | '\u{fe0f}')
        });
        if rest
            .get(..4)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("[mv]"))
        {
            rest = &rest[4..];
            continue;
        }

        if let Some((prefix, tail)) = rest.split_once(" - ").or_else(|| rest.split_once(" | ")) {
            // A bracketed credit can belong to the song before an edition suffix.
            let credit = if prefix.contains(['(', '[']) {
                known_credits(prefix, artists)
            } else {
                matching_credits(prefix, artists)
            };
            if let Some(credit) = credit {
                result.artists.extend(credit);
                rest = tail;
                continue;
            }
        }

        if let Some((base, credit)) =
            rest.match_indices(char::is_whitespace)
                .find_map(|(index, _)| {
                    let (marker, credit) =
                        rest[index..].trim_start().split_once(char::is_whitespace)?;
                    if matches!(normalized(marker).as_str(), "feat" | "featuring" | "ft") {
                        if !credit.contains(['(', '[', ')', ']']) {
                            return Some((&rest[..index], split_credits(credit, artists)));
                        }
                    }
                    None
                })
        {
            result.artists.extend(credit);
            rest = base.trim_end_matches(" -");
            continue;
        }

        let Some((head, suffix)) = suffix_group(rest) else {
            break;
        };
        let words = normalized(suffix);
        let mut tokens = words.split_whitespace();
        match tokens.next() {
            Some("feat" | "featuring" | "ft" | "with") => {
                if words.starts_with("with ") && !rest.ends_with([')', ']']) {
                    break;
                }
                let credit = suffix
                    .trim_start()
                    .split_once(|c: char| c == '.' || c.is_whitespace())
                    .map(|(_, credit)| split_credits(credit, artists));
                let Some(credit) = credit else { break };
                result.artists.extend(credit);
            }
            _ if matches!(
                words.as_str(),
                "official audio"
                    | "audio"
                    | "hd"
                    | "hq"
                    | "official audio hd"
                    | "official music hq sound"
                    | "official video"
                    | "official lyrics"
                    | "mv"
                    | "official music video"
                    | "music video"
                    | "lyric video"
                    | "lyrics"
                    | "official lyric video"
                    | "official visualizer"
                    | "visualizer"
                    | "studio version"
                    | "studio"
                    | "original version"
            ) => {}
            _ if words.split_whitespace().any(|word| {
                matches!(
                    word,
                    "live"
                        | "remix"
                        | "cover"
                        | "acoustic"
                        | "remaster"
                        | "remastered"
                        | "instrumental"
                        | "karaoke"
                        | "edit"
                        | "demo"
                        | "nightcore"
                        | "sped"
                        | "slowed"
                        | "loop"
                        | "extended"
                        | "mix"
                        | "reverb"
                )
            }) =>
            {
                let edition = words
                    .split_whitespace()
                    .filter(|word| !matches!(*word, "version" | "edition"))
                    .collect::<Vec<_>>()
                    .join(" ");
                if let Some(remixer) = edition.strip_suffix(" remix") {
                    if let Some(credits) = matching_credits(remixer, artists) {
                        result.artists.extend(credits);
                    }
                }
                let edition = match edition.as_str() {
                    "vocal edit radio edit" | "radio edit vocal edit" => "radio edit".to_owned(),
                    _ => edition,
                };
                result.editions.insert(edition);
            }
            _ => {
                if let Some(credits) = matching_credits(suffix, artists) {
                    result.artists.extend(credits);
                    rest = head.trim_end();
                    continue;
                }
                if is_project_label(&words) {
                    result.project_base = Some(normalized(head));
                    if let Some((song, artist)) = head.rsplit_once(" - ") {
                        if let Some(credits) = known_credits(artist, artists) {
                            result.artists.extend(credits);
                            result.project_base = Some(normalized(song));
                        }
                    }
                }
                break;
            }
        }
        rest = head.trim_end();
    }

    result.base = normalized(rest);
    result
}

fn is_project_label(words: &str) -> bool {
    let mut tokens = words.split_whitespace();
    let context = tokens.clone().any(|t| {
        matches!(
            t,
            "ost"
                | "soundtrack"
                | "anniversary"
                | "theme"
                | "company"
                | "game"
                | "anime"
                | "film"
                | "movie"
                | "project"
        )
    });
    (context
        || words.starts_with("studio recording from ")
        || words.starts_with("from the motion picture "))
        && !tokens.any(|t| {
            matches!(
                t,
                "version"
                    | "edition"
                    | "piano"
                    | "cut"
                    | "arrangement"
                    | "unplugged"
                    | "mashup"
                    | "hour"
                    | "alternate"
                    | "alternative"
                    | "vocals"
            )
        })
}

fn suffix_group(value: &str) -> Option<(&str, &str)> {
    for (open, close) in [('(', ')'), ('[', ']')] {
        if let Some(without_close) = value.strip_suffix(close) {
            if let Some((head, suffix)) = without_close.rsplit_once(open) {
                return Some((head, suffix));
            }
        }
    }
    value
        .rsplit_once(" - ")
        .or_else(|| value.rsplit_once(" | "))
}

fn artist_key(name: &str) -> String {
    without_accents(&normalized(name)).replace([' ', 'λ'], "")
}

/// The key of a name, in the order the track uses: "Hasegawa Tomoki" can be "Tomoki Hasegawa".
fn credit_key(name: &str, artists: &BTreeSet<String>) -> String {
    let key = artist_key(name);
    if !artists.contains(&key) {
        if let [first, last] = normalized(name).split(' ').collect::<Vec<_>>()[..] {
            let swapped = artist_key(&format!("{last}{first}"));
            if artists.contains(&swapped) {
                return swapped;
            }
        }
    }
    key
}

fn channel_credits(channel: &str, artists: &BTreeSet<String>) -> Option<Vec<String>> {
    if let Some(names) = known_credits(channel, artists) {
        return Some(names);
    }
    let key = artist_key(channel);
    for suffix in ["videos", "vevo", "official", "music", "topic"] {
        if let Some(name) = key.strip_suffix(suffix) {
            if artists.contains(name) {
                return Some(vec![name.to_owned()]);
            }
        }
    }
    None
}

fn known_credits(value: &str, artists: &BTreeSet<String>) -> Option<Vec<String>> {
    let names = split_credits(value, artists);
    (!names.is_empty() && names.iter().all(|name| artists.contains(name))).then_some(names)
}

fn matching_credits(value: &str, artists: &BTreeSet<String>) -> Option<Vec<String>> {
    let names = split_credits(value, artists);
    names
        .iter()
        .any(|name| artists.contains(name))
        .then_some(names)
}

fn split_credits(value: &str, artists: &BTreeSet<String>) -> Vec<String> {
    let whole = credit_key(value, artists);
    if artists.contains(&whole) {
        return vec![whole];
    }
    let lowercase = value.to_lowercase();
    lowercase
        .split([',', '&', '/', '+', '·', '×'])
        .flat_map(|word| word.split(" x "))
        .flat_map(|word| word.split(" vs. "))
        .flat_map(|word| word.split(" vs "))
        .flat_map(|word| word.split(" featuring "))
        .flat_map(|word| word.split(" feat "))
        .flat_map(|word| word.split(" ft "))
        .flat_map(|word| word.split(" feat. "))
        .flat_map(|word| word.split(" ft. "))
        .map(|word| credit_key(word, artists))
        .filter(|word| !word.is_empty())
        .collect()
}

fn normalized(value: &str) -> String {
    let words: String = value
        .nfkc()
        .flat_map(char::to_lowercase)
        .filter(|&character| !matches!(character, '\'' | '\u{2019}'))
        .map(|character| {
            if character.is_alphanumeric() || is_combining_mark(character) {
                character
            } else {
                ' '
            }
        })
        .collect();
    words.split_whitespace().collect::<Vec<_>>().join(" ")
}

impl Source {
    pub fn search_candidates(
        &self,
        track: &Track,
        cancel: &AtomicBool,
    ) -> Result<Vec<Candidate>, SourceError> {
        if cancel.load(Ordering::Acquire) {
            return Err(SourceError::Cancelled);
        }
        let title = track.title.trim();
        let artists: Vec<_> = track
            .artists
            .iter()
            .map(|artist| artist.trim())
            .filter(|artist| !artist.is_empty())
            .collect();
        if title.is_empty() || artists.is_empty() {
            return Ok(Vec::new());
        }

        let performer_names = track_artists(track);
        let parsed = parse_title(title, &performer_names);
        let mut song = parsed.project_base.unwrap_or(parsed.base);
        for edition in parsed.editions {
            song.push(' ');
            song.push_str(&edition);
        }
        let full = format!("{title} {}", artists.join(" "));
        // The Songs tab lists releases that the ordinary search can leave out.
        let mut music = url::Url::parse("https://music.youtube.com/search").unwrap();
        music.query_pairs_mut().append_pair("q", &full);
        music.set_fragment(Some("songs"));
        let search = |query| (format!("ytsearch{MAX_CANDIDATES}:{query}"), MAX_CANDIDATES);
        let queries = [
            search(full),
            search(format!("{song} {} Official Audio", artists[0])),
            search(format!("{song} {} Topic", artists[0])),
            (music.into(), MAX_MUSIC_CANDIDATES),
        ];
        let mut searched = BTreeSet::new();
        let mut detailed = Vec::<Candidate>::new();
        let mut inspected = BTreeSet::new();
        for (query, limit) in queries {
            if cancel.load(Ordering::Acquire) {
                return Err(SourceError::Cancelled);
            }
            if !searched.insert(normalized(&query)) {
                continue;
            }
            let args = [
                "--flat-playlist".into(),
                "--skip-download".into(),
                "--no-check-formats".into(),
                "--dump-json".into(),
                "--playlist-items".into(),
                format!("1:{limit}"),
                "--".into(),
                query,
            ];
            let mut page = Vec::new();
            let result = self.run(&args, cancel, |row| {
                let value: Value = serde_json::from_str(row)
                    .map_err(|_| SourceError::Incomplete("Invalid YouTube search result".into()))?;
                if page.len() < limit {
                    if let Some(candidate) = read_candidate(&value, &performer_names) {
                        page.push(candidate);
                    }
                }
                Ok(())
            });
            match result {
                // A page yt-dlp can no longer read must not block the earlier results.
                Err(
                    SourceError::Tool(_)
                    | SourceError::Incomplete(_)
                    | SourceError::Unsupported(_)
                    | SourceError::Unavailable(_),
                ) if limit == MAX_MUSIC_CANDIDATES => break,
                result => result?,
            }
            for mut candidate in page {
                if let Some(previous) = detailed
                    .iter_mut()
                    .find(|row| row.video_id == candidate.video_id)
                {
                    previous.fill_missing(candidate);
                    continue;
                }
                if !inspected.insert(candidate.video_id.0.clone()) {
                    continue;
                }
                if candidate.artists.is_empty()
                    || candidate.duration_ms.is_none()
                    || candidate.title.is_empty()
                {
                    let metadata = match self.video_metadata(&candidate.video_id, cancel) {
                        Ok(metadata) => metadata,
                        Err(
                            SourceError::Unavailable(_)
                            | SourceError::Removed(_)
                            | SourceError::Unsupported(_),
                        ) => continue,
                        Err(error) => return Err(error),
                    };
                    if let Some(mut found) = read_candidate(&metadata, &performer_names) {
                        found.fill_missing(candidate);
                        candidate = found;
                    }
                }

                detailed.push(candidate);
            }
            if cancel.load(Ordering::Acquire) {
                return Err(SourceError::Cancelled);
            }
            if matches!(
                choose_recording(track, &detailed),
                MatchDecision::Accepted(_)
            ) {
                break;
            }
        }
        detailed.retain(|row| !row.title.is_empty());
        Ok(detailed)
    }
}

impl Candidate {
    fn fill_missing(&mut self, other: Self) {
        if self.title.is_empty() {
            self.title = other.title;
        }
        if self.artists.is_empty() {
            self.artists = other.artists;
        }
        self.duration_ms = self.duration_ms.or(other.duration_ms);
        self.channel = self.channel.take().or(other.channel);
        self.official |= other.official;
    }
}

fn read_candidate(value: &Value, performer_names: &BTreeSet<String>) -> Option<Candidate> {
    let video_id = VideoId(value["id"].as_str()?.to_owned());
    if !video_id.is_valid() {
        return None;
    }
    let title = value["title"].as_str().unwrap_or_default().to_owned();
    let channel = value["channel"]
        .as_str()
        .or_else(|| value["uploader"].as_str());
    let mut artists = crate::source::metadata_artists(value);

    let mut official = false;
    if let Some(channel) = channel {
        if value["channel_is_verified"].as_bool() == Some(true) {
            if let Some(verified) = channel_credits(channel, performer_names) {
                official = true;
                if artists.is_empty() {
                    artists = verified;
                }
            }
        }
        if let Some(owner) = channel.strip_suffix(" - Topic") {
            let owner = credit_key(owner, performer_names);
            official |= performer_names.contains(&owner)
                && artists
                    .iter()
                    .any(|artist| credit_key(artist, performer_names) == owner)
                && value["track"].is_string()
                && value["album"].is_string();
        }
    }
    let duration_ms = value["duration"]
        .as_f64()
        .filter(|duration| *duration > 0.0 && *duration < u64::MAX as f64 / 1000.0)
        .map(|seconds| (seconds * 1000.0).round() as u64);

    Some(Candidate {
        video_id,
        title,
        artists,
        channel: channel.map(str::to_owned),
        duration_ms,
        official,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::TrackId;

    fn points(song: &str, video: &str, artists: &[&str], official: bool, delta: u64) -> Option<u8> {
        let track = Track {
            id: TrackId::Spotify("s".repeat(22)),
            title: song.into(),
            artists: vec!["Lead".into(), "Guest".into()],
            duration_ms: Some(180_000),
        };
        let candidate = Candidate {
            video_id: VideoId("ABCDEFGHIJK".into()),
            title: video.into(),
            artists: artists.iter().map(|name| name.to_string()).collect(),
            channel: None,
            duration_ms: Some(180_000 + delta),
            official,
        };
        let names = track_artists(&track);
        let reference = parse_title(song, &names);
        recording_evidence(&track, &reference, &names, &candidate).map(|score| score.points)
    }

    #[test]
    fn duration_bands_include_the_upper_limit_and_source_has_no_bonus() {
        for (delta, total) in [
            (0, 100),
            (5000, 100),
            (5001, 95),
            (15000, 95),
            (15001, 90),
            (30000, 90),
            (30001, 85),
        ] {
            for official in [false, true] {
                assert_eq!(
                    points("Song", "Song", &["Lead", "Guest"], official, delta),
                    Some(total)
                );
            }
        }
    }

    #[test]
    fn editions_score_fifteen_or_zero_in_both_directions() {
        let names = &["Lead", "Guest"];
        for (song, video, total) in [
            ("Song", "Song (Lyrics)", 100),
            ("Song (Live)", "Song - Live", 100),
            ("Song (Live)", "Song", 85),
            ("Song", "Song (Cover)", 85),
            ("Song (Remix)", "Song (Live)", 85),
            ("Song (Radio Edit)", "Song (Instrumental Radio Edit)", 85),
        ] {
            assert_eq!(points(song, video, names, false, 0), Some(total));
        }
    }

    #[test]
    fn partial_artist_credit_does_not_reduce_title_points() {
        let extra = &["Lead", "Guest", "Writer"];
        assert_eq!(points("Song", "Song", extra, true, 0), Some(95));
        assert_eq!(points("Song", "Song", extra, false, 0), Some(90));
        assert_eq!(
            points("Song", "Lead & Other - Song", extra, true, 0),
            Some(90)
        );
        assert_eq!(
            points("Song", "Song (with Other)", &["Lead", "Guest"], true, 0),
            Some(90)
        );
        assert_eq!(points("Song", "Song", &["Guest"], false, 30001), Some(75));
        assert_eq!(
            points("Song", "Song (Game OST)", &["Guest"], true, 0),
            Some(85)
        );
        assert_eq!(
            points("Song", "Song (Game OST)", &["Guest"], false, 0),
            Some(80)
        );
        assert_eq!(points("Đêm", "Dem", &["Guest"], true, 0), Some(85));
        assert_eq!(points("Song", "Song", &["Other"], true, 0), None);
    }
}
