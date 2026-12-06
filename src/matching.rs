use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::Value;
use unicode_normalization::{char::is_combining_mark, UnicodeNormalization};

use crate::catalog::{Track, VideoId};
use crate::source::{Source, SourceError};

const MAX_CANDIDATES: usize = 5;
const MAX_DURATION_DIFFERENCE_MS: u64 = 10_000;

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
    let reference = parse_title(&track.title, &artists);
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

    if let Some(best) = choices.iter().filter_map(|(support, _)| *support).max() {
        let mut supported = choices.iter().filter(|(support, _)| *support == Some(best));
        if let (Some((_, candidate)), None) = (supported.next(), supported.next()) {
            return MatchDecision::Accepted(candidate.video_id.clone());
        }
    }
    MatchDecision::NeedsReview(
        choices
            .into_iter()
            .map(|(_, candidate)| candidate.clone())
            .collect(),
    )
}

fn recording_evidence(
    track: &Track,
    reference: &RecordingTitle,
    artists: &BTreeSet<String>,
    candidate: &Candidate,
) -> Option<bool> {
    let title = parse_title(&candidate.title, artists);
    if reference.base.is_empty()
        || reference.base != title.base
        || reference.editions != title.editions
        || artists.is_empty()
    {
        return None;
    }

    let mut credited = title.artists;
    for artist in &candidate.artists {
        credited.extend(known_credits(artist, artists)?);
    }
    if &credited != artists {
        return None;
    }

    match (track.duration_ms, candidate.duration_ms) {
        (Some(expected), Some(actual))
            if expected.abs_diff(actual) <= MAX_DURATION_DIFFERENCE_MS =>
        {
            Some(candidate.official)
        }
        (Some(_), Some(_)) => None,
        _ => candidate.official.then_some(true),
    }
}

#[derive(Default)]
struct RecordingTitle {
    base: String,
    editions: BTreeSet<String>,
    artists: BTreeSet<String>,
}

fn track_artists(track: &Track) -> BTreeSet<String> {
    track
        .artists
        .iter()
        .map(|artist| normalized(artist))
        .filter(|artist| !artist.is_empty())
        .collect()
}

fn parse_title(title: &str, artists: &BTreeSet<String>) -> RecordingTitle {
    let title = title
        .nfkc()
        .collect::<String>()
        .replace(['–', '—', '−'], "-");
    let mut result = RecordingTitle::default();
    let mut rest = title.trim();

    if let Some((prefix, tail)) = rest.split_once(" - ") {
        if let Some(credit) = known_credits(prefix, artists) {
            result.artists.extend(credit);
            rest = tail;
        }
    }

    while let Some((head, suffix)) = suffix_group(rest) {
        let words = normalized(suffix);
        let mut tokens = words.split_whitespace();
        match tokens.next() {
            Some("feat" | "featuring" | "ft") => {
                let credit = suffix
                    .trim_start()
                    .split_once(|c: char| c == '.' || c.is_whitespace())
                    .and_then(|(_, credit)| known_credits(credit, artists));
                let Some(credit) = credit else { break };
                result.artists.extend(credit);
            }
            _ if matches!(
                words.as_str(),
                "official audio"
                    | "official video"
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
                )
            }) =>
            {
                let edition = words
                    .split_whitespace()
                    .filter(|word| !matches!(*word, "version" | "edition"))
                    .collect::<Vec<_>>()
                    .join(" ");
                result.editions.insert(edition);
            }
            _ => break,
        }
        rest = head.trim_end();
    }

    if let Some((base, credit)) = rest
        .match_indices(char::is_whitespace)
        .find_map(|(index, _)| {
            let (marker, credit) = rest[index..].trim_start().split_once(char::is_whitespace)?;
            if matches!(normalized(marker).as_str(), "feat" | "featuring" | "ft") {
                return Some((&rest[..index], known_credits(credit, artists)?));
            }
            None
        })
    {
        result.artists.extend(credit);
        rest = base;
    }

    result.base = normalized(rest);
    result
}

fn suffix_group(value: &str) -> Option<(&str, &str)> {
    for (open, close) in [('(', ')'), ('[', ']')] {
        if let Some(without_close) = value.strip_suffix(close) {
            if let Some((head, suffix)) = without_close.rsplit_once(open) {
                return Some((head, suffix));
            }
        }
    }
    value.rsplit_once(" - ")
}

fn known_credits(value: &str, artists: &BTreeSet<String>) -> Option<Vec<String>> {
    let whole = normalized(value);
    if artists.contains(&whole) {
        return Some(vec![whole]);
    }
    let parts: Vec<_> = value
        .split([',', '&', '/', '+', '·'])
        .flat_map(|word| word.split(" x "))
        .map(normalized)
        .filter(|word| !word.is_empty())
        .collect();
    (!parts.is_empty() && parts.iter().all(|part| artists.contains(part))).then_some(parts)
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
        let args = [
            "--flat-playlist".into(),
            "--skip-download".into(),
            "--no-check-formats".into(),
            "--dump-json".into(),
            "--".into(),
            format!("ytsearch{MAX_CANDIDATES}:{title} {}", artists.join(" ")),
        ];
        let mut candidates = Vec::<Candidate>::new();
        self.run(&args, cancel, |row| {
            let value: Value = serde_json::from_str(row)
                .map_err(|_| SourceError::Incomplete("Invalid YouTube search result".into()))?;
            if candidates.len() < MAX_CANDIDATES {
                if let Some(candidate) = read_candidate(&value, &performer_names) {
                    if !candidates
                        .iter()
                        .any(|stored| stored.video_id == candidate.video_id)
                    {
                        candidates.push(candidate);
                    }
                }
            }
            Ok(())
        })?;

        let mut detailed = Vec::with_capacity(candidates.len());
        for mut candidate in candidates {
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
                if let Some(found) = read_candidate(&metadata, &performer_names) {
                    if !found.title.is_empty() {
                        candidate.title = found.title;
                    }
                    if !found.artists.is_empty() {
                        candidate.artists = found.artists;
                    }
                    candidate.duration_ms = found.duration_ms.or(candidate.duration_ms);
                    candidate.channel = found.channel.or(candidate.channel);
                    candidate.official |= found.official;
                }
            }
            if !candidate.title.is_empty() {
                detailed.push(candidate);
            }
        }
        if cancel.load(Ordering::Acquire) {
            return Err(SourceError::Cancelled);
        }
        Ok(detailed)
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
    let mut artists: Vec<String> = value["artists"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|artist| !artist.trim().is_empty())
        .map(str::to_owned)
        .collect();
    if artists.is_empty() {
        artists.extend(
            value["artist"]
                .as_str()
                .filter(|artist| !artist.trim().is_empty())
                .map(str::to_owned),
        );
    }

    let mut official = false;
    if let Some(channel) = channel {
        if value["channel_is_verified"].as_bool() == Some(true) {
            if let Some(verified) = known_credits(channel, performer_names) {
                official = true;
                if artists.is_empty() {
                    artists = verified;
                }
            }
        }
        if let Some(owner) = channel.strip_suffix(" - Topic") {
            let owner = normalized(owner);
            official |= performer_names.contains(&owner)
                && artists.iter().any(|artist| normalized(artist) == owner)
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
