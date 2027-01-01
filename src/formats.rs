use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::Value;
use url::Url;

use crate::catalog::VideoId;
use crate::source::{error_video_id, Source, SourceError};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum AudioTrack {
    #[default]
    Unknown,
    Original,
    Default,
    Dubbed,
    Description,
}

#[derive(Clone, Debug, Default)]
pub struct MediaFormat {
    pub id: String,
    pub playable: bool,
    pub damaged: bool,
    pub audio_track: AudioTrack,
    pub audio_codec: Option<String>,
    pub audio_quality: Option<f64>,
    pub audio_preference: Option<f64>,
    pub audio_channels: Option<u64>,
    pub audio_bitrate: Option<f64>,
    pub audio_only: bool,
    pub video_bitrate: Option<f64>,
    pub resolution: Option<u64>,
}

#[derive(Clone, PartialEq, Eq)]
pub struct ResolvedStream {
    pub artist: String,
    pub format_id: String,
    pub url: String,
    pub headers: BTreeMap<String, String>,
}

impl fmt::Debug for ResolvedStream {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ResolvedStream")
            .finish_non_exhaustive()
    }
}

pub fn choose_format(formats: &[MediaFormat]) -> Result<usize, SourceError> {
    let original_identified = formats
        .iter()
        .any(|format| format.audio_track == AudioTrack::Original);
    let mut candidates: Vec<usize> = formats
        .iter()
        .enumerate()
        .filter(|(_, format)| {
            format.playable
                && match format.audio_track {
                    AudioTrack::Original => true,
                    AudioTrack::Default | AudioTrack::Unknown => !original_identified,
                    AudioTrack::Dubbed | AudioTrack::Description => false,
                }
        })
        .map(|(index, _)| index)
        .collect();

    if candidates.iter().any(|&i| !formats[i].damaged) {
        candidates.retain(|&i| !formats[i].damaged);
    }
    if !original_identified
        && candidates
            .iter()
            .any(|&index| formats[index].audio_track == AudioTrack::Default)
    {
        candidates.retain(|&index| formats[index].audio_track == AudioTrack::Default);
    }

    keep_best(&mut candidates, |index| {
        formats[index].audio_quality.filter(|q| q.is_finite())
    });
    keep_best(&mut candidates, |index| {
        formats[index].audio_channels.filter(|&count| count > 0)
    });

    let audio_bitrate = |index: usize| {
        let format = &formats[index];
        Some((
            (format.audio_codec.as_deref()?, format.audio_channels),
            positive(format.audio_bitrate)?,
        ))
    };
    let mut best_bitrates = BTreeMap::<_, f64>::new();
    for (encoding, bitrate) in candidates.iter().filter_map(|&index| audio_bitrate(index)) {
        best_bitrates
            .entry(encoding)
            .and_modify(|best| *best = best.max(bitrate))
            .or_insert(bitrate);
    }
    candidates.retain(|&index| {
        audio_bitrate(index).is_none_or(|(encoding, bitrate)| bitrate == best_bitrates[&encoding])
    });
    keep_best(&mut candidates, |index| {
        formats[index].audio_preference.filter(|q| q.is_finite())
    });
    keep_best(&mut candidates, |index| {
        codec_preference(formats[index].audio_codec.as_deref()?)
    });

    keep_best(&mut candidates, |index| Some(formats[index].audio_only));
    keep_best(&mut candidates, |index| {
        positive(formats[index].video_bitrate).map(|value| -value)
    });
    keep_best(&mut candidates, |index| {
        formats[index]
            .resolution
            .filter(|&res| res > 0)
            .map(Reverse)
    });

    candidates
        .into_iter()
        .min_by_key(|&index| &formats[index].id)
        .ok_or_else(unsupported_audio)
}

// Missing evidence leaves a candidate in contention while comparable
// candidates can still be ranked by their known values.
fn keep_best<T: PartialOrd>(candidates: &mut Vec<usize>, score: impl Fn(usize) -> Option<T>) {
    let best = candidates
        .iter()
        .filter_map(|&index| score(index))
        .reduce(|best, value| if value > best { value } else { best });
    if let Some(best) = best {
        candidates.retain(|&index| score(index).is_none_or(|value| value == best));
    }
}

fn positive(value: Option<f64>) -> Option<f64> {
    value.filter(|&value| value.is_finite() && value > 0.0)
}

// The extractor's documented audio codec preference is the fallback when
// bitrate cannot be compared across codecs.
fn codec_preference(codec: &str) -> Option<u8> {
    Some(match codec.split('.').next()? {
        "flac" | "alac" => 12,
        "wav" | "aiff" => 11,
        "opus" => 10,
        "vorbis" => 9,
        "aac" | "mp4a" => 8,
        "mp3" => 7,
        "ac4" => 6,
        "eac3" => 5,
        "ac3" => 4,
        "dts" => 3,
        _ => return None,
    })
}

impl Source {
    pub fn resolve(
        &self,
        id: &VideoId,
        cancel: &AtomicBool,
    ) -> Result<ResolvedStream, SourceError> {
        let mut result = None;
        self.resolve_batch(std::slice::from_ref(id), cancel, |_, r| result = Some(r))?;
        result.unwrap_or_else(|| Err(missing_metadata()))
    }

    /// Resolves several videos in one extractor run and calls `on_each` once per ID as
    /// results arrive. Returns `Err` only when the whole run fails; IDs not yet reported
    /// then get no callback.
    pub fn resolve_batch(
        &self,
        ids: &[VideoId],
        cancel: &AtomicBool,
        mut on_each: impl FnMut(&VideoId, Result<ResolvedStream, SourceError>),
    ) -> Result<(), SourceError> {
        let mut pending = vec![];
        for id in ids {
            if id.is_valid() {
                pending.push(id);
            } else {
                on_each(
                    id,
                    Err(SourceError::Unsupported("Invalid YouTube video ID".into())),
                );
            }
        }
        if pending.is_empty() {
            return Ok(());
        }
        let mut args: Vec<String> = [
            "--no-playlist",
            "--skip-download",
            "--no-check-formats",
            "--ignore-errors",
            "--dump-json",
            "--",
        ]
        .map(String::from)
        .to_vec();
        args.extend(
            pending
                .iter()
                .map(|id| format!("https://www.youtube.com/watch?v={}", id.0)),
        );
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let client = runtime.block_on(async {
            reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(12))
                .build()
                .map_err(|_| SourceError::Tool("Cannot initialize media connection".into()))
        })?;
        let single = pending.iter().all(|id| *id == pending[0]);
        let mut network_failure = None;
        let mut single_failure = None;
        // Both callbacks drain the same pending list, so share it through a cell.
        let pending = std::cell::RefCell::new(pending);
        let on_each = std::cell::RefCell::new(&mut on_each);
        let take = |key: &str| {
            let mut pending = pending.borrow_mut();
            let at = pending.iter().position(|id| id.0 == key)?;
            Some(pending.remove(at))
        };
        self.run_with(
            &args,
            cancel,
            |row| {
                let metadata: Value = serde_json::from_str(row).map_err(|_| {
                    SourceError::Incomplete("Invalid YouTube video metadata".into())
                })?;
                let Some(id) = metadata["id"].as_str().and_then(take) else {
                    return Ok(());
                };
                match runtime.block_on(stream(&metadata, &client, cancel)) {
                    Err(SourceError::Cancelled) => Err(SourceError::Cancelled),
                    result => {
                        (on_each.borrow_mut())(id, result);
                        Ok(())
                    }
                }
            },
            |line, issue| {
                if let Some(key) = error_video_id(line) {
                    // A warning can still be followed by valid metadata for the same ID.
                    if line.starts_with("WARNING:") {
                        return;
                    }
                    if let Some(id) = take(key) {
                        (on_each.borrow_mut())(id, Err(issue));
                    }
                } else if matches!(issue, SourceError::Network(_)) {
                    network_failure = Some(issue);
                } else if single {
                    single_failure = Some(issue);
                }
            },
        )?;
        for id in pending.into_inner() {
            let cause = network_failure
                .as_ref()
                .or(single_failure.as_ref())
                .cloned()
                .unwrap_or_else(missing_metadata);
            (on_each.borrow_mut())(id, Err(cause));
        }
        Ok(())
    }

    pub(crate) fn video_metadata(
        &self,
        id: &VideoId,
        cancel: &AtomicBool,
    ) -> Result<Value, SourceError> {
        if !id.is_valid() {
            return Err(SourceError::Unsupported("Invalid YouTube video ID".into()));
        }
        let args = [
            "--no-playlist".into(),
            "--skip-download".into(),
            "--no-check-formats".into(),
            "--dump-json".into(),
            "--".into(),
            format!("https://www.youtube.com/watch?v={}", id.0),
        ];
        let mut metadata = None;
        self.run(&args, cancel, |row| {
            let value: Value = serde_json::from_str(row)
                .map_err(|_| SourceError::Incomplete("Invalid YouTube video metadata".into()))?;
            if metadata.is_some() || value["id"].as_str() != Some(id.0.as_str()) {
                return Err(SourceError::Incomplete(
                    "Unexpected YouTube video metadata".into(),
                ));
            }
            metadata = Some(value);
            Ok(())
        })?;
        metadata.ok_or_else(missing_metadata)
    }
}

// Choose a format and confirm the host serves it, falling back in quality order.
async fn stream(
    metadata: &Value,
    client: &reqwest::Client,
    cancel: &AtomicBool,
) -> Result<ResolvedStream, SourceError> {
    let rows = metadata["formats"]
        .as_array()
        .ok_or_else(unsupported_audio)?;
    let mut formats: Vec<MediaFormat> = rows.iter().map(read_format).collect();
    let mut selected = choose_format(&formats)?;
    loop {
        let row = &rows[selected];
        let mut headers = BTreeMap::new();
        merge_headers(&mut headers, &metadata["http_headers"])?;
        merge_headers(&mut headers, &row["http_headers"])?;
        let stream = ResolvedStream {
            artist: crate::source::metadata_artists(metadata).join(", "),
            format_id: formats[selected].id.clone(),
            url: row["url"]
                .as_str()
                .ok_or_else(unsupported_audio)?
                .to_owned(),
            headers,
        };
        if accessible(client, &stream, cancel).await? {
            return Ok(stream);
        }
        formats[selected].playable = false;
        selected = choose_format(&formats).map_err(|_| {
            SourceError::Unavailable("The media host refused every eligible audio stream".into())
        })?;
    }
}

fn missing_metadata() -> SourceError {
    SourceError::Incomplete("Missing YouTube video metadata".into())
}

// Ask only for the first byte. Some CDNs refuse a signed encoding while accepting
// another encoding of the same recording. Never buffer the stream in the resolver.
async fn accessible(
    client: &reqwest::Client,
    stream: &ResolvedStream,
    cancel: &AtomicBool,
) -> Result<bool, SourceError> {
    let unavailable_service =
        || SourceError::Network("Cannot reach the media host. Retry this track.".into());
    let check = async {
        for use_range in [true, false] {
            let mut request = client.get(&stream.url);
            for (name, value) in &stream.headers {
                if !name.eq_ignore_ascii_case("range") {
                    request = request.header(name, value);
                }
            }
            if use_range {
                request = request.header(reqwest::header::RANGE, "bytes=0-0");
            }
            let mut response = request.send().await.map_err(|_| unavailable_service())?;
            let status = response.status();
            if use_range && status == reqwest::StatusCode::RANGE_NOT_SATISFIABLE {
                continue;
            }
            if status.is_server_error() || matches!(status.as_u16(), 408 | 429) {
                return Err(unavailable_service());
            }
            if !status.is_success() {
                return Ok(false);
            }
            return Ok(response
                .chunk()
                .await
                .map_err(|_| unavailable_service())?
                .is_some_and(|bytes| !bytes.is_empty()));
        }
        Ok(false)
    };
    let cancelled = async {
        while !cancel.load(Ordering::Acquire) {
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
    };
    tokio::select! {biased; _=cancelled=>Err(SourceError::Cancelled), result=check=>result}
}

fn read_format(row: &Value) -> MediaFormat {
    let id = row["format_id"].as_str().unwrap_or_default().to_owned();
    let audio_codec = row["acodec"]
        .as_str()
        .filter(|codec| !matches!(*codec, "" | "none" | "unknown"))
        .map(str::to_owned);
    let audio_only = row["vcodec"].as_str() == Some("none");
    let audio_bitrate = positive(row["abr"].as_f64())
        .or_else(|| audio_only.then(|| positive(row["tbr"].as_f64())).flatten());

    MediaFormat {
        damaged: row["format_note"].as_str().is_some_and(|note| {
            note.split(|c: char| !c.is_alphanumeric())
                .any(|word| word.eq_ignore_ascii_case("damaged"))
        }),
        playable: !id.is_empty()
            && audio_codec.is_some()
            && matches!(row["has_drm"], Value::Null | Value::Bool(false))
            && valid_stream_url(row),
        id,
        audio_codec,
        audio_only,
        audio_track: original_audio_track(row),
        audio_quality: row["audio_quality"].as_f64(),
        // In YouTube audio-only formats, yt-dlp reserves quality ranks 1–4
        // for the source's audio tiers. Its muxed ranks also encode video.
        audio_preference: row["audio_preference"].as_f64().or_else(|| {
            row["quality"]
                .as_f64()
                .filter(|quality| audio_only && (0.5..=4.0).contains(quality))
        }),
        audio_channels: row["audio_channels"].as_u64(),
        audio_bitrate,
        video_bitrate: row["vbr"].as_f64(),
        resolution: match (row["width"].as_u64(), row["height"].as_u64()) {
            (Some(width), Some(height)) => Some(width.min(height)),
            (width, height) => width.or(height),
        },
    }
}

fn original_audio_track(row: &Value) -> AudioTrack {
    let note = row["format_note"]
        .as_str()
        .unwrap_or_default()
        .to_ascii_lowercase();
    let preference = row["language_preference"].as_i64();
    let language = row["language"].as_str();
    if note.contains("descriptive")
        || note.contains("audio description")
        || language.is_some_and(|lang| lang.ends_with("-desc"))
        || preference == Some(-10)
    {
        AudioTrack::Description
    } else if preference == Some(10) || note.contains("original") {
        AudioTrack::Original
    } else if note.contains("dubbed") {
        AudioTrack::Dubbed
    } else if preference == Some(5) || note.contains("(default)") {
        AudioTrack::Default
    } else {
        AudioTrack::Unknown
    }
}

fn valid_stream_url(row: &Value) -> bool {
    if !matches!(
        row["protocol"].as_str(),
        None | Some("http" | "https" | "m3u8" | "m3u8_native")
    ) || row["fragments"]
        .as_array()
        .is_some_and(|fragments| !fragments.is_empty())
    {
        return false;
    }
    row["url"]
        .as_str()
        .and_then(|url| Url::parse(url).ok())
        .is_some_and(|url| matches!(url.scheme(), "http" | "https") && url.host().is_some())
}

fn merge_headers(
    headers: &mut BTreeMap<String, String>,
    values: &Value,
) -> Result<(), SourceError> {
    let Some(values) = values.as_object() else {
        return Ok(());
    };
    for (name, value) in values {
        let valid_name = !name.is_empty()
            && name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^`_|~".contains(&byte));
        let text = value
            .as_str()
            .filter(|text| !text.chars().any(char::is_control));
        match text {
            Some(text) if valid_name => {
                headers.insert(name.to_ascii_lowercase(), text.to_owned());
            }
            _ => {
                return Err(SourceError::Unsupported(
                    "Invalid YouTube stream headers".into(),
                ))
            }
        }
    }
    Ok(())
}

fn unsupported_audio() -> SourceError {
    SourceError::Unsupported("YouTube did not provide a playable original audio stream".into())
}
