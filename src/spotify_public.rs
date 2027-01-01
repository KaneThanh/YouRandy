//! Validates a public-playlist transcript from a separate Python worker.

use std::{
    collections::HashSet,
    path::PathBuf,
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

use serde::Deserialize;

use crate::{
    catalog::{is_spotify_id, Listing, PlaylistId, Track, TrackId},
    source::{read_lines, spawn_worker},
    spotify::SpotifyError,
};

const POLL_INTERVAL: Duration = Duration::from_millis(25);
const RECORD_LIMIT: usize = 64 * 1024;

#[derive(Clone)]
pub struct SpotifyPublicReader {
    python: PathBuf,
    script: PathBuf,
    fixture: Option<PathBuf>,
    timeout: Duration,
}

impl SpotifyPublicReader {
    pub fn fixture(python: PathBuf, script: PathBuf, fixture: PathBuf, timeout: Duration) -> Self {
        Self {
            python,
            script,
            fixture: Some(fixture),
            timeout,
        }
    }

    pub fn live(python: PathBuf, script: PathBuf, timeout: Duration) -> Self {
        Self {
            python,
            script,
            fixture: None,
            timeout,
        }
    }

    /// Runs one worker. The caller owns its cancellation flag and any retry generation.
    pub fn list(
        &self,
        id: &PlaylistId,
        cancel: &AtomicBool,
        progress: impl FnMut(usize),
    ) -> Result<Listing, SpotifyError> {
        let playlist_id = match id {
            PlaylistId::SpotifyPublic(id) => id,
            PlaylistId::Spotify(id) if self.fixture.is_some() => id,
            _ => return Err(SpotifyError::InvalidPlaylist),
        };
        let raw_id = match id {
            PlaylistId::SpotifyPublic(_) => {
                playlist_id.strip_prefix("album:").unwrap_or(playlist_id)
            }
            _ => playlist_id,
        };
        if !is_spotify_id(raw_id) {
            return Err(SpotifyError::InvalidPlaylist);
        }
        let started = Instant::now();
        self.check_active(cancel, started)?;
        let mut cmd = Command::new(&self.python);
        cmd.arg("-I").arg(&self.script).arg(playlist_id);
        let start_error = if let Some(fixture) = &self.fixture {
            cmd.arg(fixture);
            SpotifyError::IncompleteImport
        } else {
            cmd.arg("--live");
            if !self.script.is_file() {
                return Err(SpotifyError::PublicReaderUnavailable);
            }
            SpotifyError::PublicReaderUnavailable
        };
        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let (mut child, job) = spawn_worker(&mut cmd).map_err(|_| start_error)?;
        let stdout = child.stdout.take().unwrap();
        thread::scope(|scope| {
            let (tx, rx) = mpsc::sync_channel(8);
            let output = scope.spawn(move || {
                let read = read_lines(stdout, RECORD_LIMIT, |line, terminated| {
                    let record = if terminated {
                        serde_json::from_str(line).map_err(|_| SpotifyError::IncompleteImport)
                    } else {
                        Err(SpotifyError::IncompleteImport)
                    };
                    let valid = record.is_ok();
                    tx.send(record).is_ok() && valid
                });
                if read.is_err() {
                    let _ = tx.send(Err(SpotifyError::IncompleteImport));
                }
            });
            let mut job = Some(job);
            let mut exited = false;
            let next = || loop {
                self.check_active(cancel, started)?;
                if !exited {
                    if let Some(status) = child
                        .try_wait()
                        .map_err(|_| SpotifyError::IncompleteImport)?
                    {
                        drop(job.take());
                        if !status.success() {
                            return Err(SpotifyError::IncompleteImport);
                        }
                        exited = true;
                    }
                }
                match rx.recv_timeout(POLL_INTERVAL) {
                    Ok(record) => return record.map(Some),
                    Err(mpsc::RecvTimeoutError::Disconnected) if exited => return Ok(None),
                    Err(mpsc::RecvTimeoutError::Disconnected) => thread::sleep(POLL_INTERVAL),
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                }
            };
            let result = read_listing(id, playlist_id, next, progress);
            drop(rx);
            drop(job);
            let waited = child.wait();
            let joined = output.join();
            self.check_active(cancel, started)?;
            if waited.is_err() || joined.is_err() {
                return Err(SpotifyError::IncompleteImport);
            }
            result
        })
    }

    fn check_active(&self, cancel: &AtomicBool, started: Instant) -> Result<(), SpotifyError> {
        if cancel.load(Ordering::Acquire) {
            return Err(SpotifyError::Cancelled);
        }
        if started.elapsed() >= self.timeout {
            return Err(SpotifyError::IncompleteImport);
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
enum Record {
    Error {
        kind: ReadError,
        retry_after: Option<u64>,
    },
    Header {
        id: String,
        title: String,
        revision: String,
        total: usize,
    },
    Item {
        position: usize,
        kind: ItemKind,
        uri: Option<String>,
        title: Option<String>,
        artists: Vec<String>,
        duration_ms: Option<u64>,
    },
    End {
        id: String,
        revision: String,
        rows: usize,
        ended: bool,
    },
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum ReadError {
    Private,
    Network,
    RateLimited,
    Unavailable,
    ChangedSnapshot,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum ItemKind {
    Track,
    Episode,
    Local,
    Removed,
    Unavailable,
}

enum ExpectedRecord {
    Header,
    Item,
    End,
}

fn read_record(
    next: &mut impl FnMut() -> Result<Option<Record>, SpotifyError>,
    expected: ExpectedRecord,
) -> Result<Option<Record>, SpotifyError> {
    let record = next()?;
    if let Some(Record::Error { kind, retry_after }) = record {
        if next()?.is_some() {
            return Err(SpotifyError::IncompleteImport);
        }
        return Err(match (kind, retry_after, expected) {
            (ReadError::Private, None, ExpectedRecord::Header) => SpotifyError::PrivatePlaylist,
            (ReadError::Unavailable, None, ExpectedRecord::Header) => {
                SpotifyError::PublicReaderUnavailable
            }
            (ReadError::ChangedSnapshot, None, ExpectedRecord::End) => {
                SpotifyError::ChangedSnapshot
            }
            (ReadError::Network, None, _) => SpotifyError::Network,
            (ReadError::RateLimited, retry_after, _) => SpotifyError::RateLimited { retry_after },
            _ => SpotifyError::IncompleteImport,
        });
    }
    Ok(record)
}

fn read_listing(
    requested_id: &PlaylistId,
    playlist_id: &str,
    mut next: impl FnMut() -> Result<Option<Record>, SpotifyError>,
    mut progress: impl FnMut(usize),
) -> Result<Listing, SpotifyError> {
    let Some(Record::Header {
        id,
        title,
        revision,
        total,
    }) = read_record(&mut next, ExpectedRecord::Header)?
    else {
        return Err(SpotifyError::IncompleteImport);
    };
    if id != playlist_id || revision.trim().is_empty() {
        return Err(SpotifyError::IncompleteImport);
    }

    let mut tracks = Vec::new();
    let mut track_ids = HashSet::new();
    let mut unavailable = 0;
    let mut duplicates = 0;
    for expected in 1..=total {
        let Some(Record::Item {
            position,
            kind,
            uri,
            title,
            artists,
            duration_ms,
        }) = read_record(&mut next, ExpectedRecord::Item)?
        else {
            return Err(SpotifyError::IncompleteImport);
        };
        if position != expected {
            return Err(SpotifyError::IncompleteImport);
        }
        let track_id = uri
            .as_deref()
            .and_then(|uri| uri.strip_prefix("spotify:track:"))
            .filter(|id| is_spotify_id(id));
        match (
            kind,
            track_id,
            title.filter(|title| !title.trim().is_empty()),
        ) {
            (ItemKind::Track, Some(id), Some(title)) => {
                let id = TrackId::Spotify(id.to_owned());
                if track_ids.insert(id.clone()) {
                    tracks.push(Track {
                        id,
                        title,
                        artists,
                        duration_ms,
                    });
                } else {
                    duplicates += 1;
                }
            }
            _ => unavailable += 1,
        }
        progress(position);
    }

    let Some(Record::End {
        id,
        revision: final_revision,
        rows,
        ended: true,
    }) = read_record(&mut next, ExpectedRecord::End)?
    else {
        return Err(SpotifyError::IncompleteImport);
    };
    if id != playlist_id || rows != total || final_revision.trim().is_empty() || next()?.is_some() {
        return Err(SpotifyError::IncompleteImport);
    }
    if final_revision != revision {
        return Err(SpotifyError::ChangedSnapshot);
    }
    Ok(Listing {
        id: requested_id.clone(),
        title,
        tracks,
        unavailable,
        duplicates,
    })
}
