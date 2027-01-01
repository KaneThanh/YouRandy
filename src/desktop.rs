//! The desktop thread owns the session, SQLite, libmpv, and native controls.
//! Workers perform source I/O and return tagged results to that thread.
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet, VecDeque},
    error::Error,
    fs::File,
    io::{self, Write},
    ops::ControlFlow,
    rc::Rc,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use rand::{rngs::OsRng, SeedableRng};

use crate::{
    catalog::{parse_playlist, Listing, PlaylistId, Track, TrackId, VideoId},
    discord::Presence,
    formats::ResolvedStream,
    matching::Candidate,
    player::{Player, PlayerError, PlayerEvent},
    recordings::{Lookup, Recordings},
    session::{Effect, Failure, Input, Session},
    shuffle::build_queue,
    source::{Source, SourceError},
    spotify::{SpotifyCatalog, SpotifyError},
    spotify_auth::SpotifyAuth,
    spotify_public::SpotifyPublicReader,
    store::{SavedPlaylist, SessionSnapshot, Store, StoreError},
    ui::{self, PlaylistState, RecordingRow, Rows, TrackRow, Ui, UiAction, ViewState},
    windows_host::{MediaCommand, SingleInstance, TrayCommand, WindowsHost},
};

pub type AppError = Box<dyn Error>;

pub enum DesktopEvent {
    /// The UI has finished processing queued commands and the selection is settled.
    PrepareFirstShuffle,
    Action(UiAction),
    /// Exercise the legacy account import from a local fixture, separate from pasted links.
    ImportAccountFixture(String),
    Progress {
        attempt: u64,
        row: usize,
        read: usize,
    },
    Imported {
        attempt: u64,
        row: usize,
        result: Result<(Option<String>, Listing), ImportFailure>,
    },
    Candidates {
        generation: u64,
        result: Result<Vec<Candidate>, SourceError>,
    },
    PreparedRecording {
        attempt: u64,
        result: Result<Vec<Candidate>, SourceError>,
    },
    Stream {
        generation: u64,
        result: Result<ResolvedStream, SourceError>,
    },
    /// One video's answer from a fetch job, in the order the extractor gives them.
    Fetched {
        attempt: u64,
        video: VideoId,
        result: Result<ResolvedStream, SourceError>,
    },
    /// The fetch job ended; every video has had its `Fetched`.
    FetchDone {
        attempt: u64,
    },
    Connected {
        attempt: u64,
        result: Result<(), String>,
    },
    Media(MediaCommand),
    Player(PlayerEvent),
    SeekAccepted {
        generation: u64,
        position_ms: u64,
    },
    PlaybackFailure {
        generation: u64,
        cause: Failure,
    },
    Timer,
}

pub enum DesktopEffect {
    ShowSavedLinks(Vec<SavedPlaylist>),
    Import {
        attempt: u64,
        row: usize,
        id: PlaylistId,
    },
    CancelImport(u64),
    Connect(u64),
    CancelConnect,
    Search {
        generation: u64,
        track: Track,
        public: bool,
    },
    PrepareRecording {
        attempt: u64,
        track: Track,
    },
    Resolve {
        generation: u64,
        video: VideoId,
        public: bool,
    },
    Cancel(u64),
    /// Resolve these videos in one extractor run.
    Fetch {
        attempt: u64,
        videos: Vec<VideoId>,
    },
    FetchPublic {
        attempt: u64,
        videos: Vec<VideoId>,
    },
    CancelFetch,
    Load {
        generation: u64,
        stream: ResolvedStream,
        offset_ms: u64,
        paused: bool,
    },
    SetPaused(bool),
    SetVolume(u8),
    Seek {
        generation: u64,
        position_ms: u64,
    },
    /// Open a web page in the default browser.
    OpenUrl(String),
    Close,
    Shutdown,
}

#[derive(Debug)]
pub struct ImportFailure {
    message: String,
    retryable: bool,
    dismiss_at: Option<Instant>,
    spotify_retry_after: Option<Duration>,
}

impl ImportFailure {
    const SPOTIFY_UNAVAILABLE: &str =
        "Live Spotify playlist or album import is unavailable in this build.";

    const WARNING_DURATION: Duration = Duration::from_secs(3);

    fn invalid(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            retryable: false,
            dismiss_at: None,
            spotify_retry_after: None,
        }
    }

    fn brief(message: impl Into<String>, now: Instant) -> Self {
        Self {
            dismiss_at: Some(now + Self::WARNING_DURATION),
            ..Self::invalid(message)
        }
    }

    fn public_spotify(error: SpotifyError, now: Instant) -> Self {
        match error {
            SpotifyError::PrivatePlaylist => {
                Self::brief("Private playlist. Use a public Spotify playlist.", now)
            }
            SpotifyError::InvalidPlaylist => Self::invalid(error.to_string()),
            SpotifyError::ChangedSnapshot => error.to_string().into(),
            SpotifyError::RateLimited { retry_after } => Self {
                spotify_retry_after: retry_after.map(Duration::from_secs),
                ..error.to_string().into()
            },
            SpotifyError::PublicReaderUnavailable => {
                "Check the Spotify reader runtime in spotify-public, spotify-trial, or YOURANDY_SPOTIFY_RUNTIME, then retry."
                    .to_owned()
                    .into()
            }
            SpotifyError::Network => "Check your connection and retry shortly.".to_owned().into(),
            SpotifyError::Cancelled => "Import cancelled. Retry to start again.".to_owned().into(),
            _ => "Could not read the Spotify playlist or album. Retry import."
                .to_owned()
                .into(),
        }
    }

    fn youtube(error: SourceError, now: Instant) -> Self {
        let message = match error {
            SourceError::PrivatePlaylist => return Self::brief(error.to_string(), now),
            SourceError::Unavailable(_) | SourceError::Removed(_) | SourceError::Unsupported(_) => {
                return Self::invalid(crate::catalog::PLAYLIST_LINK_HINT);
            }
            SourceError::Network(_) => "Check your connection and retry shortly.",
            SourceError::Incomplete(_) => "Only part of the playlist loaded. Retry import.",
            SourceError::ExtractorStart => "Check yt-dlp.exe in the app folder, then retry.",
            SourceError::Tool(_) => "Could not read the playlist. Retry import.",
            SourceError::Cancelled => "Import cancelled. Retry to start again.",
        };
        message.to_owned().into()
    }
}

impl From<String> for ImportFailure {
    fn from(message: String) -> Self {
        Self {
            message,
            retryable: true,
            dismiss_at: None,
            spotify_retry_after: None,
        }
    }
}

enum ImportState {
    Queued,
    Reading(usize),
    Ready {
        available: usize,
        unavailable: usize,
    },
    Failed(ImportFailure),
    Cancelled,
}

struct PlaylistRow {
    id: Option<PlaylistId>,
    label: String,
    selected: bool,
    state: ImportState,
    /// Last successfully saved listing remains visible while a refresh is pending or fails.
    has_listing: bool,
}

#[derive(Clone)]
enum PublicSpotifyImport {
    Disabled,
    OnlyPlaylists {
        ids: Vec<String>,
        reader: SpotifyPublicReader,
    },
    #[cfg(any(test, feature = "spotify-public-trial"))]
    Live(SpotifyPublicReader),
    #[cfg(any(test, feature = "spotify-public-trial"))]
    Playback(SpotifyPublicReader),
}

impl PublicSpotifyImport {
    #[cfg(feature = "spotify-public-trial")]
    fn startup_trial(directory: &std::path::Path, environment: Option<std::ffi::OsString>) -> Self {
        let runtime = directory.join("spotify-trial");
        match std::fs::symlink_metadata(&runtime) {
            Ok(metadata) if metadata.is_dir() => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let public_runtime = directory.join("spotify-public");
                if public_runtime.is_dir() {
                    return Self::Playback(Self::live_reader(&public_runtime));
                }
                return Self::trial_runtime(directory, environment);
            }
            _ => return Self::Disabled,
        }
        let marker = runtime.join("playlist-id.txt");
        // The installed trial permits up to three 22-byte IDs with CRLF endings.
        if !std::fs::symlink_metadata(&marker)
            .is_ok_and(|metadata| metadata.is_file() && (22..=3 * 24).contains(&metadata.len()))
        {
            return Self::Disabled;
        }
        let Ok(marker) = std::fs::read_to_string(marker) else {
            return Self::Disabled;
        };
        if marker.is_empty() || !marker.lines().all(crate::catalog::is_spotify_id) {
            return Self::Disabled;
        }
        Self::OnlyPlaylists {
            ids: marker.lines().map(str::to_owned).collect(),
            reader: Self::live_reader(&runtime),
        }
    }

    fn reader(&self, playlist_id: &str) -> Option<&SpotifyPublicReader> {
        match self {
            Self::OnlyPlaylists { ids, reader } if ids.iter().any(|id| id == playlist_id) => {
                Some(reader)
            }
            #[cfg(any(test, feature = "spotify-public-trial"))]
            Self::Live(reader) | Self::Playback(reader) => Some(reader),
            _ => None,
        }
    }

    #[cfg(feature = "spotify-public-trial")]
    fn trial_runtime(
        executable_dir: &std::path::Path,
        runtime: Option<std::ffi::OsString>,
    ) -> Self {
        match runtime.filter(|runtime| !runtime.is_empty()) {
            Some(runtime) => Self::Live(Self::live_reader(&executable_dir.join(runtime))),
            None => Self::Disabled,
        }
    }

    #[cfg(feature = "spotify-public-trial")]
    fn live_reader(directory: &std::path::Path) -> SpotifyPublicReader {
        SpotifyPublicReader::live(
            directory.join("python.exe"),
            directory.join("spotify_playlist_reader.py"),
            Duration::from_secs(60),
        )
    }
}

struct Replacement {
    playlists: Vec<PlaylistId>,
    order: QueueOrder,
}

enum QueueOrder {
    Playlist,
    Shuffle { opening: Vec<TrackId> },
}

/// Recent stream links, filled by one batched extractor job, so Next, Back and nearby clicks skip the extractor wait.
#[derive(Default)]
struct StreamCache {
    /// Playable links, or removals so a skip needs no new request. Most recently used at the back.
    entries: VecDeque<(StreamKey, Instant, Result<ResolvedStream, SourceError>)>,
    job: Option<FetchJob>,
    recent: VecDeque<StreamKey>,
    /// Skip speculative failures until a new selection or playback start.
    failed: HashSet<StreamKey>,
    failed_matches: HashSet<TrackId>,
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct StreamKey {
    video: VideoId,
    offline: bool,
}

#[derive(PartialEq, Eq)]
enum Preload {
    Video(StreamKey),
    Recording(Track),
}

struct FetchJob {
    attempt: u64,
    /// Videos the job has not answered yet.
    pending: Vec<VideoId>,
    offline: bool,
    /// The first pending entries belong to the small starter batch.
    starter_count: usize,
    /// A load (generation, video) waiting for one of the pending videos.
    waiting: Option<(u64, StreamKey)>,
}

struct RecordingJob {
    attempt: u64,
    track: Track,
    waiting: Option<u64>,
}

impl StreamCache {
    /// A link younger than the age limit; using it makes it the most recent entry.
    fn take_fresh(
        &mut self,
        video: &StreamKey,
        now: Instant,
    ) -> Option<Result<ResolvedStream, SourceError>> {
        let index = self.entries.iter().position(|(id, ..)| id == video)?;
        let entry = self.entries.remove(index)?;
        if now.saturating_duration_since(entry.1) >= PREFETCH_MAX_AGE {
            return None;
        }
        let result = entry.2.clone();
        self.entries.push_back(entry);
        Some(result)
    }

    fn is_fresh(&self, video: &StreamKey, now: Instant) -> bool {
        self.entries.iter().any(|(id, fetched, _)| {
            id == video && now.saturating_duration_since(*fetched) < PREFETCH_MAX_AGE
        })
    }

    fn insert(
        &mut self,
        video: StreamKey,
        now: Instant,
        result: Result<ResolvedStream, SourceError>,
        protected: &[StreamKey],
    ) {
        self.forget(&video);
        self.entries.push_back((video, now, result));
        if self.entries.len() > CACHE_CAPACITY {
            let index = self
                .entries
                .iter()
                .position(|(id, ..)| !protected.contains(id))
                .unwrap_or(0);
            self.entries.remove(index);
        }
    }

    fn forget(&mut self, video: &StreamKey) {
        self.entries.retain(|(id, ..)| id != video);
    }
}

/// Media URLs stay valid for hours; refetch older links instead of loading an expired one.
const PREFETCH_MAX_AGE: Duration = Duration::from_secs(60 * 60);
/// YouTube entries after the wanted one that each fetch job also resolves.
const LOOKAHEAD: usize = 6;
const CACHE_CAPACITY: usize = 14;

/// Rows of a list that match its search text, as indices into the full list.
#[derive(Default)]
struct Filter {
    query: String,
    /// The list the rows were computed for; a new list or query recomputes them.
    source: Option<Rc<Vec<TrackId>>>,
    rows: Option<Rc<Vec<usize>>>,
}

impl Filter {
    fn search(&mut self, query: String) {
        self.query = query;
        self.source = None;
    }

    fn refresh(&mut self, ids: &Rc<Vec<TrackId>>, store: &Titles) {
        if self
            .source
            .as_ref()
            .is_some_and(|source| Rc::ptr_eq(source, ids))
        {
            return;
        }
        self.source = Some(ids.clone());
        let words: Vec<_> = fold(&self.query)
            .split_whitespace()
            .map(str::to_owned)
            .collect();
        self.rows = (!words.is_empty()).then(|| {
            let rows = ids.iter().enumerate().filter(|(_, id)| {
                let title = fold(&track_title(store, id));
                words.iter().all(|word| title.contains(word.as_str()))
            });
            Rc::new(rows.map(|(index, _)| index).collect())
        });
    }

    /// The full-list index behind a visible row.
    fn source_index(&self, row: usize) -> Option<usize> {
        self.rows
            .as_ref()
            .map_or(Some(row), |rows| rows.get(row).copied())
    }
}

/// Lowercase without Vietnamese or other accents, so "hon hop" finds "Hỗn hợp".
pub(crate) fn fold(text: &str) -> String {
    use unicode_normalization::{char::is_combining_mark, UnicodeNormalization};
    text.nfd()
        .filter(|c| !is_combining_mark(*c))
        .flat_map(char::to_lowercase)
        .map(|c| if c == 'đ' { 'd' } else { c })
        .collect()
}

type Titles = Rc<RefCell<Store>>;
/// Trusted local responses for the public playback fixture. A missing response
/// fails the operation without starting the live source.
#[derive(Default)]
pub struct PublicRecordingFixture {
    pub candidates: HashMap<TrackId, Result<Vec<Candidate>, SourceError>>,
    pub streams: HashMap<VideoId, Result<ResolvedStream, SourceError>>,
}

struct LoadTiming {
    generation: u64,
    requested_at: Instant,
    search_started: Option<Instant>,
    resolve_started: Option<Instant>,
    offset_ms: u64,
    restarted: bool,
    measured: bool,
}

pub struct Desktop {
    volume: u8,
    store: Titles,
    session: Session,
    recordings: Recordings,
    spotify: Option<SpotifyAuth>,
    public_spotify: PublicSpotifyImport,
    spotify_retry: Option<(Instant, Duration)>,
    public_recording_fixture: Option<PublicRecordingFixture>,
    connecting: Option<u64>,
    playlists: Vec<PlaylistRow>,
    tracks: Rc<Vec<TrackId>>,
    opening: Vec<TrackId>,
    queue: Rc<Vec<TrackId>>,
    queue_cursor: Option<usize>,
    resumable: bool,
    replacement: Option<Replacement>,
    prepared_shuffle: Option<Vec<TrackId>>,
    prepare_requested: bool,
    importing: Option<(u64, usize, Instant)>,
    last_attempt: u64,
    active_title: String,
    active_artist: String,
    stream_artist: String,
    /// Session playlist the current track comes from, if its name is known.
    active_playlist: Option<String>,
    status: Status,
    /// The last checkpoint failed; shown before every other message.
    save_error: Option<String>,
    exiting: bool,
    dirty: bool,
    /// Position and length of the loaded track; only the displayed second matters.
    progress: (u64, Option<u64>),
    seekable: bool,
    preparation_percent: u8,
    progress_changed: bool,
    timing: Option<File>,
    load_timing: Option<LoadTiming>,
    streams: StreamCache,
    recording_job: Option<RecordingJob>,
    track_filter: Filter,
    queue_filter: Filter,
}

/// Messages for the user. Information never hides an error.
#[derive(Default)]
struct Status {
    /// Only the newest, shown while there is no error.
    information: String,
    /// Why playback waits for Retry.
    playback: Option<String>,
    /// Why a queue did not start; resolved when one does.
    queue: Option<String>,
    /// Errors that only the user can dismiss, oldest first.
    others: Vec<String>,
}

impl Status {
    fn set(&mut self, message: Result<String, String>) {
        match message {
            Ok(text) => self.information = text,
            Err(text) => {
                self.others.retain(|other| *other != text);
                self.others.push(text);
            }
        }
    }

    fn error(&self) -> Option<&String> {
        let queue = self.queue.as_ref();
        self.playback.as_ref().or(queue).or(self.others.last())
    }

    /// Keeps `playback`, whose toast holds the Retry button.
    fn dismiss(&mut self, text: &str) {
        if self.information == text {
            self.information.clear();
        } else if self.queue.as_deref() == Some(text) {
            self.queue = None;
        } else {
            self.others.retain(|other| other != text);
        }
    }
}

impl Desktop {
    fn startup(store: Store, public_spotify: PublicSpotifyImport) -> Result<Self, StoreError> {
        let recordings = match public_spotify {
            #[cfg(any(test, feature = "spotify-public-trial"))]
            PublicSpotifyImport::Playback(_) => Recordings::with_public_extractor(),
            _ => Recordings::default(),
        };
        let mut desktop = Self::new(store, recordings)?;
        desktop.public_spotify = public_spotify;
        Ok(desktop)
    }

    pub fn new(store: Store, recordings: Recordings) -> Result<Self, StoreError> {
        let saved = store.resume()?;
        Ok(Self {
            volume: store.volume()?,
            store: Rc::new(RefCell::new(store)),
            session: Session::default(),
            recordings,
            spotify: None,
            public_spotify: PublicSpotifyImport::Disabled,
            spotify_retry: None,
            public_recording_fixture: None,
            connecting: None,
            // Row 0 is always the local Favourites list; it is ready at once and never imported.
            playlists: vec![PlaylistRow {
                id: Some(PlaylistId::Favourites),
                label: String::new(),
                selected: false,
                has_listing: true,
                state: ImportState::Ready {
                    available: 0,
                    unavailable: 0,
                },
            }],
            tracks: Rc::default(),
            opening: Vec::new(),
            queue: Rc::new(
                saved
                    .iter()
                    .flat_map(|s| s.entries.iter().map(|e| e.id.clone()))
                    .collect(),
            ),
            queue_cursor: saved.as_ref().map(|s| s.cursor),
            resumable: saved.is_some(),
            replacement: None,
            prepared_shuffle: None,
            prepare_requested: false,
            importing: None,
            last_attempt: 0,
            active_title: String::new(),
            active_artist: String::new(),
            stream_artist: String::new(),
            active_playlist: None,
            status: Status::default(),
            save_error: None,
            exiting: false,
            dirty: true,
            progress: (0, None),
            seekable: false,
            preparation_percent: 0,
            progress_changed: false,
            timing: None,
            load_timing: None,
            streams: StreamCache::default(),
            recording_job: None,
            track_filter: Filter::default(),
            queue_filter: Filter::default(),
        })
    }

    /// Enable the offline playlist reader for exactly one fixture ID.
    pub fn with_public_spotify_fixture(
        mut self,
        playlist_id: String,
        reader: SpotifyPublicReader,
    ) -> Self {
        self.public_spotify = PublicSpotifyImport::OnlyPlaylists {
            ids: vec![playlist_id],
            reader,
        };
        self
    }

    pub fn with_public_recording_fixture(mut self, fixture: PublicRecordingFixture) -> Self {
        self.recordings.enable_public_fixture();
        self.public_recording_fixture = Some(fixture);
        self
    }

    pub fn snapshot(&self) -> Option<&SessionSnapshot> {
        self.session.snapshot()
    }

    pub fn dispatch(&mut self, event: DesktopEvent, now: Instant) -> Vec<DesktopEffect> {
        let mut effects = Vec::new();
        if self.exiting
            && !matches!(
                &event,
                DesktopEvent::Timer
                    | DesktopEvent::Action(
                        UiAction::Exit | UiAction::Close | UiAction::RetryPlayback
                    )
            )
        {
            return effects;
        }
        self.dirty |= !matches!(
            &event,
            DesktopEvent::Timer
                | DesktopEvent::Player(
                    PlayerEvent::Progress { .. }
                        | PlayerEvent::Duration { .. }
                        | PlayerEvent::CachePercent { .. }
                        | PlayerEvent::Seekable { .. }
                )
        );
        match event {
            DesktopEvent::PrepareFirstShuffle => self.prepare_first_shuffle(now, &mut effects),
            DesktopEvent::Action(action) => self.action(action, now, &mut effects),
            DesktopEvent::ImportAccountFixture(key)
                if self.recordings.fixture_enabled() && crate::catalog::is_spotify_id(&key) =>
            {
                let id = PlaylistId::Spotify(key);
                self.submit_playlist(&id.provider_link(), id);
                self.refresh_selection(now, &mut effects);
                self.start_import(now, &mut effects);
            }
            DesktopEvent::Progress { attempt, row, read } if self.is_import(attempt, row) => {
                self.playlists[row].state = ImportState::Reading(read);
            }
            DesktopEvent::Imported {
                attempt,
                row,
                result,
            } if self.is_import(attempt, row) => {
                let (_, _, started) = self.importing.take().unwrap();
                self.record_time("import", attempt, now.saturating_duration_since(started));
                if let Some(delay) = result
                    .as_ref()
                    .err()
                    .and_then(|issue| issue.spotify_retry_after)
                {
                    self.spotify_retry = Some((now, delay));
                }
                self.finish_import(row, result);
                self.start_import(now, &mut effects);
            }
            DesktopEvent::Candidates { generation, result } => {
                self.complete_candidates(generation, result, now, &mut effects);
            }
            DesktopEvent::PreparedRecording { attempt, result } => {
                let Some(job) = self.recording_job.take_if(|job| job.attempt == attempt) else {
                    return effects;
                };
                if let Some(generation) = job.waiting {
                    if result.is_err() {
                        self.streams.failed_matches.insert(job.track.id);
                    }
                    self.complete_candidates(generation, result, now, &mut effects);
                } else if self
                    .preload_requests(now)
                    .iter()
                    .any(|(_, item)| matches!(item, Preload::Recording(track) if track.id == job.track.id))
                    && self
                        .recordings
                        .save_search(&job.track, true, result, &mut self.store.borrow_mut())
                        .is_err()
                {
                    self.streams.failed_matches.insert(job.track.id);
                }
                self.refill(now, &mut effects);
            }
            DesktopEvent::Stream { generation, result } => {
                self.complete_stream(generation, result, now, &mut effects);
            }
            DesktopEvent::Fetched {
                attempt,
                video,
                result,
            } => {
                let Some(job) = self
                    .streams
                    .job
                    .as_mut()
                    .filter(|job| job.attempt == attempt)
                else {
                    return effects;
                };
                let Some(index) = job.pending.iter().position(|id| id == &video) else {
                    return effects;
                };
                job.pending.remove(index);
                if index < job.starter_count {
                    job.starter_count -= 1;
                }
                let key = StreamKey {
                    video: video.clone(),
                    offline: job.offline,
                };
                let cached = matches!(result, Ok(_) | Err(SourceError::Removed(_)));
                if !cached {
                    self.streams.failed.insert(key.clone());
                }
                let waiting = job.waiting.take_if(|(_, id)| *id == key);
                if cached {
                    let protected = self.protected_videos();
                    self.streams
                        .insert(key.clone(), now, result.clone(), &protected);
                }
                match waiting {
                    Some((generation, _)) => {
                        self.complete_stream(generation, result, now, &mut effects);
                        self.prepare_requested |= self.can_shuffle();
                    }
                    None if !key.offline && matches!(result, Err(SourceError::Removed(_))) => {
                        // A Spotify match can point to a video absent from the YouTube catalogue.
                        let track = TrackId::YouTube(video);
                        let known = self
                            .store
                            .borrow()
                            .track(&track)
                            .is_ok_and(|row| row.is_some());
                        if known {
                            self.note_unavailable(&track, true);
                        }
                    }
                    None => {}
                }
            }
            DesktopEvent::FetchDone { attempt } => {
                if self
                    .streams
                    .job
                    .take_if(|job| job.attempt == attempt)
                    .is_some()
                {
                    self.refill(now, &mut effects);
                }
            }
            DesktopEvent::Connected { attempt, result } if self.connecting == Some(attempt) => {
                self.connecting = None;
                self.status.set(result.map(|_| {
                    "Spotify connected. Retry any Spotify imports that need authorization.".into()
                }));
            }
            DesktopEvent::Media(command) => {
                let input = match command {
                    MediaCommand::Play => Input::Play,
                    MediaCommand::Pause => Input::Pause,
                    MediaCommand::Next => Input::Next,
                    MediaCommand::Back => Input::Back,
                };
                self.update_session(input, now, &mut effects);
            }
            DesktopEvent::Player(event) => {
                let old_buffer = self.session.buffering_percent();
                self.measure_audio(&event, now);
                self.track_progress(&event);
                let started = matches!(event, PlayerEvent::PlaybackRestarted { generation }
                    if self.session.loaded_generation() == Some(generation));
                let input = match event {
                    PlayerEvent::Failed {
                        generation,
                        ref error,
                    } if error.may_refresh_stream() => {
                        self.forget_current_stream(generation);
                        Input::Failed {
                            generation,
                            cause: Failure::Expired(error.to_string()),
                        }
                    }
                    _ => Input::Player(event),
                };
                self.update_session(input, now, &mut effects);
                self.dirty |=
                    self.session.loading() && self.session.buffering_percent() != old_buffer;
                if started {
                    self.streams.failed.clear();
                    self.streams.failed_matches.clear();
                    if let Some(video) = self.current_stream_key() {
                        self.streams.recent.retain(|id| id != &video);
                        self.streams.recent.push_back(video);
                        while self.streams.recent.len() > 5 {
                            self.streams.recent.pop_front();
                        }
                    }
                    self.refill(now, &mut effects);
                }
            }
            DesktopEvent::SeekAccepted {
                generation,
                position_ms,
            } if self.session.loaded_generation() == Some(generation) => {
                self.progress.0 = position_ms;
                self.progress_changed = true;
                self.update_session(
                    Input::SeekAccepted {
                        generation,
                        position_ms,
                    },
                    now,
                    &mut effects,
                );
            }
            DesktopEvent::PlaybackFailure { generation, cause } => {
                if matches!(cause, Failure::Expired(_)) {
                    self.forget_current_stream(generation);
                }
                self.update_session(Input::Failed { generation, cause }, now, &mut effects);
            }
            DesktopEvent::Timer => {
                for row in &mut self.playlists {
                    if let ImportState::Failed(issue) = &mut row.state {
                        if issue.dismiss_at.is_some_and(|deadline| deadline <= now) {
                            issue.dismiss_at = None;
                            issue.message.clear();
                            self.dirty = true;
                        }
                    }
                }
                if self
                    .spotify_retry
                    .take_if(|(since, delay)| now.saturating_duration_since(*since) >= *delay)
                    .is_some()
                {
                    self.start_import(now, &mut effects);
                }
                self.update_session(Input::Timer, now, &mut effects);
                // A regular checkpoint has no effects and changes nothing on screen.
                self.dirty |= !effects.is_empty();
            }
            _ => {}
        }
        // Cheap unless the list or the search text changed.
        self.track_filter.refresh(&self.tracks, &self.store);
        self.queue_filter.refresh(&self.queue, &self.store);
        effects
    }

    fn action(&mut self, action: UiAction, now: Instant, effects: &mut Vec<DesktopEffect>) {
        match action {
            UiAction::SetVolume(percent) => {
                let percent = percent.min(100);
                if percent != self.volume {
                    self.volume = percent;
                    effects.push(DesktopEffect::SetVolume(percent));
                    if let Err(error) = self.store.borrow().set_volume(percent) {
                        self.status
                            .set(Err(format!("Could not save volume. {error}")));
                    }
                }
            }
            UiAction::Seek {
                generation,
                position_ms,
            } if self.seek_generation() == Some(generation) => {
                effects.push(DesktopEffect::Seek {
                    generation,
                    position_ms: position_ms.min(self.progress.1.unwrap()),
                });
            }
            UiAction::RecallLinks | UiAction::ForgetLink(_) => {
                let store = self.store.borrow();
                let result = match &action {
                    UiAction::ForgetLink(id) => store.forget_playlist_link(id),
                    _ => Ok(()),
                };
                if let Err(error) = result {
                    self.status
                        .set(Err(format!("Could not delete saved link. {error}")));
                    return;
                }
                match store.playlist_history().map(|mut links| {
                    links.retain(|link| {
                        matches!(
                            link.id,
                            PlaylistId::YouTube(_) | PlaylistId::SpotifyPublic(_)
                        ) || self.recordings.fixture_enabled()
                    });
                    links
                }) {
                    Ok(links) if links.is_empty() && matches!(action, UiAction::RecallLinks) => {
                        self.status.set(Ok("No saved playlist links yet.".into()))
                    }
                    Ok(links) => effects.push(DesktopEffect::ShowSavedLinks(links)),
                    Err(error) => self
                        .status
                        .set(Err(format!("Could not read saved playlist links. {error}"))),
                }
            }
            UiAction::Import(input) => {
                let mut submitted = Vec::new();
                for input in input.lines() {
                    if input.trim().is_empty() {
                        continue;
                    }
                    match parse_playlist(input) {
                        Ok(id) => {
                            if matches!(id, PlaylistId::YouTube(_)) {
                                submitted.push(id.clone());
                            }
                            self.submit_playlist(input.trim(), id);
                        }
                        Err(error) => {
                            let label = input.trim();
                            let issue = if matches!(
                                error.0,
                                crate::catalog::VIDEO_LINK_HINT
                                    | crate::catalog::SPOTIFY_PLAYLIST_LINK_HINT
                            ) {
                                ImportFailure::brief(error.0, now)
                            } else {
                                ImportFailure::invalid(error.0)
                            };
                            if let Some(row) = self
                                .playlists
                                .iter_mut()
                                .find(|row| row.id.is_none() && row.label == label)
                            {
                                row.state = ImportState::Failed(issue);
                            } else {
                                self.playlists.push(PlaylistRow {
                                    id: None,
                                    label: label.into(),
                                    selected: false,
                                    state: ImportState::Failed(issue),
                                    has_listing: false,
                                });
                            }
                        }
                    }
                }
                if !submitted.is_empty() {
                    if let Err(error) = self.store.borrow_mut().remember_playlists(&submitted) {
                        self.status
                            .set(Err(format!("Could not save playlist links. {error}")));
                    }
                }
                self.refresh_selection(now, effects);
                self.start_import(now, effects);
            }
            UiAction::TogglePlaylist(index) => {
                // An empty Favourites row cannot be selected.
                let empty = index == 0
                    && !self.playlists[0].selected
                    && self
                        .store
                        .borrow()
                        .favourites()
                        .map_or(true, |f| f.is_empty());
                if let Some(row) = self.playlists.get_mut(index).filter(|row| {
                    !empty && (row.selected || !matches!(&row.state, ImportState::Failed(issue) if !issue.retryable))
                }) {
                    row.selected = !row.selected;
                    self.refresh_selection(now, effects);
                }
            }
            UiAction::CancelImport(index) => {
                if let Some(row) = self.playlists.get_mut(index) {
                    if matches!(row.state, ImportState::Queued | ImportState::Reading(_)) {
                        row.state = ImportState::Cancelled;
                        if self.importing.is_some_and(|(_, row, _)| row == index) {
                            effects.push(DesktopEffect::CancelImport(
                                self.importing.take().unwrap().0,
                            ));
                        }
                        self.start_import(now, effects);
                    }
                }
            }
            UiAction::RetryImport(index) => {
                if let Some(row) = self.playlists.get_mut(index) {
                    if row.id.is_some()
                        && (matches!(&row.state, ImportState::Failed(issue) if issue.retryable)
                            || matches!(row.state, ImportState::Cancelled))
                    {
                        row.state = ImportState::Queued;
                        self.start_import(now, effects);
                    }
                }
            }
            UiAction::ToggleFavourite => {
                if let Some(id) = self.current_track().cloned() {
                    self.toggle_favourite(&id, now, effects);
                }
            }
            UiAction::ToggleFavouriteTrack(row) => {
                let index = self.track_filter.source_index(row);
                if let Some(id) = index.and_then(|index| self.tracks.get(index)).cloned() {
                    self.toggle_favourite(&id, now, effects);
                }
            }
            UiAction::ToggleFavouriteQueueRow(row) => {
                let index = self.queue_filter.source_index(row);
                if let Some(id) = index.and_then(|index| self.queue.get(index)).cloned() {
                    self.toggle_favourite(&id, now, effects);
                }
            }
            UiAction::OpenOnYouTube => {
                if let Some(video) = self.current_video() {
                    effects.push(DesktopEffect::OpenUrl(format!(
                        "https://www.youtube.com/watch?v={}",
                        video.0
                    )));
                }
            }
            UiAction::SearchTracks(query) => self.track_filter.search(query),
            UiAction::SearchQueue(query) => self.queue_filter.search(query),
            UiAction::AddOpening(row) => {
                if let Some(id) = self
                    .track_filter
                    .source_index(row)
                    .and_then(|index| self.tracks.get(index))
                    .filter(|id| !self.opening.contains(id))
                {
                    self.opening.push(id.clone());
                    self.cancel_replacement(now, effects);
                }
            }
            UiAction::RemoveOpening(index) if index < self.opening.len() => {
                self.opening.remove(index);
                self.cancel_replacement(now, effects);
            }
            UiAction::MoveOpeningUp(index) if index > 0 && index < self.opening.len() => {
                self.opening.swap(index, index - 1);
                self.cancel_replacement(now, effects);
            }
            UiAction::MoveOpeningDown(index) if index < self.opening.len().saturating_sub(1) => {
                self.opening.swap(index, index + 1);
                self.cancel_replacement(now, effects);
            }
            UiAction::PlayInOrder | UiAction::Shuffle if self.can_shuffle() => {
                self.replacement = Some(Replacement {
                    playlists: self
                        .playlists
                        .iter()
                        .filter(|row| row.selected)
                        .filter_map(|row| row.id.clone())
                        .collect(),
                    order: if action == UiAction::Shuffle {
                        QueueOrder::Shuffle {
                            opening: self.opening.clone(),
                        }
                    } else {
                        QueueOrder::Playlist
                    },
                });
                self.update_session(Input::PrepareReplacement, now, effects);
            }
            UiAction::PlayQueueRow(row) => {
                if let Some(index) = self
                    .queue_filter
                    .source_index(row)
                    .filter(|i| *i < self.queue.len())
                {
                    self.cancel_replacement(now, effects);
                    if self.snapshot().is_some() {
                        self.update_session(Input::PlayAt(index), now, effects);
                    } else {
                        self.resume(Some(index), now, effects);
                    }
                }
            }
            UiAction::Resume if self.snapshot().is_none() => self.resume(None, now, effects),
            UiAction::PlayPause => {
                let command = if self.session.play_requested() {
                    Input::Pause
                } else {
                    Input::Play
                };
                self.update_session(command, now, effects);
            }
            UiAction::Next => self.update_session(Input::Next, now, effects),
            UiAction::Back => self.update_session(Input::Back, now, effects),
            UiAction::Replay => self.update_session(Input::ReplayOrder, now, effects),
            UiAction::RetryPlayback => self.update_session(Input::Retry, now, effects),
            UiAction::DismissStatus(text) => self.status.dismiss(&text),
            UiAction::Close => {
                // The next window opens with empty search fields.
                self.track_filter.search(String::new());
                self.queue_filter.search(String::new());
                effects.push(DesktopEffect::Close);
            }
            UiAction::Exit => {
                if !self.exiting {
                    self.exiting = true;
                    if let Some((attempt, _, _)) = self.importing.take() {
                        effects.push(DesktopEffect::CancelImport(attempt));
                    }
                    effects.push(DesktopEffect::CancelConnect);
                }
                self.update_session(Input::Exit, now, effects);
            }
            UiAction::ConnectSpotify if self.spotify.is_some() && self.connecting.is_none() => {
                self.last_attempt += 1;
                self.connecting = Some(self.last_attempt);
                self.status
                    .set(Ok("Complete Spotify authorization in your browser.".into()));
                effects.push(DesktopEffect::Connect(self.last_attempt));
            }
            UiAction::DisconnectSpotify if self.spotify.is_some() => {
                self.disconnect_spotify(now, effects)
            }
            UiAction::DismissReview(track, public) => {
                match self
                    .recordings
                    .dismiss(&track, public, &mut self.store.borrow_mut())
                {
                    Ok(()) if public => {
                        // Don't recreate the row on the next idle refill. Explicit playback
                        // still resolves it, and advancing the session re-enables preload.
                        self.streams.failed_matches.insert(track);
                    }
                    Ok(()) => {}
                    Err(error) => self.status.set(Err(failure_message(error))),
                }
            }
            UiAction::DismissUnavailable(track @ TrackId::YouTube(_)) => {
                self.note_unavailable(&track, false);
                if let TrackId::YouTube(video) = track {
                    let key = self.stream_key(video, false);
                    self.streams.forget(&key);
                    self.streams.failed.insert(key);
                }
            }
            UiAction::ForgetRecording(track, public, video) => {
                let result =
                    self.recordings
                        .forget(&track, public, &video, &mut self.store.borrow_mut());
                match result {
                    Ok(true) => {
                        if public {
                            self.streams.failed_matches.insert(track);
                        }
                        self.status.set(Ok(
                            "Saved recording removed. This track will be matched again when it loads."
                                .into(),
                        ));
                    }
                    Ok(false) => {}
                    Err(error) => self.status.set(Err(failure_message(error))),
                }
            }
            UiAction::ConfirmRecording(track, public, video) => {
                let result = self.recordings.confirm_scoped(
                    &track,
                    public,
                    video,
                    &mut self.store.borrow_mut(),
                );
                self.status.set(
                    result
                        .map(|()| "Recording saved for the next time this track loads.".into())
                        .map_err(failure_message),
                );
            }
            _ => {}
        }
    }

    fn current_track(&self) -> Option<&TrackId> {
        self.current_entry().map(|entry| &entry.id)
    }

    fn current_entry(&self) -> Option<&crate::store::SessionEntry> {
        let session = self.snapshot()?;
        session.entries.get(session.cursor)
    }

    fn refresh_active_playlist(&mut self) {
        self.active_playlist =
            self.snapshot()
                .zip(self.current_track())
                .and_then(|(session, track)| {
                    let store = self.store.borrow();
                    store.playlist_name(&session.playlists, track).ok()?
                });
    }

    fn subtitle(&self) -> String {
        let Some(session) = self.snapshot().filter(|s| s.cursor < s.entries.len()) else {
            return String::new();
        };
        let position = format!("{} of {}", session.cursor + 1, session.entries.len());
        match &self.active_playlist {
            Some(name) => format!("{name} · {position}"),
            None => position,
        }
    }

    fn current_video(&self) -> Option<VideoId> {
        if self.session.loaded_generation().is_some() {
            return self.snapshot()?.video_id.clone();
        }
        let entry = self.current_entry()?;
        self.recordings
            .video(&entry.id, entry.spotify_public, &self.store.borrow())
    }

    fn toggle_favourite(&mut self, id: &TrackId, now: Instant, effects: &mut Vec<DesktopEffect>) {
        let result = {
            let store = self.store.borrow();
            store
                .is_favourite(id)
                .and_then(|on| store.set_favourite(id, !on))
                .and_then(|()| store.favourites())
        };
        match result {
            // A selected Favourites row lists the hearted tracks, so it changes with them.
            Ok(favourites) if self.playlists[0].selected => {
                self.playlists[0].selected = !favourites.is_empty();
                self.refresh_selection(now, effects);
            }
            Ok(_) => {}
            Err(error) => self
                .status
                .set(Err(format!("Could not save the favourite. {error}"))),
        }
        self.refresh_active_playlist();
    }

    fn is_import(&self, attempt: u64, row: usize) -> bool {
        self.importing
            .is_some_and(|(current, index, _)| (current, index) == (attempt, row))
    }

    fn submit_playlist(&mut self, label: &str, id: PlaylistId) {
        let public = matches!(id, PlaylistId::SpotifyPublic(_));
        let selected = match &id {
            PlaylistId::SpotifyPublic(key) => self.public_spotify.reader(key).is_some(),
            _ => true,
        };
        let initial_state = if selected {
            ImportState::Queued
        } else {
            ImportState::Failed(ImportFailure::invalid(ImportFailure::SPOTIFY_UNAVAILABLE))
        };
        if let Some(row) = self
            .playlists
            .iter_mut()
            .find(|row| row.id.as_ref() == Some(&id))
        {
            if !public || !row.has_listing {
                row.selected = selected;
            }
            if matches!(row.state, ImportState::Failed(_) | ImportState::Cancelled)
                || public && matches!(row.state, ImportState::Ready { .. })
            {
                row.state = initial_state;
            }
        } else {
            self.playlists.push(PlaylistRow {
                label: label.into(),
                id: Some(id),
                selected,
                state: initial_state,
                has_listing: false,
            });
        }
    }

    fn start_import(&mut self, now: Instant, effects: &mut Vec<DesktopEffect>) {
        if !self.exiting && self.importing.is_none() {
            let can_read_spotify = !self
                .spotify_retry
                .is_some_and(|(since, delay)| now.saturating_duration_since(since) < delay);
            if let Some((row, playlist)) =
                self.playlists.iter_mut().enumerate().find(|(_, playlist)| {
                    matches!(playlist.state, ImportState::Queued)
                        && (can_read_spotify
                            || !matches!(playlist.id, Some(PlaylistId::SpotifyPublic(_))))
                })
            {
                self.last_attempt += 1;
                playlist.state = ImportState::Reading(0);
                self.importing = Some((self.last_attempt, row, now));
                effects.push(DesktopEffect::Import {
                    attempt: self.last_attempt,
                    row,
                    id: playlist.id.clone().unwrap(),
                });
            }
        }
    }

    fn spotify_retry_deadline(&self, now: Instant) -> Option<Instant> {
        let (since, delay) = self.spotify_retry?;
        if self.exiting
            || self.importing.is_some()
            || !self.playlists.iter().any(|playlist| {
                matches!(playlist.state, ImportState::Queued)
                    && matches!(playlist.id, Some(PlaylistId::SpotifyPublic(_)))
            })
        {
            return None;
        }
        since.checked_add(delay).or_else(|| {
            // Wake at one-day intervals if the full deadline cannot fit in Instant.
            // The importer still checks the full elapsed-time cooldown.
            const RECHECK_SECONDS: u64 = 24 * 60 * 60;
            let elapsed = now.saturating_duration_since(since).as_secs();
            let next = elapsed.checked_add(RECHECK_SECONDS - elapsed % RECHECK_SECONDS)?;
            since.checked_add(Duration::from_secs(next))
        })
    }

    fn finish_import(
        &mut self,
        row: usize,
        result: Result<(Option<String>, Listing), ImportFailure>,
    ) {
        let playlist = &mut self.playlists[row];
        let was_selected = playlist.selected;
        let result = result.and_then(|(account, listing)| {
            if playlist.id.as_ref() != Some(&listing.id) {
                return Err(ImportFailure::from(
                    "Unexpected playlist. Retry import.".to_owned(),
                ));
            }
            let saved = match (&listing.id, account) {
                (PlaylistId::SpotifyPublic(_), None) => self
                    .store
                    .borrow_mut()
                    .save_public_spotify_listing(&listing)
                    .map(|_| ()),
                (_, Some(account)) => self
                    .store
                    .borrow_mut()
                    .save_spotify_listing(&account, &listing),
                (_, None) => self.store.borrow_mut().save_listing(&listing),
            };
            saved.map_err(|error| error.to_string())?;
            playlist.label = listing.title;
            playlist.has_listing = true;
            Ok(ImportState::Ready {
                available: listing.tracks.len(),
                unavailable: listing.unavailable,
            })
        });
        playlist.state = result.unwrap_or_else(|issue| {
            if !issue.retryable && !playlist.has_listing {
                playlist.selected = false;
            }
            ImportState::Failed(issue)
        });
        if was_selected {
            self.refresh_tracks();
        }
        self.refresh_active_playlist();
    }

    fn refresh_selection(&mut self, now: Instant, effects: &mut Vec<DesktopEffect>) {
        self.cancel_replacement(now, effects);
        self.refresh_tracks();
    }

    fn refresh_tracks(&mut self) {
        self.streams.failed.clear();
        self.streams.failed_matches.clear();
        self.prepared_shuffle = None;
        self.prepare_requested = true;
        let finished: Vec<_> = self
            .playlists
            .iter()
            .filter(|row| row.selected && row.has_listing)
            .filter_map(|row| row.id.clone())
            .collect();
        match self.store.borrow().weighted_tracks(&finished) {
            Ok(tracks) => {
                self.tracks = Rc::new(tracks.into_iter().map(|track| track.id).collect());
                let valid: HashSet<_> = self.tracks.iter().collect();
                self.opening.retain(|id| valid.contains(id));
            }
            Err(error) => {
                self.tracks = Rc::default();
                self.status
                    .set(Err(format!("Could not read the imported tracks. {error}")));
            }
        }
    }

    fn can_shuffle(&self) -> bool {
        !self.exiting
            && self.replacement.is_none()
            && !self.tracks.is_empty()
            && self
                .playlists
                .iter()
                .filter(|row| row.selected)
                .all(|row| matches!(row.state, ImportState::Ready { .. }))
    }

    fn cancel_replacement(&mut self, now: Instant, effects: &mut Vec<DesktopEffect>) {
        self.prepare_requested = true;
        if self.replacement.take().is_some() {
            self.update_session(Input::CancelReplacement, now, effects);
        }
    }

    fn disconnect_spotify(&mut self, now: Instant, effects: &mut Vec<DesktopEffect>) {
        let Some(spotify) = &self.spotify else {
            self.status.set(Err(
                "Configure the Spotify client ID to disconnect its credentials.".into(),
            ));
            return;
        };
        if let Some((attempt, row, _)) = self.importing {
            if matches!(self.playlists[row].id, Some(PlaylistId::Spotify(_))) {
                self.importing = None;
                effects.push(DesktopEffect::CancelImport(attempt));
            }
        }
        self.connecting = None;
        effects.push(DesktopEffect::CancelConnect);
        self.recordings.disconnect();
        let result = spotify.disconnect_saved_account(&mut self.store.borrow_mut());
        self.status.set(
            result
                .map(|_| "Spotify disconnected.".into())
                .map_err(|error| error.to_string()),
        );
        if self
            .store
            .borrow()
            .spotify_account()
            .is_ok_and(|account| account.is_none())
        {
            for row in &mut self.playlists {
                if matches!(row.id, Some(PlaylistId::Spotify(_))) {
                    row.selected = false;
                    row.state = ImportState::Cancelled;
                    row.has_listing = false;
                }
            }
            let saved = self.store.borrow().resume();
            if matches!(saved, Ok(None)) {
                self.resumable = false;
                self.update_session(Input::Discard, now, effects);
                self.queue = Rc::default();
                self.queue_cursor = None;
            }
            self.refresh_selection(now, effects);
        }
        self.start_import(now, effects);
    }

    fn resume(&mut self, index: Option<usize>, now: Instant, effects: &mut Vec<DesktopEffect>) {
        let saved = self.store.borrow().resume();
        match saved {
            Ok(Some(saved)) => {
                let input = match index {
                    Some(index) => Input::ResumeAt(saved, index),
                    None => Input::Resume(saved),
                };
                self.update_session(input, now, effects);
            }
            Ok(None) => self.status.set(Ok("No saved queue".into())),
            Err(error) => self.status.queue = Some(format!("Could not restore the queue. {error}")),
        }
    }

    fn update_session(&mut self, input: Input, now: Instant, output: &mut Vec<DesktopEffect>) {
        let before = self.snapshot().map(|s| (s.session_id, s.cursor));
        let counted = |s: &SessionSnapshot| s.entries.get(s.cursor).is_some_and(|e| e.counted);
        let was_counted = self.snapshot().is_some_and(counted);
        let mut pending: VecDeque<_> = self.session.dispatch(input, now).into();
        while let Some(effect) = pending.pop_front() {
            let reply = match effect {
                Effect::Cancel { generation } => {
                    self.progress_changed |= self.seekable;
                    self.seekable = false;
                    self.recordings.cancel(generation);
                    self.load_timing = None;
                    // Keep the fetch job running; its links may still serve a later load.
                    if let Some(job) = &mut self.streams.job {
                        job.waiting.take_if(|(waiting, _)| *waiting == generation);
                    }
                    if let Some(job) = &mut self.recording_job {
                        job.waiting.take_if(|waiting| *waiting == generation);
                    }
                    output.push(DesktopEffect::Cancel(generation));
                    None
                }
                Effect::Resolve { generation, track } => {
                    self.stream_artist.clear();
                    // Milestones for a stream with no total byte count: queue entry,
                    // matched video, stream URL, then mpv readiness.
                    self.preparation_percent = 25;
                    self.load_timing = self.timing.as_ref().map(|_| LoadTiming {
                        generation,
                        requested_at: now,
                        search_started: None,
                        resolve_started: None,
                        offset_ms: 0,
                        restarted: false,
                        measured: false,
                    });
                    let public = self
                        .current_entry()
                        .is_some_and(|entry| entry.spotify_public);
                    let lookup = self.recordings.begin_scoped(
                        generation,
                        track,
                        public,
                        &self.store.borrow(),
                    );
                    match lookup {
                        Ok(Lookup::Video(video)) => {
                            let key = self.stream_key(video, public);
                            self.request_stream(generation, key, now, output)
                        }
                        Ok(Lookup::Search(track)) => {
                            if let Some(timing) = &mut self.load_timing {
                                timing.search_started = Some(now);
                            }
                            if public {
                                if let Some(job) = self
                                    .recording_job
                                    .as_mut()
                                    .filter(|job| job.track.id == track.id)
                                {
                                    job.waiting = Some(generation);
                                } else {
                                    self.cancel_fetch(output);
                                    self.start_recording(track, Some(generation), output);
                                }
                            } else {
                                self.cancel_fetch(output);
                                output.push(DesktopEffect::Search {
                                    generation,
                                    track,
                                    public,
                                });
                            }
                            None
                        }
                        Err(cause) => Some(Input::Failed { generation, cause }),
                    }
                }
                Effect::Load {
                    generation,
                    stream,
                    offset_ms,
                    paused,
                } => {
                    if let Some(timing) = &mut self.load_timing {
                        timing.offset_ms = offset_ms;
                    }
                    self.stream_artist.clone_from(&stream.artist);
                    self.dirty = true;
                    self.preparation_percent = 75;
                    self.progress = (0, None);
                    self.seekable = false;
                    self.progress_changed = true;
                    output.push(DesktopEffect::Load {
                        generation,
                        stream,
                        offset_ms,
                        paused,
                    });
                    None
                }
                Effect::SetPaused(paused) => {
                    output.push(DesktopEffect::SetPaused(paused));
                    None
                }
                Effect::Checkpoint { id, value } => {
                    let result = self
                        .store
                        .borrow_mut()
                        .checkpoint(&value)
                        .map_err(|error| error.to_string());
                    // Player progress alone does not ask for a render.
                    self.dirty |= result.is_err() || self.save_error.is_some();
                    self.save_error = result.as_ref().err().cloned();
                    Some(Input::Saved { id, result })
                }
                Effect::ReplacementReady => self
                    .replacement
                    .take()
                    .and_then(|replacement| self.replace_queue(replacement)),
                Effect::Replay { session_id } => {
                    let replay = self
                        .snapshot()
                        .filter(|saved| saved.session_id == session_id)
                        .map(|saved| {
                            (
                                saved.playlists.clone(),
                                saved
                                    .entries
                                    .iter()
                                    .map(|entry| entry.id.clone())
                                    .collect::<Vec<_>>(),
                                saved
                                    .entries
                                    .iter()
                                    .take_while(|entry| entry.pinned)
                                    .count(),
                            )
                        });
                    replay.and_then(|(playlists, order, pinned)| {
                        self.commit(&playlists, &order, pinned)
                    })
                }
                Effect::Status(reason) => {
                    if self.session.waiting_for_retry() {
                        self.status.playback = Some(reason);
                    } else if self.snapshot().is_none() {
                        // The saved queue was refused.
                        self.status.queue = Some(reason);
                    } else {
                        // Playback goes on by itself.
                        self.status.information = reason;
                    }
                    None
                }
                Effect::Shutdown => {
                    output.push(DesktopEffect::Shutdown);
                    None
                }
                Effect::Schedule(_) => None,
            };
            if let Some(reply) = reply {
                let saved = matches!(reply, Input::Saved { .. });
                for effect in self.session.dispatch(reply, now) {
                    match effect {
                        // The answer to a failed checkpoint; resolved by the next good one.
                        Effect::Status(reason) if saved => self.save_error = Some(reason),
                        effect => pending.push_back(effect),
                    }
                }
            }
        }
        // The rows show the new number of plays.
        self.dirty |= !was_counted && self.snapshot().is_some_and(counted);
        if !self.session.waiting_for_retry() {
            self.status.playback = None;
        }
        // A queue that plays again makes this outdated.
        if self.status.information.starts_with("Queue finished")
            && self.snapshot().is_some_and(|saved| !saved.finished)
        {
            self.status.information.clear();
        }
        let after = self.snapshot().map(|s| (s.session_id, s.cursor));
        if before.map(|(id, _)| id) != after.map(|(id, _)| id) {
            self.queue = Rc::new(
                self.snapshot()
                    .iter()
                    .flat_map(|s| s.entries.iter().map(|entry| entry.id.clone()))
                    .collect(),
            );
            self.resumable = after.is_some();
            if after.is_some() {
                self.status.queue = None;
            }
        }
        if before != after {
            self.progress = (0, None);
            self.progress_changed = true;
            self.queue_cursor = after.map(|(_, cursor)| cursor);
            (self.active_title, self.active_artist) = self
                .queue_cursor
                .and_then(|index| self.queue.get(index))
                .map(|id| {
                    self.store.borrow().track(id).ok().flatten().map_or_else(
                        || (track_key(id).into(), String::new()),
                        |track| (track.title, track.artists.join(", ")),
                    )
                })
                .unwrap_or_default();
            self.refresh_active_playlist();
            self.dirty = true;
        }
    }

    fn stream_key(&self, video: VideoId, public: bool) -> StreamKey {
        // A fixture response for the same recording can serve either catalog.
        // Keep live links isolated if the fixture has no response for the video.
        let offline = (public && !self.recordings.uses_public_extractor())
            || self
                .public_recording_fixture
                .as_ref()
                .is_some_and(|fixture| fixture.streams.contains_key(&video));
        StreamKey { video, offline }
    }

    fn current_stream_key(&self) -> Option<StreamKey> {
        Some(self.stream_key(self.current_video()?, self.current_entry()?.spotify_public))
    }

    fn request_stream(
        &mut self,
        generation: u64,
        key: StreamKey,
        now: Instant,
        effects: &mut Vec<DesktopEffect>,
    ) -> Option<Input> {
        self.preparation_percent = 50;
        if let Some(result) = self.streams.take_fresh(&key, now) {
            return self.finish_stream(generation, result);
        }
        if let Some(timing) = &mut self.load_timing {
            timing.resolve_started = Some(now);
        }
        let waiting = Some((generation, key.clone()));
        if let Some(job) = self.streams.job.as_mut().filter(|job| {
            job.offline == key.offline
                && job
                    .pending
                    .iter()
                    .take(job.starter_count.max(1))
                    .any(|id| id == &key.video)
        }) {
            job.waiting = waiting;
        } else {
            self.cancel_fetch(effects);
            self.start_fetch(waiting, now, effects);
        }
        None
    }

    fn complete_candidates(
        &mut self,
        generation: u64,
        result: Result<Vec<Candidate>, SourceError>,
        now: Instant,
        effects: &mut Vec<DesktopEffect>,
    ) {
        if let Some(started) = self
            .load_timing
            .as_ref()
            .filter(|timing| timing.generation == generation)
            .and_then(|timing| timing.search_started)
        {
            self.record_time(
                "candidate_search",
                generation,
                now.saturating_duration_since(started),
            );
        }
        let result =
            self.recordings
                .complete_search(generation, result, &mut self.store.borrow_mut());
        match result {
            Some(Ok(video))
                if self
                    .current_entry()
                    .is_some_and(|entry| entry.spotify_public) =>
            {
                let key = self.stream_key(video, true);
                if let Some(input) = self.request_stream(generation, key, now, effects) {
                    self.update_session(input, now, effects);
                }
            }
            Some(Ok(video)) => {
                self.preparation_percent = 50;
                if let Some(timing) = &mut self.load_timing {
                    timing.resolve_started = Some(now);
                }
                effects.push(DesktopEffect::Resolve {
                    generation,
                    video,
                    public: false,
                });
            }
            Some(Err(cause)) => {
                self.update_session(Input::Failed { generation, cause }, now, effects)
            }
            None => {}
        }
    }

    fn complete_stream(
        &mut self,
        generation: u64,
        result: Result<ResolvedStream, SourceError>,
        now: Instant,
        effects: &mut Vec<DesktopEffect>,
    ) {
        if let Some(started) = self
            .load_timing
            .as_ref()
            .filter(|timing| timing.generation == generation)
            .and_then(|timing| timing.resolve_started)
        {
            self.record_time(
                "resolve",
                generation,
                now.saturating_duration_since(started),
            );
        }
        if let Some(input) = self.finish_stream(generation, result) {
            self.update_session(input, now, effects);
        }
    }

    /// Hand a resolution to the session and keep the unavailable list in step with it.
    fn finish_stream(
        &mut self,
        generation: u64,
        result: Result<ResolvedStream, SourceError>,
    ) -> Option<Input> {
        let current = self
            .snapshot()
            .and_then(|saved| saved.entries.get(saved.cursor))
            .map(|entry| entry.id.clone());
        let result =
            self.recordings
                .complete_stream(generation, result, &mut self.store.borrow_mut())?;
        // Spotify entries have their own review list; only catalog YouTube tracks go here.
        if let Some(track @ TrackId::YouTube(_)) = &current {
            match &result {
                Ok(_) => self.note_unavailable(track, false),
                Err(Failure::Removed(_)) => self.note_unavailable(track, true),
                Err(_) => {}
            }
        }
        Some(Input::Resolved { generation, result })
    }

    fn note_unavailable(&mut self, track: &TrackId, unavailable: bool) {
        let mut store = self.store.borrow_mut();
        let saved = if unavailable {
            store.mark_unavailable(track)
        } else {
            store.clear_unavailable(track)
        };
        drop(store);
        if let Err(error) = saved {
            self.status.set(Err(format!(
                "Could not update the unavailable list. {error}"
            )));
        }
        self.dirty = true;
    }

    fn preload_requests(&self, now: Instant) -> Vec<(bool, Preload)> {
        let store = self.store.borrow();
        let mut requests = Vec::new();
        for (starter, id, public) in self
            .starters()
            .into_iter()
            .map(|id| (true, id, self.is_public_starter(id, &store)))
            .chain(
                self.ahead()
                    .map(|entry| (false, &entry.id, entry.spotify_public)),
            )
        {
            if !public && !matches!(id, TrackId::YouTube(_)) {
                continue;
            }
            let request = match self.recordings.lookup_scoped(id, public, &store) {
                Ok(Lookup::Video(video)) => {
                    let key = self.stream_key(video, public);
                    if self.streams.is_fresh(&key, now) || self.streams.failed.contains(&key) {
                        continue;
                    }
                    Preload::Video(key)
                }
                Ok(Lookup::Search(track)) if !self.streams.failed_matches.contains(id) => {
                    Preload::Recording(track)
                }
                _ => continue,
            };
            if !requests.iter().any(|(_, pending)| *pending == request) {
                requests.push((starter, request));
            }
        }
        requests
    }

    fn start_recording(
        &mut self,
        track: Track,
        waiting: Option<u64>,
        effects: &mut Vec<DesktopEffect>,
    ) {
        self.last_attempt += 1;
        let attempt = self.last_attempt;
        self.recording_job = Some(RecordingJob {
            attempt,
            track: track.clone(),
            waiting,
        });
        effects.push(DesktopEffect::PrepareRecording { attempt, track });
    }

    fn start_fetch(
        &mut self,
        waiting: Option<(u64, StreamKey)>,
        now: Instant,
        effects: &mut Vec<DesktopEffect>,
    ) {
        let mut requests = self.preload_requests(now).into_iter();
        let (starter, first) = match &waiting {
            Some((_, key)) => (true, Preload::Video(key.clone())),
            None => match requests.next() {
                Some(request) => request,
                None => return,
            },
        };
        let key = match first {
            Preload::Recording(track) => {
                self.start_recording(track, None, effects);
                return;
            }
            Preload::Video(key) => key,
        };
        let offline = key.offline;
        let mut videos = vec![key.video];
        let mut starter_count = usize::from(starter);
        for (starter, request) in requests {
            // Preserve request order when the next task needs different source work.
            let Preload::Video(key) = request else {
                break;
            };
            if key.offline != offline {
                break;
            }
            if !videos.contains(&key.video) {
                videos.push(key.video);
                starter_count += usize::from(starter);
            }
        }
        self.last_attempt += 1;
        let attempt = self.last_attempt;
        self.streams.job = Some(FetchJob {
            attempt,
            pending: videos.clone(),
            offline,
            starter_count,
            waiting,
        });
        effects.push(if offline {
            DesktopEffect::FetchPublic { attempt, videos }
        } else {
            DesktopEffect::Fetch { attempt, videos }
        });
    }

    /// Fetch the uncached entries just ahead, unless a job is already running.
    fn refill(&mut self, now: Instant, effects: &mut Vec<DesktopEffect>) {
        if self.streams.job.is_none() && self.recording_job.is_none() {
            self.start_fetch(None, now, effects);
        }
    }

    fn cancel_fetch(&mut self, effects: &mut Vec<DesktopEffect>) {
        let recording = self.recording_job.take();
        if self.streams.job.take().is_some()
            || (recording.is_some() && self.recordings.uses_public_extractor())
        {
            effects.push(DesktopEffect::CancelFetch);
        }
    }

    /// Drop the playing entry's link after the player refused it, so the retry fetches a new one.
    fn forget_current_stream(&mut self, generation: u64) {
        if self.session.loaded_generation() != Some(generation) {
            return;
        }
        if let Some(video) = self.current_stream_key() {
            self.streams.forget(&video);
        }
    }

    fn starters(&self) -> Vec<&TrackId> {
        let mut tracks = Vec::new();
        if self.can_shuffle() {
            let ordinary = self
                .prepared_shuffle
                .as_ref()
                .and_then(|order| order.first());
            for track in [
                self.opening.first().or(ordinary),
                self.tracks.first(),
                ordinary,
            ]
            .into_iter()
            .flatten()
            {
                if !tracks.contains(&track) {
                    tracks.push(track);
                }
            }
        }
        tracks
    }

    fn ahead(&self) -> impl Iterator<Item = &crate::store::SessionEntry> {
        self.snapshot()
            .filter(|saved| !saved.finished)
            .into_iter()
            .flat_map(|saved| saved.entries.iter().skip(saved.cursor + 1).take(LOOKAHEAD))
    }

    fn is_public_starter(&self, track: &TrackId, store: &Store) -> bool {
        (self.public_recording_fixture.is_some() || self.recordings.uses_public_extractor())
            && self
                .playlists
                .iter()
                .filter(|row| row.selected)
                .filter_map(|row| row.id.as_ref())
                .any(|playlist| {
                    store
                        .playlist_has_public_track(playlist, track)
                        .unwrap_or(false)
                })
    }

    fn protected_videos(&self) -> Vec<StreamKey> {
        let store = self.store.borrow();
        let known = |track, public| {
            self.recordings
                .video(track, public, &store)
                .map(|video| self.stream_key(video, public))
        };
        let mut videos: Vec<_> = self
            .starters()
            .into_iter()
            .filter_map(|track| known(track, self.is_public_starter(track, &store)))
            .collect();
        let current = self.current_stream_key();
        videos.extend(
            self.streams
                .recent
                .iter()
                .rev()
                .filter(|id| Some(*id) != current.as_ref())
                .take(4)
                .cloned(),
        );
        videos.extend(current);
        videos.extend(
            self.ahead()
                .filter_map(|entry| known(&entry.id, entry.spotify_public)),
        );
        videos
    }

    fn prepare_first_shuffle(&mut self, now: Instant, effects: &mut Vec<DesktopEffect>) {
        if !std::mem::take(&mut self.prepare_requested) || self.exiting {
            return;
        }
        if self.can_shuffle() && self.prepared_shuffle.is_none() {
            let selected: Vec<_> = self
                .playlists
                .iter()
                .filter(|row| row.selected)
                .filter_map(|row| row.id.clone())
                .collect();
            if let Ok(tracks) = self.store.borrow().weighted_tracks(&selected) {
                self.prepared_shuffle = random_order(&tracks, &[]).ok();
            }
        }
        let requests = self.preload_requests(now);
        let starter = requests
            .iter()
            .find_map(|(starter, item)| starter.then_some(item));
        if self.recording_job.as_ref().is_some_and(|job| {
            job.waiting.is_none()
                && !matches!(requests.first(), Some((_, Preload::Recording(track))) if track.id == job.track.id)
        }) {
            self.cancel_fetch(effects);
        }
        if self.streams.job.as_ref().is_some_and(|job| {
            job.waiting.is_none()
                && !job.pending.is_empty()
                && match starter {
                    Some(Preload::Recording(_)) => true,
                    Some(Preload::Video(key)) => job.offline != key.offline
                        || !job.pending.iter().take(job.starter_count.max(1)).any(|id| id == &key.video),
                    None => !requests.iter().any(|(_, request)| matches!(
                        request,
                        Preload::Video(key) if job.offline == key.offline && job.pending.contains(&key.video)
                    )),
                }
        }) {
            self.cancel_fetch(effects);
        }
        self.refill(now, effects);
    }

    fn replace_queue(&mut self, replacement: Replacement) -> Option<Input> {
        if let QueueOrder::Shuffle { opening } = &replacement.order {
            self.prepare_requested = true;
            if let Some(mut order) = self.prepared_shuffle.take() {
                let pinned: HashSet<_> = opening.iter().collect();
                order.retain(|track| !pinned.contains(track));
                let mut effective = opening.clone();
                effective.extend(order);
                return self.commit(&replacement.playlists, &effective, opening.len());
            }
        }
        let result = self.store.borrow().weighted_tracks(&replacement.playlists);
        let tracks = match result {
            Ok(tracks) => tracks,
            Err(error) => {
                self.status.queue = Some(format!("Could not read the playlist selection. {error}"));
                return None;
            }
        };
        let opening = match replacement.order {
            QueueOrder::Playlist => {
                let order: Vec<_> = tracks.into_iter().map(|track| track.id).collect();
                return self.commit(&replacement.playlists, &order, 0);
            }
            QueueOrder::Shuffle { opening } => opening,
        };
        let order = match random_order(&tracks, &opening) {
            Ok(order) => order,
            Err(error) => {
                self.status.queue = Some(format!("Could not shuffle the selected tracks. {error}"));
                return None;
            }
        };
        self.commit(&replacement.playlists, &order, opening.len())
    }

    fn commit(
        &mut self,
        playlists: &[PlaylistId],
        order: &[TrackId],
        pinned: usize,
    ) -> Option<Input> {
        let start = Instant::now();
        let result = self
            .store
            .borrow_mut()
            .replace_session(playlists, order, pinned);
        match result {
            Ok(snapshot) => {
                self.record_time("queue_commit", snapshot.session_id as u64, start.elapsed());
                Some(Input::Committed(snapshot))
            }
            Err(error) => {
                self.status.queue = Some(format!("Could not save the new queue. {error}"));
                None
            }
        }
    }

    fn track_progress(&mut self, event: &PlayerEvent) {
        if self.session.loaded_generation() != Some(event.generation()) {
            return;
        }
        match *event {
            PlayerEvent::Ready { .. } => self.preparation_percent = 90,
            PlayerEvent::Progress { position_ms, .. } if !self.session.seek_pending() => {
                self.progress_changed |= self.progress.0 / 1000 != position_ms / 1000;
                self.progress.0 = position_ms;
            }
            PlayerEvent::Duration { duration_ms, .. } => {
                self.progress_changed |= self.progress.1 != duration_ms;
                self.progress.1 = duration_ms;
            }
            PlayerEvent::Seekable { seekable, .. } => {
                self.progress_changed |= self.seekable != seekable;
                self.seekable = seekable;
            }
            _ => {}
        }
    }

    fn seek_generation(&self) -> Option<u64> {
        if self.seekable && self.progress.1.is_some_and(|duration| duration > 0) {
            self.session.loaded_generation()
        } else {
            None
        }
    }

    /// Whether the whole view needs a render; clears the request.
    pub fn take_dirty(&mut self) -> bool {
        std::mem::take(&mut self.dirty)
    }

    /// The progress to show when it changed since the last call; clears the request.
    pub fn take_progress(&mut self) -> Option<(u64, Option<u64>)> {
        std::mem::take(&mut self.progress_changed).then_some(self.progress)
    }

    fn measure_audio(&mut self, event: &PlayerEvent, now: Instant) {
        if let Some(timing) = self
            .load_timing
            .as_mut()
            .filter(|timing| timing.generation == event.generation() && !timing.measured)
        {
            match *event {
                PlayerEvent::PlaybackRestarted { .. } => timing.restarted = true,
                PlayerEvent::Progress {
                    generation,
                    position_ms,
                } if timing.restarted
                    && self.session.playing()
                    && position_ms > timing.offset_ms =>
                {
                    timing.measured = true;
                    let elapsed = now.saturating_duration_since(timing.requested_at);
                    self.record_time("first_audio_progress", generation, elapsed);
                }
                _ => {}
            }
        }
    }

    fn record_time(&mut self, kind: &str, generation: u64, elapsed: Duration) {
        if let Some(trace) = &mut self.timing {
            if let Err(error) = writeln!(
                trace,
                "{kind},{generation},{:.3}",
                elapsed.as_secs_f64() * 1_000.0
            ) {
                self.timing = None;
                self.status
                    .set(Err(format!("Could not write the timing trace. {error}")));
            }
        }
    }

    fn discord_generation(&self) -> Option<u64> {
        self.session
            .loaded_generation()
            .filter(|_| !self.exiting && self.session.playing() && self.session.play_requested())
    }

    fn artist(&self) -> &str {
        if self.active_artist.is_empty() && self.queue_cursor.is_some() {
            &self.stream_artist
        } else {
            &self.active_artist
        }
    }

    pub fn view(&self) -> ViewState {
        let favourites = self.store.borrow().favourites().ok();
        let favourite_count = favourites.as_ref().map(Vec::len);
        let hearted: Rc<HashSet<TrackId>> =
            Rc::new(favourites.unwrap_or_default().into_iter().collect());
        let labels: Vec<_> = self
            .playlists
            .iter()
            .map(|row| {
                let selection = if row.selected {
                    "Selected"
                } else {
                    "Unselected"
                };
                if row.id == Some(PlaylistId::Favourites) {
                    return format!("{selection} · ♥ Favourites ({})", hearted.len());
                }
                let state = match &row.state {
                    ImportState::Queued => "Waiting to import".into(),
                    ImportState::Reading(read) => format!("Reading… {read} entries"),
                    ImportState::Ready {
                        available,
                        unavailable,
                    } => format!("Complete · {available} tracks · {unavailable} unavailable"),
                    ImportState::Failed(issue) => issue.message.clone(),
                    ImportState::Cancelled => "Cancelled".into(),
                };
                format!("{selection} · {} · {state}", row.label)
            })
            .collect();
        let playlist_rows = self
            .playlists
            .iter()
            .map(|row| {
                let favourites = row.id == Some(PlaylistId::Favourites);
                let (count, state) = match &row.state {
                    ImportState::Queued => (None, PlaylistState::Queued),
                    ImportState::Reading(read) => (None, PlaylistState::Reading(*read)),
                    ImportState::Ready {
                        available,
                        unavailable,
                    } => (
                        Some(*available),
                        PlaylistState::Ready {
                            unavailable: *unavailable,
                        },
                    ),
                    ImportState::Failed(issue) => {
                        (None, PlaylistState::Failed(issue.message.clone()))
                    }
                    ImportState::Cancelled => (None, PlaylistState::Cancelled),
                };
                ui::PlaylistRow {
                    name: if favourites {
                        "Favourites".into()
                    } else {
                        row.label.clone()
                    },
                    favourites,
                    selected: row.selected,
                    count: if favourites { favourite_count } else { count },
                    state,
                    can_retry: row.id.is_some()
                        && !matches!(&row.state, ImportState::Failed(issue) if !issue.retryable),
                }
            })
            .collect();
        let (unavailable_keys, unavailable): (Vec<_>, Vec<_>) = self
            .store
            .borrow()
            .unavailable_tracks()
            .unwrap_or_default()
            .into_iter()
            .unzip();
        let snapshot = self.snapshot();
        let active = snapshot.is_some_and(|saved| !saved.finished) && !self.exiting;
        let error = self.save_error.as_ref().or_else(|| self.status.error());
        ViewState {
            volume: self.volume,
            position_ms: self.progress.0,
            duration_ms: self.progress.1,
            seek_generation: self.seek_generation(),
            playlists: Rows::new(labels.len(), move |index| {
                labels.get(index).cloned().unwrap_or_default()
            }),
            tracks: title_rows(
                &self.store,
                self.tracks.clone(),
                self.track_filter.rows.clone(),
                None,
            ),
            opening: title_rows(&self.store, Rc::new(self.opening.clone()), None, None),
            queue: title_rows(
                &self.store,
                self.queue.clone(),
                self.queue_filter.rows.clone(),
                self.queue_cursor,
            ),
            // The visible row of the playing entry, if the search keeps it.
            queue_cursor: match &self.queue_filter.rows {
                Some(rows) => self
                    .queue_cursor
                    .and_then(|cursor| rows.binary_search(&cursor).ok()),
                None => self.queue_cursor,
            },
            recordings: Rc::new(self.review_rows()),
            unavailable_keys: Rc::new(unavailable_keys),
            unavailable: Rows::new(unavailable.len(), move |index| {
                unavailable.get(index).cloned().unwrap_or_default()
            }),
            can_shuffle: self.can_shuffle(),
            can_resume: self.resumable && snapshot.is_none() && !self.exiting,
            can_replay: snapshot.is_some_and(|saved| saved.finished) && !self.exiting,
            can_next: active,
            can_back: active && snapshot.is_some_and(|saved| saved.cursor > 0),
            can_play_pause: active && !self.session.waiting_for_retry(),
            can_retry_playback: self.session.waiting_for_retry() || self.save_error.is_some(),
            play_requested: self.session.play_requested(),
            loading: self.session.loading(),
            loading_percent: self
                .session
                .buffering_percent()
                .unwrap_or(self.preparation_percent),
            playing: self.session.playing(),
            spotify_configured: self.spotify.is_some(),
            can_disconnect_spotify: self.spotify.is_some(),
            title: self.active_title.clone(),
            status: error.unwrap_or(&self.status.information).clone(),
            status_error: error.is_some(),
            track_favourite: hearts(&hearted, &self.tracks, &self.track_filter.rows),
            queue_favourite: hearts(&hearted, &self.queue, &self.queue_filter.rows),
            favourite: self.current_track().is_some_and(|id| hearted.contains(id)),
            can_favourite: self.current_track().is_some(),
            can_open_youtube: self.current_video().is_some(),
            playlist_rows: Rc::new(playlist_rows),
            track_row: track_rows(&self.store, &self.tracks, &self.track_filter.rows),
            queue_row: track_rows(&self.store, &self.queue, &self.queue_filter.rows),
            queue_total: self.queue.len(),
            artist: self.artist().into(),
            subtitle: self.subtitle(),
        }
    }

    fn review_rows(&self) -> Vec<RecordingRow> {
        let store = self.store.borrow();
        let public = self.recordings.items(true, &store).unwrap_or_default();
        let account = self.recordings.items(false, &store).unwrap_or_default();
        let account_ids: HashSet<_> = account.iter().map(|item| &item.id).collect();
        let shared: HashSet<_> = public
            .iter()
            .filter(|item| account_ids.contains(&item.id))
            .map(|item| item.id.clone())
            .collect();
        public
            .into_iter()
            .map(|item| (item, true))
            .chain(account.into_iter().map(|item| (item, false)))
            .map(|(item, public)| {
                let mut label = item.title.clone();
                if !item.artists.is_empty() {
                    label.push_str(" · ");
                    label.push_str(&item.artists.join(", "));
                }
                if shared.contains(&item.id) {
                    label.push_str(if public {
                        " · Public playlist"
                    } else {
                        " · Spotify account"
                    });
                }
                RecordingRow {
                    track: item.id,
                    public,
                    title: item.title,
                    label,
                    video: item.video,
                    candidates: item.candidates,
                }
            })
            .collect()
    }
}

fn track_key(track: &TrackId) -> &str {
    match track {
        TrackId::YouTube(video) => &video.0,
        TrackId::Spotify(id) => id,
    }
}

fn track_title(store: &Titles, id: &TrackId) -> String {
    store
        .borrow()
        .track(id)
        .ok()
        .flatten()
        .map_or_else(|| track_key(id).into(), |track| track.title)
}

/// Titles of `ids`, limited to `rows` (full-list indices) when a search is active.
fn title_rows(
    store: &Titles,
    ids: Rc<Vec<TrackId>>,
    rows: Option<Rc<Vec<usize>>>,
    cursor: Option<usize>,
) -> Rows {
    let store = store.clone();
    let len = rows.as_ref().map_or(ids.len(), |rows| rows.len());
    Rows::new(len, move |row| {
        let index = rows
            .as_ref()
            .map_or(Some(row), |rows| rows.get(row).copied());
        index
            .and_then(|index| ids.get(index).map(|id| (index, id)))
            .map_or_else(String::new, |(index, id)| {
                let title = track_title(&store, id);
                if cursor == Some(index) {
                    format!("▶ {title}")
                } else {
                    title
                }
            })
    })
}

/// Details of each visible row of `ids`, limited to `rows` when a search is active.
fn track_rows(
    store: &Titles,
    ids: &Rc<Vec<TrackId>>,
    rows: &Option<Rc<Vec<usize>>>,
) -> Rc<dyn Fn(usize) -> Option<TrackRow>> {
    let (store, ids, rows) = (store.clone(), ids.clone(), rows.clone());
    Rc::new(move |row| {
        let index = rows
            .as_ref()
            .map_or(Some(row), |rows| rows.get(row).copied())?;
        let id = ids.get(index)?;
        Some(TrackRow {
            number: index + 1,
            title: track_title(&store, id),
            listens: store.borrow().heard_count(id).ok().flatten(),
        })
    })
}

/// Whether each visible row of `ids`, limited to `rows` when a search is active, is hearted.
fn hearts(
    hearted: &Rc<HashSet<TrackId>>,
    ids: &Rc<Vec<TrackId>>,
    rows: &Option<Rc<Vec<usize>>>,
) -> Rc<dyn Fn(usize) -> bool> {
    let (hearted, ids, rows) = (hearted.clone(), ids.clone(), rows.clone());
    Rc::new(move |row| {
        rows.as_ref()
            .map_or(Some(row), |rows| rows.get(row).copied())
            .and_then(|index| ids.get(index))
            .is_some_and(|id| hearted.contains(id))
    })
}

fn failure_message(cause: Failure) -> String {
    match cause {
        Failure::Network(message)
        | Failure::Unavailable(message)
        | Failure::NeedsRecording(message)
        | Failure::Removed(message)
        | Failure::Expired(message)
        | Failure::SeekUnsupported(message) => message,
    }
}

#[derive(Clone)]
struct EventSender {
    messages: mpsc::Sender<NativeMessage>,
    wakeup: Arc<dyn Fn() + Send + Sync>,
}

impl EventSender {
    fn send(&self, message: NativeMessage) {
        if self.messages.send(message).is_ok() {
            (self.wakeup)();
        }
    }

    fn event(&self, event: DesktopEvent) {
        self.send(NativeMessage::Desktop(event));
    }
}

enum NativeMessage {
    Desktop(DesktopEvent),
    ToggleDiscord,
    DiscordLogin(u64, crate::discord::Login),
    Open,
}

fn random_order(
    tracks: &[crate::shuffle::WeightedTrack],
    opening: &[TrackId],
) -> Result<Vec<TrackId>, String> {
    let mut rng = rand::rngs::StdRng::from_rng(OsRng).map_err(|error| error.to_string())?;
    build_queue(tracks, opening, &mut rng).map_err(|error| format!("{error:?}"))
}

pub fn run_app() -> Result<(), AppError> {
    let Some(instance) = SingleInstance::acquire()? else {
        return Ok(());
    };
    let executable = std::env::current_exe()?;
    let directory = executable
        .parent()
        .ok_or("The executable directory is unavailable")?;
    let runtime = directory.join("deno.exe");
    let deno = runtime
        .to_str()
        .ok_or("The Deno executable path must be Unicode")?;
    let source = Source::with_prefix(
        directory.join("yt-dlp.exe"),
        vec!["--js-runtimes".into(), format!("deno:{deno}")],
    );
    #[cfg(feature = "spotify-public-trial")]
    let public_spotify =
        PublicSpotifyImport::startup_trial(directory, std::env::var_os("YOURANDY_SPOTIFY_RUNTIME"));
    #[cfg(not(feature = "spotify-public-trial"))]
    let public_spotify = PublicSpotifyImport::Disabled;
    let mut desktop = Desktop::startup(Store::open_default()?, public_spotify)?;
    if let Some(path) = std::env::var_os("YOURANDY_TIMING_CSV") {
        let mut trace = File::create(path)?;
        writeln!(trace, "phase,generation_or_attempt,elapsed_ms")?;
        desktop.timing = Some(trace);
    }

    let host = WindowsHost::new()?;
    host.clear_transport()?;
    let (messages, receiver) = mpsc::channel();
    let sender = EventSender {
        messages,
        wakeup: Arc::new(host.wakeup()),
    };
    let media = sender.clone();
    host.attach_transport(move |command| media.event(DesktopEvent::Media(command)))?;
    let tray = sender.clone();
    host.attach_tray(&instance, move |command| {
        let action = match command {
            TrayCommand::Discord => return tray.send(NativeMessage::ToggleDiscord),
            TrayCommand::Open => return tray.send(NativeMessage::Open),
            TrayCommand::PlayPause => UiAction::PlayPause,
            TrayCommand::Next => UiAction::Next,
            TrayCommand::Back => UiAction::Back,
            TrayCommand::Exit => UiAction::Exit,
        };
        tray.event(DesktopEvent::Action(action));
    })?;
    let mut app = NativeApp {
        host: &host,
        desktop,
        source,
        sender,
        ui: None,
        player: None,
        loaded: None,
        import: None,
        connect: None,
        playback: None,
        fetch: None,
        retiring: RetiringWorkers::default(),
        discord_login: None,
        discord: None,
        published: None,
        deadline: None,
    };
    if let Some(id) = std::fs::read_to_string(discord_setting())
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
    {
        app.set_discord(Some(id), false);
    }
    app.show()?;
    app.render()?;
    host.run(|| match app.pump(&receiver) {
        Ok(false) => ControlFlow::Continue(()),
        Ok(true) => ControlFlow::Break(Ok(())),
        Err(error) => ControlFlow::Break(Err(error)),
    })?
    .unwrap_or(Ok(()))
}

fn discord_setting() -> std::path::PathBuf {
    // Store::open_default already checked LOCALAPPDATA and created this directory.
    std::path::PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap()).join("YouRandy/discord.txt")
}

struct MediaState {
    title: String,
    playing: bool,
    can_back: bool,
}

struct NativeApp<'a> {
    host: &'a WindowsHost,
    desktop: Desktop,
    source: Source,
    sender: EventSender,
    ui: Option<Ui>,
    player: Option<Player>,
    loaded: Option<(u64, u64)>,
    import: Option<(u64, Worker)>,
    connect: Option<(u64, Worker)>,
    playback: Option<(u64, Worker)>,
    fetch: Option<(u64, Worker)>,
    retiring: RetiringWorkers,
    discord_login: Option<(u64, Worker)>,
    discord: Option<Presence>,
    published: Option<MediaState>,
    deadline: Option<Instant>,
}

impl NativeApp<'_> {
    fn toggle_discord(&mut self) {
        self.desktop.dirty = true;
        if self.discord.is_some() {
            self.set_discord(None, true);
        } else if self.discord_login.is_some() {
            self.retiring.retire(self.discord_login.take());
            self.desktop
                .status
                .set(Ok("Discord sign-in cancelled.".into()));
        } else {
            let sender = self.sender.clone();
            let attempt = rand::random();
            match Worker::start("discord-login", move |cancel| {
                sender.send(NativeMessage::DiscordLogin(
                    attempt,
                    crate::discord::login(cancel),
                ));
            }) {
                Ok(worker) => {
                    self.discord_login = Some((attempt, worker));
                    self.desktop
                        .status
                        .set(Ok("Finish signing in to Discord in your browser.".into()));
                }
                Err(_) => self
                    .desktop
                    .status
                    .set(Err("Could not start Discord sign-in.".into())),
            }
        }
    }

    fn set_discord(&mut self, account: Option<u64>, save: bool) {
        let result = (|| -> io::Result<()> {
            if let Some(id) = account {
                let presence = Presence::start(id)?;
                if save {
                    std::fs::write(discord_setting(), id.to_string())?;
                }
                self.discord = Some(presence);
            } else if let Some(presence) = self.discord.take() {
                presence.stop();
                std::fs::write(discord_setting(), "off")?;
            }
            Ok(())
        })();
        self.host.set_discord(self.discord.is_some());
        self.desktop.dirty = true;
        if save && result.is_ok() {
            let text = if self.discord.is_some() {
                "Discord linked. Keep Discord Desktop open to share music."
            } else {
                "Discord disconnected. Sharing is off."
            };
            self.desktop.status.set(Ok(text.into()));
        }
        if let Err(error) = result {
            self.desktop
                .status
                .set(Err(format!("Discord sharing setting failed: {error}")));
            self.desktop.dirty = true;
        }
    }

    fn show(&mut self) -> Result<(), AppError> {
        if let Some(ui) = &self.ui {
            ui.show();
        } else {
            let sender = self.sender.clone();
            self.ui = Some(Ui::open(move |action| {
                if action == UiAction::ToggleDiscord {
                    sender.send(NativeMessage::ToggleDiscord);
                } else {
                    sender.event(DesktopEvent::Action(action));
                }
            })?);
            self.desktop.dirty = true;
        }
        Ok(())
    }

    fn pump(&mut self, receiver: &mpsc::Receiver<NativeMessage>) -> Result<bool, AppError> {
        self.retiring.reap_finished();
        while let Some(event) = self
            .player
            .as_mut()
            .and_then(|player| player.wait_event(Duration::ZERO))
        {
            let event = match event {
                PlayerEvent::Ready { generation }
                    if self
                        .loaded
                        .is_some_and(|(active, offset)| active == generation && offset > 0)
                        && self
                            .player
                            .as_ref()
                            .is_some_and(|player| matches!(player.seekable(), Ok(false))) =>
                {
                    DesktopEvent::PlaybackFailure {
                        generation,
                        cause: Failure::SeekUnsupported(
                            "This stream does not support seeking.".into(),
                        ),
                    }
                }
                _ => DesktopEvent::Player(event),
            };
            if self.handle(event)? {
                return Ok(true);
            }
        }
        for message in receiver.try_iter() {
            match message {
                NativeMessage::Desktop(event) => {
                    if self.handle(event)? {
                        return Ok(true);
                    }
                }
                NativeMessage::ToggleDiscord => self.toggle_discord(),
                NativeMessage::DiscordLogin(attempt, result) => {
                    if self
                        .discord_login
                        .as_ref()
                        .is_some_and(|(id, _)| *id == attempt)
                    {
                        self.retiring.retire(self.discord_login.take());
                        self.desktop.dirty = true;
                        match result {
                            Ok(id) => self.set_discord(Some(id), true),
                            Err(message) => self.desktop.status.set(Err(message.into())),
                        }
                    }
                }
                NativeMessage::Open => self.show()?,
            }
        }
        if self
            .deadline
            .is_some_and(|deadline| Instant::now() >= deadline)
        {
            self.deadline = None;
            self.host.schedule(None)?;
            if self.handle(DesktopEvent::Timer)? {
                return Ok(true);
            }
        }
        if self.desktop.prepare_requested {
            self.handle(DesktopEvent::PrepareFirstShuffle)?;
        }
        self.render()?;
        Ok(false)
    }

    fn handle(&mut self, event: DesktopEvent) -> Result<bool, AppError> {
        match &event {
            DesktopEvent::Imported { attempt, .. } => {
                self.retiring.cancel(&mut self.import, *attempt)
            }
            DesktopEvent::Candidates { generation, .. }
            | DesktopEvent::Stream { generation, .. } => {
                self.retiring.cancel(&mut self.playback, *generation);
            }
            DesktopEvent::Connected { attempt, .. } => {
                self.retiring.cancel(&mut self.connect, *attempt)
            }
            DesktopEvent::FetchDone { attempt }
            | DesktopEvent::PreparedRecording { attempt, .. } => {
                self.retiring.cancel(&mut self.fetch, *attempt);
            }
            _ => {}
        }
        let effects = self.desktop.dispatch(event, Instant::now());
        for effect in effects {
            match effect {
                DesktopEffect::ShowSavedLinks(links) => {
                    if let Some(ui) = &self.ui {
                        ui.show_saved_links(links);
                    }
                }
                DesktopEffect::Import { attempt, row, id } => self.import(attempt, row, id),
                DesktopEffect::CancelImport(attempt) => {
                    self.retiring.cancel(&mut self.import, attempt)
                }
                DesktopEffect::Connect(attempt) => self.connect(attempt),
                DesktopEffect::CancelConnect => {
                    self.retiring.retire(self.connect.take());
                }
                DesktopEffect::Search {
                    generation,
                    track,
                    public,
                } => self.search(generation, track, public),
                DesktopEffect::PrepareRecording { attempt, track } => {
                    self.prepare_recording(attempt, track);
                }
                DesktopEffect::Resolve {
                    generation,
                    video,
                    public,
                } => self.resolve(generation, video, public),
                DesktopEffect::Fetch { attempt, videos } => self.fetch(attempt, videos),
                DesktopEffect::FetchPublic { attempt, videos } => {
                    for video in videos {
                        let result = self.fixture_stream(&video);
                        self.sender.event(DesktopEvent::Fetched {
                            attempt,
                            video,
                            result,
                        });
                    }
                    self.sender.event(DesktopEvent::FetchDone { attempt });
                }
                DesktopEffect::CancelFetch => {
                    self.retiring.retire(self.fetch.take());
                }
                DesktopEffect::Cancel(generation) => {
                    self.retiring.cancel(&mut self.playback, generation);
                    if self.loaded.is_some_and(|(active, _)| active == generation) {
                        if let Some(player) = &mut self.player {
                            player.stop();
                        }
                        self.loaded = None;
                    }
                }
                DesktopEffect::Load {
                    generation,
                    stream,
                    offset_ms,
                    paused,
                } => {
                    self.load(generation, stream, offset_ms, paused);
                }
                DesktopEffect::SetPaused(paused) => {
                    if let (Some((generation, _)), Some(player)) = (self.loaded, &mut self.player) {
                        if let Err(error) = player.pause(paused) {
                            self.sender.event(DesktopEvent::PlaybackFailure {
                                generation,
                                cause: Failure::Network(error.to_string()),
                            });
                        }
                    }
                }
                DesktopEffect::SetVolume(percent) => {
                    if let Some(player) = &self.player {
                        if let Err(error) = player.set_volume(percent) {
                            self.desktop.status.set(Err(error.to_string()));
                        }
                    }
                }
                DesktopEffect::Seek {
                    generation,
                    position_ms,
                } => {
                    if let Some(player) = self
                        .player
                        .as_ref()
                        .filter(|_| self.loaded.is_some_and(|(active, _)| active == generation))
                    {
                        match player.seek(position_ms) {
                            Ok(()) => {
                                if self.handle(DesktopEvent::SeekAccepted {
                                    generation,
                                    position_ms,
                                })? {
                                    return Ok(true);
                                }
                            }
                            Err(error) => self.desktop.status.set(Err(error.to_string())),
                        }
                    }
                }
                DesktopEffect::OpenUrl(url) => {
                    use windows_sys::Win32::UI::{
                        Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL,
                    };
                    let url = crate::windows_host::wide(&url);
                    let result = unsafe {
                        ShellExecuteW(
                            std::ptr::null_mut(),
                            windows_sys::core::w!("open"),
                            url.as_ptr(),
                            std::ptr::null(),
                            std::ptr::null(),
                            SW_SHOWNORMAL,
                        )
                    };
                    // ShellExecuteW reports success with a value above 32.
                    if result as isize <= 32 {
                        self.desktop
                            .status
                            .set(Err("Could not open the browser.".into()));
                    }
                }
                DesktopEffect::Close => {
                    self.ui.take();
                }
                DesktopEffect::Shutdown => {
                    self.shutdown_workers();
                    return Ok(true);
                }
            }
        }
        if self.desktop.exiting && self.desktop.save_error.is_some() && self.ui.is_none() {
            self.show()?;
        }
        Ok(false)
    }

    fn render(&mut self) -> Result<(), AppError> {
        let deadline = self
            .desktop
            .playlists
            .iter()
            .filter_map(|row| match &row.state {
                ImportState::Failed(issue) => issue.dismiss_at,
                _ => None,
            })
            .chain(self.desktop.spotify_retry_deadline(Instant::now()))
            .chain(self.desktop.session.deadline())
            .min();
        if deadline != self.deadline {
            self.host.schedule(deadline)?;
            self.deadline = deadline;
        }
        // A full render already carries the progress.
        let full = self.desktop.take_dirty();
        let progress = self.desktop.take_progress();
        if let Some(ui) = &mut self.ui {
            if full {
                ui.render(&self.desktop.view());
            } else if let Some((position_ms, duration_ms)) = progress {
                ui.set_progress(position_ms, duration_ms, self.desktop.seek_generation());
            }
        }
        let session = &self.desktop.session;
        let active = self
            .desktop
            .snapshot()
            .filter(|saved| !saved.finished && !self.desktop.exiting);
        if let Some(discord) = &self.discord {
            discord.update(
                self.desktop.discord_generation(),
                &self.desktop.active_title,
                self.desktop.artist(),
                self.desktop.progress,
            );
        }
        if let Some(ui) = &self.ui {
            if full || (progress.is_some() && self.discord.is_some()) {
                let accepted = self.discord.as_ref().and_then(|discord| {
                    self.desktop
                        .discord_generation()
                        .map(|_| discord.accepted())
                });
                ui.discord(
                    self.discord.is_some(),
                    self.discord_login.is_some(),
                    accepted,
                );
            }
        }
        if let Some(active) = active {
            let title = &self.desktop.active_title;
            let playing = session.play_requested();
            let can_back = active.cursor > 0;
            if self.published.as_ref().is_none_or(|state| {
                state.title != *title || state.playing != playing || state.can_back != can_back
            }) {
                self.host.publish(title, playing, true, can_back)?;
                self.published = Some(MediaState {
                    title: title.clone(),
                    playing,
                    can_back,
                });
            }
        } else if self.published.take().is_some() {
            self.host.clear_transport()?;
        }
        Ok(())
    }

    fn shutdown_workers(&mut self) {
        if let Some(presence) = self.discord.take() {
            presence.stop();
        }
        // Signal every worker before waiting on a shared extractor slot.
        for worker in [
            self.discord_login.take(),
            self.import.take(),
            self.connect.take(),
            self.playback.take(),
            self.fetch.take(),
        ] {
            self.retiring.retire(worker);
        }
        self.retiring.join_all();
    }

    fn import(&mut self, attempt: u64, row: usize, id: PlaylistId) {
        let source = self.source.clone();
        let spotify = self.desktop.spotify.clone();
        let public_spotify = self.desktop.public_spotify.clone();
        let sender = self.sender.clone();
        match Worker::start("playlist import", move |cancel| {
            let mut last_update = Instant::now();
            let progress = |read| {
                if last_update.elapsed() >= Duration::from_millis(100) {
                    last_update = Instant::now();
                    sender.event(DesktopEvent::Progress { attempt, row, read });
                }
            };
            let result = match &id {
                PlaylistId::YouTube(_) => source
                    .list(&id, cancel, progress)
                    .map(|listing| (None, listing))
                    .map_err(|error| ImportFailure::youtube(error, Instant::now())),
                PlaylistId::Favourites => {
                    Err(ImportFailure::invalid("Favourites is a local list."))
                }
                PlaylistId::SpotifyPublic(key) => public_spotify
                    .reader(key)
                    .ok_or_else(|| ImportFailure::invalid(ImportFailure::SPOTIFY_UNAVAILABLE))
                    .and_then(|reader| {
                        reader
                            .list(&id, cancel, progress)
                            .map(|listing| (None, listing))
                            .map_err(|error| ImportFailure::public_spotify(error, Instant::now()))
                    }),
                PlaylistId::Spotify(_) => spotify
                    .ok_or_else(|| {
                        "Configure Spotify client access before importing this playlist."
                            .to_string()
                    })
                    .and_then(|spotify| {
                        SpotifyCatalog::new(spotify)
                            .list_for_account(&id, cancel, progress)
                            .map(|(account, listing)| (Some(account), listing))
                            .map_err(|error| error.to_string())
                    })
                    .map_err(ImportFailure::from),
            };
            sender.event(DesktopEvent::Imported {
                attempt,
                row,
                result,
            });
        }) {
            Ok(worker) => self.retiring.retire(self.import.replace((attempt, worker))),
            Err(error) => self.sender.event(DesktopEvent::Imported {
                attempt,
                row,
                result: Err(error.to_string().into()),
            }),
        }
    }

    fn connect(&mut self, attempt: u64) {
        if let Some(spotify) = self.desktop.spotify.clone() {
            let sender = self.sender.clone();
            match Worker::start("Spotify authorization", move |cancel| {
                sender.event(DesktopEvent::Connected {
                    attempt,
                    result: spotify.connect(cancel).map_err(|error| error.to_string()),
                });
            }) {
                Ok(worker) => self
                    .retiring
                    .retire(self.connect.replace((attempt, worker))),
                Err(error) => self.sender.event(DesktopEvent::Connected {
                    attempt,
                    result: Err(error.to_string()),
                }),
            }
        }
    }

    fn fixture_candidates(&self, track: &Track) -> Result<Vec<Candidate>, SourceError> {
        self.desktop
            .public_recording_fixture
            .as_ref()
            .and_then(|fixture| fixture.candidates.get(&track.id))
            .cloned()
            .unwrap_or_else(|| {
                Err(SourceError::Tool(
                    "No offline candidate response for this Spotify track".into(),
                ))
            })
    }

    fn fixture_stream(&self, video: &VideoId) -> Result<ResolvedStream, SourceError> {
        self.desktop
            .public_recording_fixture
            .as_ref()
            .and_then(|fixture| fixture.streams.get(video))
            .cloned()
            .unwrap_or_else(|| {
                Err(SourceError::Tool(
                    "No offline stream response for this video".into(),
                ))
            })
    }

    fn search(&mut self, generation: u64, track: Track, public: bool) {
        if public {
            let result = self.fixture_candidates(&track);
            self.sender
                .event(DesktopEvent::Candidates { generation, result });
            return;
        }
        let source = self.source.clone();
        let sender = self.sender.clone();
        match Worker::start("recording search", move |cancel| {
            sender.event(DesktopEvent::Candidates {
                generation,
                result: source.search_candidates(&track, cancel),
            });
        }) {
            Ok(worker) => self
                .retiring
                .retire(self.playback.replace((generation, worker))),
            Err(error) => self.sender.event(DesktopEvent::Candidates {
                generation,
                result: Err(error.into()),
            }),
        }
    }

    fn resolve(&mut self, generation: u64, video: VideoId, public: bool) {
        if public {
            let result = self.fixture_stream(&video);
            self.sender
                .event(DesktopEvent::Stream { generation, result });
            return;
        }
        let source = self.source.clone();
        let sender = self.sender.clone();
        match Worker::start("stream resolution", move |cancel| {
            sender.event(DesktopEvent::Stream {
                generation,
                result: source.resolve(&video, cancel),
            });
        }) {
            Ok(worker) => self
                .retiring
                .retire(self.playback.replace((generation, worker))),
            Err(error) => self.sender.event(DesktopEvent::Stream {
                generation,
                result: Err(error.into()),
            }),
        }
    }

    fn prepare_recording(&mut self, attempt: u64, track: Track) {
        if !self.desktop.recordings.uses_public_extractor() {
            let result = self.fixture_candidates(&track);
            self.sender
                .event(DesktopEvent::PreparedRecording { attempt, result });
            return;
        }
        self.retiring.retire(self.fetch.take());
        let source = self.source.clone();
        let sender = self.sender.clone();
        match Worker::start("recording search", move |cancel| {
            sender.event(DesktopEvent::PreparedRecording {
                attempt,
                result: source.search_candidates(&track, cancel),
            });
        }) {
            Ok(worker) => self.fetch = Some((attempt, worker)),
            Err(error) => self.sender.event(DesktopEvent::PreparedRecording {
                attempt,
                result: Err(error.into()),
            }),
        }
    }

    fn fetch(&mut self, attempt: u64, videos: Vec<VideoId>) {
        self.retiring.retire(self.fetch.take());
        let source = self.source.clone();
        let sender = self.sender.clone();
        let ids = videos.clone();
        let started = Worker::start("stream fetch", move |cancel| {
            let mut left = ids.clone();
            let outcome = source.resolve_batch(&ids, cancel, |video, result| {
                left.retain(|id| id != video);
                sender.event(DesktopEvent::Fetched {
                    attempt,
                    video: video.clone(),
                    result,
                });
            });
            // Every video gets an answer, so no load waits for one that never comes.
            match outcome {
                // The owner already moved on; nothing waits for a cancelled job.
                Err(SourceError::Cancelled) => {}
                Err(error) => send_fetch_failure(&sender, attempt, left, error),
                Ok(()) => sender.event(DesktopEvent::FetchDone { attempt }),
            }
        });
        match started {
            Ok(worker) => {
                self.fetch = Some((attempt, worker));
                // Load libmpv while the extractor is finding the first stream.
                // A subsequent load reports any initialization failure via the session.
                if self.player.is_none()
                    && self
                        .desktop
                        .streams
                        .job
                        .as_ref()
                        .is_some_and(|job| job.waiting.is_some())
                {
                    let _ = self.player_for_load();
                }
            }
            Err(error) => send_fetch_failure(&self.sender, attempt, videos, error.into()),
        }
    }

    fn player_for_load(&mut self) -> Result<&mut Player, PlayerError> {
        if let Some(ref mut player) = self.player {
            return Ok(player);
        }
        let mut player = Player::open()?;
        player.set_volume(self.desktop.volume)?;
        let wakeup = self.sender.wakeup.clone();
        player.set_wakeup_callback(move || wakeup());
        Ok(self.player.insert(player))
    }

    fn load(&mut self, generation: u64, stream: ResolvedStream, offset_ms: u64, paused: bool) {
        let result = self
            .player_for_load()
            .and_then(|player| player.load(generation, stream, offset_ms, paused));
        match result {
            Ok(()) => self.loaded = Some((generation, offset_ms)),
            Err(error) => self.sender.event(DesktopEvent::PlaybackFailure {
                generation,
                cause: Failure::Network(error.to_string()),
            }),
        }
    }
}

struct Worker {
    cancel: Arc<AtomicBool>,
    thread: JoinHandle<()>,
}

impl Drop for NativeApp<'_> {
    fn drop(&mut self) {
        self.shutdown_workers();
    }
}

impl Worker {
    fn start(name: &str, run: impl FnOnce(&AtomicBool) + Send + 'static) -> io::Result<Self> {
        let cancel = Arc::new(AtomicBool::new(false));
        let token = cancel.clone();
        let thread = thread::Builder::new()
            .name(name.into())
            .spawn(move || run(&token))?;
        Ok(Self { cancel, thread })
    }
}

#[derive(Default)]
struct RetiringWorkers(Vec<JoinHandle<()>>);

impl RetiringWorkers {
    fn retire(&mut self, worker: Option<(u64, Worker)>) {
        if let Some((_, worker)) = worker {
            worker.cancel.store(true, Ordering::Release);
            self.0.push(worker.thread);
        }
    }

    fn cancel(&mut self, slot: &mut Option<(u64, Worker)>, generation: u64) {
        if slot
            .as_ref()
            .is_some_and(|(current, _)| *current == generation)
        {
            self.retire(slot.take());
        }
    }

    fn reap_finished(&mut self) {
        for thread in self.0.extract_if(.., |thread| thread.is_finished()) {
            let _ = thread.join();
        }
    }

    fn join_all(&mut self) {
        for thread in self.0.drain(..) {
            let _ = thread.join();
        }
    }
}

fn send_fetch_failure(
    sender: &EventSender,
    attempt: u64,
    videos: Vec<VideoId>,
    error: SourceError,
) {
    for video in videos {
        sender.event(DesktopEvent::Fetched {
            attempt,
            video,
            result: Err(error.clone()),
        });
    }
    sender.event(DesktopEvent::FetchDone { attempt });
}

#[cfg(test)]
mod worker_tests {
    use super::*;

    #[test]
    fn import_guidance_distinguishes_launch_errors_from_extractor_failures() {
        let now = Instant::now();
        let private = ImportFailure::youtube(SourceError::PrivatePlaylist, now);
        let unavailable =
            ImportFailure::youtube(SourceError::Unavailable("playlist unavailable".into()), now);
        assert!(!private.retryable);
        assert!(private.message.starts_with("Private."));
        assert_eq!(private.dismiss_at, Some(now + Duration::from_secs(3)));
        assert!(!unavailable.retryable);
        assert_eq!(unavailable.message, crate::catalog::PLAYLIST_LINK_HINT);
        assert_eq!(unavailable.dismiss_at, None);
        let network = ImportFailure::youtube(SourceError::Network("offline".into()), now);
        assert!(network.retryable && network.message.contains("connection"));
        assert_eq!(network.dismiss_at, None);
        let launch = ImportFailure::youtube(SourceError::ExtractorStart, now);
        let unknown = ImportFailure::youtube(SourceError::Tool("unexpected exit".into()), now);
        assert!(launch.retryable && launch.message.contains("yt-dlp.exe"));
        assert!(unknown.retryable && !unknown.message.contains("yt-dlp.exe"));
    }

    #[test]
    fn public_spotify_feedback_distinguishes_private_playlist_from_ambiguous_failure() {
        let now = Instant::now();
        let private = ImportFailure::public_spotify(SpotifyError::PrivatePlaylist, now);
        assert!(!private.retryable);
        assert!(private.message.contains("public Spotify playlist"));
        assert_eq!(private.dismiss_at, Some(now + Duration::from_secs(3)));

        for error in [SpotifyError::AccessDenied, SpotifyError::IncompleteImport] {
            let issue = ImportFailure::public_spotify(error, now);
            assert!(issue.retryable);
            assert!(issue.message.contains("Could not read"));
            assert!(!issue.message.to_lowercase().contains("private"));
        }
        for error in [
            SpotifyError::Network,
            SpotifyError::RateLimited {
                retry_after: Some(10),
            },
        ] {
            let issue = ImportFailure::public_spotify(error, now);
            assert!(issue.retryable);
            assert_eq!(issue.dismiss_at, None);
        }
    }

    #[test]
    fn recording_review_identifies_artists_and_scopes_shared_track_ids() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(&dir.path().join("review.sqlite3")).unwrap();
        let first = Track {
            id: TrackId::Spotify("first".into()),
            title: "Same song title".into(),
            artists: vec!["First artist".into(), "Guest artist".into()],
            duration_ms: None,
        };
        let second = Track {
            id: TrackId::Spotify("second".into()),
            artists: vec!["Other artist".into()],
            ..first.clone()
        };
        let mut listing = Listing {
            id: PlaylistId::SpotifyPublic("fixture".into()),
            title: "Public playlist".into(),
            tracks: vec![first.clone(), second.clone()],
            unavailable: 0,
            duplicates: 0,
        };
        store.save_public_spotify_listing(&listing).unwrap();
        listing.id = PlaylistId::Spotify("fixture".into());
        store.save_spotify_listing("account", &listing).unwrap();
        let suggestion = Candidate {
            video_id: VideoId("aaaaaaaaaaa".into()),
            title: first.title.clone(),
            artists: first.artists.clone(),
            channel: None,
            duration_ms: None,
            official: false,
        };
        for track in [&first, &second, &first] {
            store
                .save_recording_review(
                    crate::store::RecordingScope::Public,
                    &track.id,
                    &[suggestion.clone(), suggestion.clone()],
                )
                .unwrap();
        }
        store
            .save_recording_review("account", &first.id, &[])
            .unwrap();
        let mut desktop = Desktop::new(store, Recordings::with_fixture_account("account".into()))
            .unwrap()
            .with_public_recording_fixture(PublicRecordingFixture::default());
        let review = desktop.view().recordings;
        assert_eq!(review.len(), 3, "one row per track and scope");
        assert_eq!(
            Some(review[0].label.as_str()),
            Some("Same song title · First artist, Guest artist · Public playlist")
        );
        assert_eq!(
            Some(review[1].label.as_str()),
            Some("Same song title · Other artist")
        );
        assert_eq!(
            Some(review[2].label.as_str()),
            Some("Same song title · First artist, Guest artist · Spotify account")
        );
        assert_eq!(review[0].candidates.len(), 1);
        let now = Instant::now();
        let dismiss = UiAction::DismissReview(first.id.clone(), true);
        desktop.dispatch(DesktopEvent::Action(dismiss.clone()), now);
        assert_eq!(desktop.review_rows().len(), 2);
        assert!(matches!(
            desktop
                .recordings
                .lookup_scoped(&first.id, true, &desktop.store.borrow()),
            Ok(Lookup::Search(_))
        ));
        desktop
            .store
            .borrow_mut()
            .save_recording_review(crate::store::RecordingScope::Public, &first.id, &[])
            .unwrap();
        assert_eq!(desktop.review_rows().len(), 3);
        desktop.dispatch(
            DesktopEvent::Action(UiAction::ConfirmRecording(
                first.id.clone(),
                true,
                suggestion.video_id,
            )),
            now,
        );
        desktop.dispatch(DesktopEvent::Action(dismiss), now);
        let review = desktop.review_rows();
        assert_eq!(review[0].video, Some(VideoId("aaaaaaaaaaa".into())));
        assert!(review[2].video.is_none());
        assert_eq!(review.len(), 3);

        let new_video = VideoId("bbbbbbbbbbb".into());
        let update = UiAction::ConfirmRecording(first.id.clone(), true, new_video.clone());
        desktop.dispatch(DesktopEvent::Action(update), now);
        assert_eq!(desktop.view().recordings[0].video, Some(new_video.clone()));
        let forget = |video| UiAction::ForgetRecording(first.id.clone(), true, video);
        desktop.dispatch(
            DesktopEvent::Action(forget(VideoId("aaaaaaaaaaa".into()))),
            now,
        );
        assert_eq!(desktop.view().recordings[0].video, Some(new_video.clone()));
        desktop.dispatch(DesktopEvent::Action(forget(new_video)), now);
        assert!(matches!(
            desktop
                .recordings
                .lookup_scoped(&first.id, true, &desktop.store.borrow()),
            Ok(Lookup::Search(_))
        ));
        assert_eq!(desktop.view().recordings.len(), 2);
        assert!(desktop
            .view()
            .recordings
            .iter()
            .any(|item| item.track == first.id && !item.public && item.video.is_none()));
    }

    #[test]
    fn public_spotify_retry_after_waits_across_ids_while_youtube_imports() {
        for seconds in [7, u64::MAX] {
            assert_public_spotify_cooldown(seconds);
        }
    }

    fn assert_public_spotify_cooldown(seconds: u64) {
        let dir = tempfile::tempdir().unwrap();
        let mut desktop = Desktop::new(
            Store::open(&dir.path().join("rate-limit.sqlite3")).unwrap(),
            Recordings::default(),
        )
        .unwrap();
        desktop.public_spotify = PublicSpotifyImport::Live(SpotifyPublicReader::live(
            "unused".into(),
            "unused".into(),
            Duration::from_secs(5),
        ));
        let now = Instant::now();
        let first = "https://open.spotify.com/playlist/01AAAAAAAAAAAAAAAAAAAA";
        let second = "https://open.spotify.com/intl-th/playlist/02BBBBBBBBBBBBBBBBBBBB?si=shared";
        let action = |desktop: &mut Desktop, action, time| {
            desktop.dispatch(DesktopEvent::Action(action), time)
        };
        let effects = action(
            &mut desktop,
            UiAction::Import(format!("{first}\n{second}\nPLnext")),
            now,
        );
        let [DesktopEffect::Import { attempt, row, .. }] = effects.as_slice() else {
            panic!("expected first public import");
        };
        let effects = desktop.dispatch(
            DesktopEvent::Imported {
                attempt: *attempt,
                row: *row,
                result: Err(ImportFailure::public_spotify(
                    SpotifyError::RateLimited {
                        retry_after: Some(seconds),
                    },
                    now,
                )),
            },
            now,
        );
        let [DesktopEffect::Import {
            attempt,
            row,
            id: PlaylistId::YouTube(key),
        }] = effects.as_slice()
        else {
            panic!("expected YouTube to bypass the cooldown");
        };
        assert_eq!(key, "PLnext");
        assert!(desktop
            .dispatch(
                DesktopEvent::Imported {
                    attempt: *attempt,
                    row: *row,
                    result: Err("Offline YouTube".to_owned().into()),
                },
                now
            )
            .is_empty());
        assert!(action(&mut desktop, UiAction::Import(first.into()), now).is_empty());
        if seconds == u64::MAX {
            let wake = desktop
                .spotify_retry_deadline(now)
                .expect("a fallback wake");
            assert!(wake > now && wake <= now + Duration::from_secs(24 * 60 * 60));
            assert_eq!(
                desktop.spotify_retry_deadline(now + Duration::from_secs(1)),
                Some(wake)
            );
            assert!(desktop.dispatch(DesktopEvent::Timer, wake).is_empty());
            assert!(desktop
                .spotify_retry_deadline(wake)
                .is_some_and(|next| next > wake));
            assert!(matches!(desktop.playlists[1].state, ImportState::Queued));
            assert!(matches!(desktop.playlists[2].state, ImportState::Queued));
            return;
        }
        assert_eq!(
            desktop.spotify_retry_deadline(now),
            Some(now + Duration::from_secs(7))
        );
        assert!(desktop
            .dispatch(DesktopEvent::Timer, now + Duration::from_secs(6))
            .is_empty());
        assert!(matches!(
            desktop
                .dispatch(DesktopEvent::Timer, now + Duration::from_secs(7))
                .as_slice(),
            [DesktopEffect::Import { row: 1, .. }]
        ));
        assert!(matches!(desktop.playlists[2].state, ImportState::Queued));
    }

    #[test]
    #[cfg(feature = "spotify-public-trial")]
    fn installed_spotify_trial_only_dispatches_the_configured_playlist() {
        let dir = tempfile::tempdir().unwrap();
        let runtime = dir.path().join("spotify-trial");
        std::fs::create_dir(&runtime).unwrap();
        let allowed = "01AAAAAAAAAAAAAAAAAAAA";
        let other = "02BBBBBBBBBBBBBBBBBBBB";
        std::fs::write(runtime.join("playlist-id.txt"), format!("{allowed}\r\n")).unwrap();

        let mut desktop = Desktop::startup(
            Store::open(&dir.path().join("runtime.sqlite3")).unwrap(),
            PublicSpotifyImport::startup_trial(dir.path(), Some("environment-runtime".into())),
        )
        .unwrap();
        let now = Instant::now();
        let effects = desktop.dispatch(
            DesktopEvent::Action(UiAction::Import(format!(
                "https://open.spotify.com/playlist/{other}\nhttps://open.spotify.com/playlist/{allowed}\n{other}"
            ))),
            now,
        );
        let [DesktopEffect::Import { attempt, row, id }] = effects.as_slice() else {
            panic!("expected one import attempt");
        };
        assert_eq!(id, &PlaylistId::SpotifyPublic(allowed.into()));
        assert!(matches!(
            desktop.view().playlist_rows[1].state,
            PlaylistState::Failed(_)
        ));
        let effects = desktop.dispatch(
            DesktopEvent::Imported {
                attempt: *attempt,
                row: *row,
                result: Err("Offline Spotify".to_owned().into()),
            },
            now,
        );
        assert!(matches!(
            effects.as_slice(),
            [DesktopEffect::Import { id: PlaylistId::YouTube(id), .. }] if id == other
        ));
    }

    #[test]
    #[cfg(feature = "spotify-public-trial")]
    fn installed_spotify_trial_dispatches_each_allowlisted_playlist() {
        let dir = tempfile::tempdir().unwrap();
        let runtime = dir.path().join("spotify-trial");
        std::fs::create_dir(&runtime).unwrap();
        std::fs::create_dir(dir.path().join("spotify-public")).unwrap();
        let allowed = [
            "01AAAAAAAAAAAAAAAAAAAA",
            "02BBBBBBBBBBBBBBBBBBBB",
            "03CCCCCCCCCCCCCCCCCCCC",
        ];
        let other = "04DDDDDDDDDDDDDDDDDDDD";
        std::fs::write(
            runtime.join("playlist-id.txt"),
            format!("{}\r\n", allowed.join("\r\n")),
        )
        .unwrap();

        let mut desktop = Desktop::startup(
            Store::open(&dir.path().join("runtime.sqlite3")).unwrap(),
            PublicSpotifyImport::startup_trial(dir.path(), Some("environment-runtime".into())),
        )
        .unwrap();
        assert!(!desktop.recordings.uses_public_extractor());
        let input = [other, allowed[0], allowed[1], allowed[2]]
            .map(|id| format!("https://open.spotify.com/playlist/{id}"))
            .join("\n");
        let now = Instant::now();
        let mut effects = desktop.dispatch(DesktopEvent::Action(UiAction::Import(input)), now);
        assert!(matches!(
            desktop.view().playlist_rows[1].state,
            PlaylistState::Failed(_)
        ));
        for expected in allowed {
            let [DesktopEffect::Import { attempt, row, id }] = effects.as_slice() else {
                panic!("expected an import attempt for {expected}");
            };
            assert_eq!(id, &PlaylistId::SpotifyPublic(expected.into()));
            effects = desktop.dispatch(
                DesktopEvent::Imported {
                    attempt: *attempt,
                    row: *row,
                    result: Err("Offline Spotify".to_owned().into()),
                },
                now,
            );
        }
        assert!(effects.is_empty());
    }

    #[test]
    #[cfg(feature = "spotify-public-trial")]
    fn malformed_installed_spotify_trial_suppresses_other_modes() {
        let dir = tempfile::tempdir().unwrap();
        let runtime = dir.path().join("spotify-trial");
        let key = "01AAAAAAAAAAAAAAAAAAAA";
        let startup =
            || PublicSpotifyImport::startup_trial(dir.path(), Some("environment-runtime".into()));
        assert!(matches!(startup(), PublicSpotifyImport::Live(_)));
        std::fs::create_dir(dir.path().join("spotify-public")).unwrap();
        assert!(matches!(startup(), PublicSpotifyImport::Playback(_)));

        std::fs::write(&runtime, "").unwrap();
        assert!(startup().reader(key).is_none());
        std::fs::remove_file(&runtime).unwrap();

        std::fs::create_dir(&runtime).unwrap();
        assert!(startup().reader(key).is_none());
        let marker = runtime.join("playlist-id.txt");
        for invalid in [
            String::new(),
            "invalid".into(),
            format!("{key}\n\n"),
            format!(" {key}"),
            format!("{key}\ninvalid\n"),
            format!("{key}\n\n{key}\n"),
            format!("{key}\r"),
            format!(
                "{key}\n02BBBBBBBBBBBBBBBBBBBB\n03CCCCCCCCCCCCCCCCCCCC\n04DDDDDDDDDDDDDDDDDDDD"
            ),
        ] {
            std::fs::write(&marker, invalid).unwrap();
            assert!(startup().reader(key).is_none());
        }
        std::fs::remove_file(&marker).unwrap();
        std::fs::create_dir(&marker).unwrap();
        assert!(startup().reader(key).is_none());
    }

    #[test]
    #[cfg(feature = "spotify-public-trial")]
    fn configured_spotify_runtime_reports_missing_and_damaged_files_on_the_import_row() {
        let dir = tempfile::tempdir().unwrap();
        let key = "01AAAAAAAAAAAAAAAAAAAA";
        assert!(PublicSpotifyImport::startup_trial(dir.path(), None)
            .reader(key)
            .is_none());
        assert!(
            PublicSpotifyImport::startup_trial(dir.path(), Some("".into()))
                .reader(key)
                .is_none()
        );
        let mut desktop = Desktop::startup(
            Store::open(&dir.path().join("runtime.sqlite3")).unwrap(),
            PublicSpotifyImport::startup_trial(dir.path(), Some(dir.path().as_os_str().into())),
        )
        .unwrap();
        let now = Instant::now();
        let input = format!("https://open.spotify.com/playlist/{key}\nPLnext");
        for damaged in [false, true] {
            if damaged {
                std::fs::write(dir.path().join("python.exe"), "damaged runtime").unwrap();
                std::fs::write(dir.path().join("spotify_playlist_reader.py"), "").unwrap();
            }
            let effects =
                desktop.dispatch(DesktopEvent::Action(UiAction::Import(input.clone())), now);
            let [DesktopEffect::Import { attempt, row, id }] = effects.as_slice() else {
                panic!("expected public import attempt");
            };
            let result = desktop
                .public_spotify
                .reader(key)
                .unwrap()
                .list(id, &std::sync::atomic::AtomicBool::new(false), |_| {})
                .map(|listing| (None, listing))
                .map_err(|error| ImportFailure::public_spotify(error, now));
            let effects = desktop.dispatch(
                DesktopEvent::Imported {
                    attempt: *attempt,
                    row: *row,
                    result,
                },
                now,
            );
            assert!(
                matches!(&desktop.view().playlist_rows[*row].state, PlaylistState::Failed(message)
                if message.contains("YOURANDY_SPOTIFY_RUNTIME"))
            );
            let [DesktopEffect::Import {
                attempt,
                row,
                id: PlaylistId::YouTube(id),
            }] = effects.as_slice()
            else {
                panic!("expected YouTube import to follow the Spotify failure");
            };
            assert_eq!(id, "PLnext");
            desktop.dispatch(
                DesktopEvent::Imported {
                    attempt: *attempt,
                    row: *row,
                    result: Err("Offline YouTube".to_owned().into()),
                },
                now,
            );
        }
    }

    #[test]
    fn native_worker_reads_a_spotify_playlist_and_album_in_the_same_configuration() {
        let dir = tempfile::tempdir().unwrap();
        let database = dir.path().join("public.sqlite3");
        let runtime = dir.path().join("offline-runtime");
        std::fs::create_dir(&runtime).unwrap();
        let script = runtime.join("spotify_playlist_reader.py");
        let fault = script.with_extension("fault");
        let waiting = script.with_extension("waiting");
        std::fs::write(
            &script,
            r#"import json, sys, time
from pathlib import Path
key, mode = sys.argv[1:]
assert mode == '--live'
first = key == '01AAAAAAAAAAAAAAAAAAAA'
total = 151 if first else 2
fault_file = Path(__file__).with_suffix('.fault')
fault = fault_file.read_text() if fault_file.exists() else ''
def emit(**record):
    print(json.dumps(record), flush=True)
emit(type='header', id=key, title='Refreshed' if fault else key, revision='1', total=total)
for position in range(1, total + 1):
    if position == 101:
        if fault in ('network', 'rate_limited'):
            emit(type='error', kind=fault, retry_after=60 if fault == 'rate_limited' else None)
            sys.exit(0)
        if fault == 'cancel':
            Path(__file__).with_suffix('.waiting').touch()
            time.sleep(30)
    song = (50 if position == 51 else position) if first else 151 + position
    kind = 'unavailable' if first and position == 49 else 'track'
    emit(type='item', position=position, kind=kind, uri=f'spotify:track:{song:022}',
         title=f'Track {position}', artists=['Artist'], duration_ms=1000)
emit(type='end', id=key, revision='2' if fault == 'changed' else '1', rows=total, ended=True)
"#,
        )
        .unwrap();
        let first = "01AAAAAAAAAAAAAAAAAAAA";
        let second = "02BBBBBBBBBBBBBBBBBBBB";
        let public_spotify = offline_spotify_startup(dir.path(), "offline-runtime");
        let mut store = Store::open(&database).unwrap();
        let playlist = PlaylistId::YouTube("PLplaying".into());
        let video = VideoId("AAAAAAAAAAA".into());
        let track = TrackId::YouTube(video.clone());
        store
            .save_listing(&Listing {
                id: playlist.clone(),
                title: "Playing playlist".into(),
                tracks: vec![Track {
                    id: track.clone(),
                    title: "Playing track".into(),
                    artists: Vec::new(),
                    duration_ms: None,
                }],
                unavailable: 0,
                duplicates: 0,
            })
            .unwrap();
        store.replace_session(&[playlist], &[track], 0).unwrap();
        let mut desktop = Desktop::startup(store, public_spotify).unwrap();
        assert!(!desktop.recordings.uses_public_extractor());
        let now = Instant::now();
        desktop.streams.insert(
            desktop.stream_key(video, false),
            now,
            Ok(ResolvedStream {
                url: "https://example.test/audio".into(),
                headers: Default::default(),
                artist: String::new(),
                format_id: "fixture".into(),
            }),
            &[],
        );
        let generation = desktop
            .dispatch(DesktopEvent::Action(UiAction::Resume), now)
            .into_iter()
            .find_map(|effect| match effect {
                DesktopEffect::Load { generation, .. } => Some(generation),
                _ => None,
            })
            .expect("resume uses the cached fixture stream");
        desktop.dispatch(
            DesktopEvent::Player(PlayerEvent::PlaybackRestarted { generation }),
            now,
        );
        assert!(desktop.view().playing);
        let playing = desktop.snapshot().unwrap().clone();
        let host = WindowsHost::new().unwrap();
        let (messages, receiver) = mpsc::channel();
        let mut app = NativeApp {
            host: &host,
            desktop,
            source: Source::new("unused".into()),
            sender: EventSender {
                messages,
                wakeup: Arc::new(|| {}),
            },
            ui: None,
            player: None,
            loaded: None,
            import: None,
            connect: None,
            playback: None,
            fetch: None,
            retiring: RetiringWorkers::default(),
            discord_login: None,
            discord: None,
            published: None,
            deadline: None,
        };
        let action =
            |app: &mut NativeApp<'_>, action| app.handle(DesktopEvent::Action(action)).unwrap();
        let drain_imports = |app: &mut NativeApp<'_>| {
            while app.desktop.importing.is_some() {
                let NativeMessage::Desktop(event) =
                    receiver.recv_timeout(Duration::from_secs(5)).unwrap()
                else {
                    continue;
                };
                app.handle(event).unwrap();
            }
        };
        action(&mut app, UiAction::Import(format!(
            "https://open.spotify.com/playlist/{first}\nhttps://open.spotify.com/intl-th/album/{second}?si=shared"
        )));
        drain_imports(&mut app);
        let view = app.desktop.view();
        assert_eq!(view.playlist_rows[1].count, Some(149));
        assert_eq!(
            view.playlist_rows[1].state,
            PlaylistState::Ready { unavailable: 1 }
        );
        assert_eq!(view.playlist_rows[2].count, Some(2));

        let first_id = PlaylistId::SpotifyPublic(first.into());
        let second_id = PlaylistId::SpotifyPublic(format!("album:{second}"));
        let expected = |positions: std::ops::RangeInclusive<u32>| {
            positions
                .filter(|position| !matches!(position, 49 | 51))
                .map(|position| TrackId::Spotify(format!("{position:022}")))
                .collect::<Vec<_>>()
        };
        let check_saved = |app: &NativeApp<'_>| {
            let store = Store::open(&database).unwrap();
            for (id, positions) in [(&first_id, 1..=151), (&second_id, 152..=153)] {
                let stored = store.weighted_tracks(&[id.clone()]).unwrap();
                assert_eq!(
                    stored.into_iter().map(|track| track.id).collect::<Vec<_>>(),
                    expected(positions)
                );
            }
            assert!(store
                .playlist_history()
                .unwrap()
                .iter()
                .any(|link| link.id == first_id
                    && link.details.as_ref() == Some(&(first.into(), 151))));
            assert_eq!(app.desktop.snapshot(), Some(&playing));
            assert!(app.desktop.view().playing);
        };

        let refresh = || UiAction::Import(format!("https://open.spotify.com/playlist/{first}"));
        for (fault_kind, message) in [("network", "connection"), ("changed", "changed")] {
            std::fs::write(&fault, fault_kind).unwrap();
            action(&mut app, refresh());
            drain_imports(&mut app);
            let view = app.desktop.view();
            assert!(
                matches!(&view.playlist_rows[1].state, PlaylistState::Failed(error) if error.contains(message))
            );
            assert!(view.playlist_rows[1].selected);
            check_saved(&app);
        }

        std::fs::write(&fault, "cancel").unwrap();
        action(&mut app, UiAction::RetryImport(1));
        let deadline = Instant::now() + Duration::from_secs(5);
        while !waiting.is_file() {
            assert!(
                Instant::now() < deadline,
                "worker did not reach its second page"
            );
            thread::sleep(Duration::from_millis(10));
        }
        action(&mut app, UiAction::CancelImport(1));
        assert_eq!(
            app.desktop.view().playlist_rows[1].state,
            PlaylistState::Cancelled
        );
        check_saved(&app);
        std::fs::remove_file(&fault).unwrap();
        action(&mut app, UiAction::RetryImport(1));
        drain_imports(&mut app);
        assert_eq!(app.desktop.view().playlist_rows[1].count, Some(149));

        std::fs::write(&fault, "rate_limited").unwrap();
        action(&mut app, refresh());
        drain_imports(&mut app);
        assert!(
            matches!(&app.desktop.view().playlist_rows[1].state, PlaylistState::Failed(error)
            if error.contains("60 seconds"))
        );
        action(&mut app, UiAction::RetryImport(1));
        assert!(app.desktop.importing.is_none());
        assert!(matches!(
            app.desktop.playlists[1].state,
            ImportState::Queued
        ));
        check_saved(&app);
        app.shutdown_workers();
        drop(app);

        let store = Store::open(&database).unwrap();
        let mut reopened = Desktop::new(store, Recordings::default()).unwrap();
        assert!(matches!(
            reopened.dispatch(DesktopEvent::Action(UiAction::RecallLinks), Instant::now()).as_slice(),
            [DesktopEffect::ShowSavedLinks(links)] if links.iter().any(|link|
                link.id == first_id && link.details == Some((first.into(), 151)))
                && links.iter().any(|link| link.id == second_id
                    && link.id.provider_link() == format!("https://open.spotify.com/album/{second}")
                    && link.details == Some((format!("album:{second}"), 2)))
        ));
    }

    fn offline_spotify_startup(
        directory: &std::path::Path,
        runtime_name: &str,
    ) -> PublicSpotifyImport {
        let runtime = directory.join(runtime_name);
        let python = std::env::var_os("YOURANDY_TEST_PYTHON").map_or_else(
            || std::path::PathBuf::from("python.exe"),
            std::path::PathBuf::from,
        );
        #[cfg(feature = "spotify-public-trial")]
        if let Some(embedded) = python
            .parent()
            .filter(|p| p.join("python312._pth").is_file())
        {
            for entry in std::fs::read_dir(embedded).unwrap() {
                let entry = entry.unwrap();
                let target = runtime.join(entry.file_name());
                if entry.file_type().unwrap().is_file() && !target.exists() {
                    std::fs::copy(entry.path(), target).unwrap();
                }
            }
            return PublicSpotifyImport::startup_trial(directory, Some(runtime_name.into()));
        }
        let worker = SpotifyPublicReader::live(
            python,
            runtime.join("spotify_playlist_reader.py"),
            Duration::from_secs(5),
        );
        if runtime_name == "spotify-public" {
            #[cfg(feature = "spotify-public-trial")]
            assert!(matches!(
                PublicSpotifyImport::startup_trial(directory, None),
                PublicSpotifyImport::Playback(_)
            ));
            PublicSpotifyImport::Playback(worker)
        } else {
            PublicSpotifyImport::Live(worker)
        }
    }

    #[test]
    fn native_worker_reads_only_the_configured_public_spotify_fixture() {
        let dir = tempfile::tempdir().unwrap();
        let database = dir.path().join("public.sqlite3");
        let fixture = dir.path().join("fixture.json");
        std::fs::write(&fixture, r#"{"size": 101, "fault": ""}"#).unwrap();
        let python = std::env::var_os("YOURANDY_TEST_PYTHON").map_or_else(
            || std::path::PathBuf::from("python.exe"),
            std::path::PathBuf::from,
        );
        let script = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("scripts/spotify_playlist_reader.py");
        let reader = SpotifyPublicReader::fixture(python, script, fixture, Duration::from_secs(5));
        let key = "01AAAAAAAAAAAAAAAAAAAA";
        let unrelated = "02BBBBBBBBBBBBBBBBBBBB";
        let desktop = Desktop::new(Store::open(&database).unwrap(), Recordings::default())
            .unwrap()
            .with_public_spotify_fixture(key.into(), reader);
        let host = WindowsHost::new().unwrap();
        let (messages, receiver) = mpsc::channel();
        let mut app = NativeApp {
            host: &host,
            desktop,
            source: Source::new("unused".into()),
            sender: EventSender {
                messages,
                wakeup: Arc::new(|| {}),
            },
            ui: None,
            player: None,
            loaded: None,
            import: None,
            connect: None,
            playback: None,
            fetch: None,
            retiring: RetiringWorkers::default(),
            discord_login: None,
            discord: None,
            published: None,
            deadline: None,
        };
        app.handle(DesktopEvent::Action(UiAction::Import(format!(
            "https://open.spotify.com/playlist/{unrelated}\nhttps://open.spotify.com/playlist/{key}"
        ))))
        .unwrap();
        loop {
            let NativeMessage::Desktop(event) =
                receiver.recv_timeout(Duration::from_secs(5)).unwrap()
            else {
                continue;
            };
            let imported = matches!(event, DesktopEvent::Imported { .. });
            app.handle(event).unwrap();
            if imported {
                break;
            }
        }
        let view = app.desktop.view();
        assert!(
            matches!(&view.playlist_rows[1].state, PlaylistState::Failed(message) if message.contains("unavailable"))
        );
        assert_eq!(view.playlist_rows[2].count, Some(98));
        assert!(matches!(
            view.playlist_rows[2].state,
            PlaylistState::Ready { unavailable: 2 }
        ));
        let history = Store::open(&database).unwrap().playlist_history().unwrap();
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].id, PlaylistId::SpotifyPublic(key.into()));
        assert_eq!(
            history[0].details.as_ref().map(|(_, count)| *count),
            Some(101)
        );
        app.shutdown_workers();
    }

    #[test]
    fn native_spotify_playback_startup_imports_two_playlists_for_play_and_shuffle() {
        use std::io::{BufRead, BufReader};

        let dir = tempfile::tempdir().unwrap();
        let database = dir.path().join("recordings.sqlite3");
        let runtime = dir.path().join("spotify-public");
        std::fs::create_dir(&runtime).unwrap();
        std::fs::write(
            runtime.join("spotify_playlist_reader.py"),
            r#"import json, sys
key, mode = sys.argv[1:]
assert mode == '--live'
songs = {
    '4gQ2gCA3cLpJB7numF0stD': [(1, 'First Song')],
    '3AcK9G6kMd3Tb0A5bZ0Q1m': [(2, 'Next Song'), (3, 'Removed Song')]
        + [(song, f'Track {song}') for song in range(4, 3001)],
}[key]
def emit(**record):
    print(json.dumps(record), flush=True)
emit(type='header', id=key, title=key, revision='1', total=len(songs))
for position, (song, title) in enumerate(songs, 1):
    emit(type='item', position=position, kind='track', uri=f'spotify:track:{song:022}',
         title=title, artists=['Fixture Artist'], duration_ms=210000)
emit(type='end', id=key, revision='1', rows=len(songs), ended=True)
"#,
        )
        .unwrap();
        let public_spotify = offline_spotify_startup(dir.path(), "spotify-public");
        let first = "4gQ2gCA3cLpJB7numF0stD";
        let second = "3AcK9G6kMd3Tb0A5bZ0Q1m";
        let tracks: Vec<_> = (1..=3_000)
            .map(|song| TrackId::Spotify(format!("{song:022}")))
            .collect();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let media_url = format!("http://{}", listener.local_addr().unwrap());
        listener.set_nonblocking(true).unwrap();
        let media = thread::spawn(move || {
            for path in ["a", "b"] {
                let deadline = Instant::now() + Duration::from_secs(10);
                let mut socket = loop {
                    match listener.accept() {
                        Ok((socket, _)) => break socket,
                        Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                            assert!(Instant::now() < deadline, "no media probe for {path}");
                            thread::sleep(Duration::from_millis(5));
                        }
                        Err(error) => panic!("media probe accept failed: {error}"),
                    }
                };
                socket.set_nonblocking(false).unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(3)))
                    .unwrap();
                let mut lines = BufReader::new(&socket).lines().map(Result::unwrap);
                assert_eq!(lines.next().unwrap(), format!("GET /{path} HTTP/1.1"));
                assert!(lines
                    .take_while(|line| !line.is_empty())
                    .any(|line| line.eq_ignore_ascii_case("range: bytes=0-0")));
                write!(socket, "HTTP/1.1 206 Partial Content\r\nContent-Length: 1\r\nConnection: close\r\n\r\nx").unwrap();
            }
        });
        let script = dir.path().join("extractor.ps1");
        std::fs::write(
            &script,
            r#"
switch ($args[-1]) {
    'ytsearch5:First Song Fixture Artist' {
        '{"id":"AAAAAAAAAAA","title":"First Song","artist":"Fixture Artist","duration":210}'
    }
    'ytsearch5:Next Song Fixture Artist' {
        '{"id":"BBBBBBBBBBB","title":"Next Song","artist":"Fixture Artist","duration":210}'
    }
    'ytsearch5:Removed Song Fixture Artist' {
        '{"id":"CCCCCCCCCCC","title":"Removed Song","artist":"Fixture Artist","duration":210}'
    }
    'https://www.youtube.com/watch?v=AAAAAAAAAAA' {
        '{"id":"AAAAAAAAAAA","formats":[{"format_id":"251","url":"MEDIA_URL/a","acodec":"opus","vcodec":"none","abr":128}]}'
    }
    'https://www.youtube.com/watch?v=BBBBBBBBBBB' {
        '{"id":"BBBBBBBBBBB","formats":[{"format_id":"251","url":"MEDIA_URL/b","acodec":"opus","vcodec":"none","abr":128}]}'
    }
    'https://www.youtube.com/watch?v=CCCCCCCCCCC' {
        [Console]::Error.WriteLine('ERROR: [youtube] CCCCCCCCCCC: Video unavailable')
        exit 1
    }
    default { exit 2 }
}
"#
            .replace("MEDIA_URL", &media_url),
        )
        .unwrap();
        let source = Source::with_prefix(
            std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap())
                .join("System32/WindowsPowerShell/v1.0/powershell.exe"),
            vec![
                "-NoProfile".into(),
                "-ExecutionPolicy".into(),
                "Bypass".into(),
                "-File".into(),
                script.to_str().unwrap().to_owned(),
            ],
        );
        let desktop = Desktop::startup(Store::open(&database).unwrap(), public_spotify).unwrap();
        assert!(desktop.recordings.uses_public_extractor());
        let host = WindowsHost::new().unwrap();
        let (messages, receiver) = mpsc::channel();
        let mut app = NativeApp {
            host: &host,
            desktop,
            source,
            sender: EventSender {
                messages,
                wakeup: Arc::new(|| {}),
            },
            ui: None,
            player: None,
            loaded: None,
            import: None,
            connect: None,
            playback: None,
            fetch: None,
            retiring: RetiringWorkers::default(),
            discord_login: None,
            discord: None,
            published: None,
            deadline: None,
        };
        app.handle(DesktopEvent::Action(UiAction::Import(format!(
            "https://open.spotify.com/playlist/{first}\nhttps://open.spotify.com/intl-th/playlist/{second}?si=shared"
        ))))
        .unwrap();
        while app.desktop.importing.is_some() {
            let NativeMessage::Desktop(event) =
                receiver.recv_timeout(Duration::from_secs(5)).unwrap()
            else {
                continue;
            };
            app.handle(event).unwrap();
        }
        assert_eq!(app.desktop.view().playlist_rows[1].count, Some(1));
        assert_eq!(app.desktop.view().playlist_rows[2].count, Some(2_999));
        assert!(app.fetch.is_none() && app.playback.is_none());
        assert!(Store::open(&database).unwrap().resume().unwrap().is_none());
        app.handle(DesktopEvent::Action(UiAction::PlayInOrder))
            .unwrap();
        let saved = Store::open(&database).unwrap().resume().unwrap().unwrap();
        let playlists = [first, second].map(|id| PlaylistId::SpotifyPublic(id.into()));
        assert_eq!(saved.playlists, playlists);
        assert!(saved.entries.iter().all(|entry| entry.spotify_public));
        assert!(saved.entries.iter().map(|entry| &entry.id).eq(&tracks));
        assert_eq!(
            app.desktop.recording_job.as_ref().map(|job| &job.track.id),
            Some(&tracks[0])
        );
        let mut loads = Vec::new();
        loop {
            let NativeMessage::Desktop(event) =
                receiver.recv_timeout(Duration::from_secs(5)).unwrap()
            else {
                panic!("unexpected native window event");
            };
            if let DesktopEvent::PreparedRecording { result, .. } = &event {
                assert!(
                    result.as_ref().is_ok_and(|rows| rows.len() == 1),
                    "{result:?}"
                );
            }
            if let DesktopEvent::Fetched { video, result, .. } = &event {
                let removed = video.0 == "CCCCCCCCCCC";
                if removed {
                    assert!(matches!(result, Err(SourceError::Removed(_))), "{result:?}");
                } else {
                    assert!(result.is_ok(), "{result:?}");
                }
                // Check the player handoff without opening any fixture URL.
                let effects = app.desktop.dispatch(event, Instant::now());
                for effect in effects {
                    if let DesktopEffect::Load {
                        generation,
                        stream,
                        offset_ms,
                        ..
                    } = effect
                    {
                        assert_eq!(stream.format_id, "251");
                        assert_eq!(stream.url, format!("{media_url}/a"));
                        assert_eq!(offset_ms, 0);
                        loads.push(generation);
                    }
                }
                if removed {
                    assert!(
                        app.desktop.status.error().is_none(),
                        "{:?}",
                        app.desktop.status.error()
                    );
                    break;
                }
            } else {
                app.handle(event).unwrap();
            }
        }
        assert_eq!(loads.len(), 1);
        assert!(app.desktop.streams.is_fresh(
            &StreamKey {
                video: VideoId("BBBBBBBBBBB".into()),
                offline: false,
            },
            Instant::now(),
        ));
        assert!(matches!(
            app.desktop.streams.take_fresh(
                &StreamKey {
                    video: VideoId("CCCCCCCCCCC".into()),
                    offline: false,
                },
                Instant::now(),
            ),
            Some(Err(SourceError::Removed(_)))
        ));
        media.join().unwrap();
        for (track, id) in tracks
            .iter()
            .zip(["AAAAAAAAAAA", "BBBBBBBBBBB", "CCCCCCCCCCC"])
        {
            assert_eq!(
                app.desktop
                    .store
                    .borrow()
                    .recording_match(crate::store::RecordingScope::Public, track)
                    .unwrap(),
                Some(crate::store::StoredMatch::Automatic(VideoId(id.into())))
            );
        }
        assert_eq!(app.desktop.discord_generation(), None);
        app.desktop.dispatch(
            DesktopEvent::Player(PlayerEvent::PlaybackRestarted {
                generation: loads[0],
            }),
            Instant::now(),
        );
        assert_eq!(app.desktop.discord_generation(), Some(loads[0]));
        app.handle(DesktopEvent::Action(UiAction::Close)).unwrap();
        assert_eq!(app.desktop.discord_generation(), Some(loads[0]));
        app.desktop
            .dispatch(DesktopEvent::Action(UiAction::PlayPause), Instant::now());
        assert_eq!(app.desktop.discord_generation(), None);
        app.handle(DesktopEvent::Action(UiAction::AddOpening(1)))
            .unwrap();
        let effects = app
            .desktop
            .dispatch(DesktopEvent::Action(UiAction::Shuffle), Instant::now());
        assert!(effects.iter().any(|effect| matches!(effect,
            DesktopEffect::Load { stream, offset_ms: 0, .. }
                if stream.format_id == "251" && stream.url == format!("{media_url}/b"))));
        let saved = Store::open(&database).unwrap().resume().unwrap().unwrap();
        assert_eq!(saved.playlists, playlists);
        assert_eq!(saved.entries.len(), tracks.len());
        assert_eq!(saved.entries[0].id, tracks[1]);
        assert!(saved.entries[0].pinned && saved.entries[0].spotify_public);
        app.shutdown_workers();
    }

    #[test]
    fn immediate_exit_joins_a_previously_cancelled_import() {
        let dir = tempfile::tempdir().unwrap();
        let host = WindowsHost::new().unwrap();
        let mut desktop = Desktop::new(
            Store::open(&dir.path().join("test.sqlite3")).unwrap(),
            Recordings::default(),
        )
        .unwrap();
        desktop.dispatch(
            DesktopEvent::Action(UiAction::Import("PLfixture".into())),
            Instant::now(),
        );
        let (attempt, row, _) = desktop.importing.unwrap();
        let (released, release) = mpsc::channel();
        let (done, finished) = mpsc::channel();
        let worker = Worker::start("retiring fixture", move |cancel| {
            release.recv_timeout(Duration::from_secs(5)).unwrap();
            assert!(cancel.load(Ordering::Acquire));
            thread::sleep(Duration::from_millis(100));
            done.send(()).unwrap();
        })
        .unwrap();
        let mut app = NativeApp {
            host: &host,
            desktop,
            source: Source::new("unused".into()),
            sender: EventSender {
                messages: mpsc::channel().0,
                wakeup: Arc::new(|| {}),
            },
            ui: None,
            player: None,
            loaded: None,
            import: Some((attempt, worker)),
            connect: None,
            playback: None,
            fetch: None,
            retiring: RetiringWorkers::default(),
            discord_login: None,
            discord: None,
            published: None,
            deadline: None,
        };
        // Cancellation must return while the worker is still waiting for our signal.
        assert!(!app
            .handle(DesktopEvent::Action(UiAction::CancelImport(row)))
            .unwrap());
        released.send(()).unwrap();
        assert!(app.handle(DesktopEvent::Action(UiAction::Exit)).unwrap());
        assert_eq!(finished.try_recv(), Ok(()));
    }
}
