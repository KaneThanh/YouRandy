//! Match only the queue entry requested by the current Session generation.
//! Workers return data to the owner thread, which validates it before saving.
use url::Url;

use crate::catalog::{InputError, Track, TrackId, VideoId};
use crate::formats::ResolvedStream;
use crate::matching::{choose_recording, Candidate, MatchDecision};
use crate::session::Failure;
use crate::source::SourceError;
use crate::store::{RecordingScope, Store, StoreError, StoredMatch};

#[derive(Debug, PartialEq, Eq)]
pub enum Lookup {
    Video(VideoId),
    Search(Track),
}

enum Pending {
    Search(Track, bool),
    Stream {
        track: TrackId,
        video: VideoId,
        public: bool,
    },
}

#[derive(Default, PartialEq, Eq)]
enum PublicRecordings {
    #[default]
    Disabled,
    Fixture,
    Extractor,
}

/// The desktop's default does not send Spotify metadata to a playback source.
/// The fixture account constructor is for local tests of that workflow.
#[derive(Default)]
pub struct Recordings {
    fixture_account: Option<String>,
    public: PublicRecordings,
    pending: Option<(u64, Pending)>,
}

impl Recordings {
    pub(crate) fn fixture_enabled(&self) -> bool {
        self.fixture_account.is_some()
    }

    pub fn with_fixture_account(account: String) -> Self {
        Self {
            fixture_account: Some(account),
            ..Self::default()
        }
    }

    pub fn with_public_fixture() -> Self {
        Self {
            public: PublicRecordings::Fixture,
            ..Self::default()
        }
    }

    /// Allow an explicitly configured desktop to use its source for public recordings.
    pub fn with_public_extractor() -> Self {
        Self {
            public: PublicRecordings::Extractor,
            ..Self::default()
        }
    }

    pub(crate) fn enable_public_fixture(&mut self) {
        self.public = PublicRecordings::Fixture;
    }

    pub(crate) fn uses_public_extractor(&self) -> bool {
        self.public == PublicRecordings::Extractor
    }

    pub fn begin(
        &mut self,
        generation: u64,
        track: TrackId,
        store: &Store,
    ) -> Result<Lookup, Failure> {
        self.begin_scoped(generation, track, false, store)
    }

    pub fn begin_scoped(
        &mut self,
        generation: u64,
        track: TrackId,
        public: bool,
        store: &Store,
    ) -> Result<Lookup, Failure> {
        self.pending = None;
        let lookup = self.lookup_scoped(&track, public, store)?;
        let pending = match &lookup {
            Lookup::Video(video) => Pending::Stream {
                track,
                video: video.clone(),
                public,
            },
            Lookup::Search(metadata) => Pending::Search(metadata.clone(), public),
        };
        self.pending = Some((generation, pending));
        Ok(lookup)
    }

    pub(crate) fn lookup_scoped(
        &self,
        track: &TrackId,
        public: bool,
        store: &Store,
    ) -> Result<Lookup, Failure> {
        if let TrackId::YouTube(video) = track {
            return Ok(Lookup::Video(video.clone()));
        }
        let scope = self.scope(track, public, store)?;
        match store.recording_match(scope, track).map_err(local_error)? {
            Some(StoredMatch::Manual(video) | StoredMatch::Automatic(video)) => {
                Ok(Lookup::Video(video))
            }
            Some(StoredMatch::NeedsReview) => Err(needs_review()),
            None => store
                .track(track)
                .map_err(local_error)?
                .map(Lookup::Search)
                .ok_or_else(|| {
                    Failure::Unavailable("The saved Spotify track was not found".into())
                }),
        }
    }

    /// The video a track plays from, if it has one: its own, or a confirmed Spotify match.
    pub fn video(&self, track: &TrackId, public: bool, store: &Store) -> Option<VideoId> {
        match track {
            TrackId::YouTube(video) => Some(video.clone()),
            TrackId::Spotify(_) => {
                let scope = self.scope(track, public, store).ok()?;
                match store.recording_match(scope, track).ok().flatten()? {
                    StoredMatch::Manual(video) | StoredMatch::Automatic(video) => Some(video),
                    StoredMatch::NeedsReview => None,
                }
            }
        }
    }

    pub fn cancel(&mut self, generation: u64) {
        self.pending.take_if(|(active, _)| *active == generation);
    }

    pub fn disconnect(&mut self) {
        self.fixture_account = None;
        self.pending.take_if(|(_, job)| {
            matches!(
                job,
                Pending::Search(_, false)
                    | Pending::Stream {
                        track: TrackId::Spotify(_),
                        public: false,
                        ..
                    }
            )
        });
    }

    pub fn complete_search(
        &mut self,
        generation: u64,
        result: Result<Vec<Candidate>, SourceError>,
        store: &mut Store,
    ) -> Option<Result<VideoId, Failure>> {
        let (_, Pending::Search(track, public)) = self
            .pending
            .take_if(|(active, job)| *active == generation && matches!(job, Pending::Search(..)))?
        else {
            unreachable!();
        };
        let result = self.save_search(&track, public, result, store);
        if let Ok(video) = &result {
            self.pending = Some((
                generation,
                Pending::Stream {
                    track: track.id,
                    video: video.clone(),
                    public,
                },
            ));
        }
        Some(result)
    }

    pub(crate) fn save_search(
        &self,
        track: &Track,
        public: bool,
        result: Result<Vec<Candidate>, SourceError>,
        store: &mut Store,
    ) -> Result<VideoId, Failure> {
        let scope = self.scope(&track.id, public, store)?;
        // Respect a choice saved while this search was running.
        match store
            .recording_match(scope, &track.id)
            .map_err(local_error)?
        {
            Some(StoredMatch::Manual(video) | StoredMatch::Automatic(video)) => return Ok(video),
            Some(StoredMatch::NeedsReview) => return Err(needs_review()),
            None => {}
        }
        // Only a completed lookup can mark an entry for review.
        let candidates = result.map_err(|error| Failure::Network(error.to_string()))?;
        match choose_recording(track, &candidates) {
            MatchDecision::Accepted(video) => {
                store
                    .save_recording_match(scope, &track.id, &StoredMatch::Automatic(video.clone()))
                    .map_err(local_error)?;
                Ok(video)
            }
            MatchDecision::NeedsReview(candidates) => {
                store
                    .save_recording_review(scope, &track.id, &candidates)
                    .map_err(local_error)?;
                Err(needs_review())
            }
        }
    }

    pub fn complete_stream(
        &mut self,
        generation: u64,
        result: Result<ResolvedStream, SourceError>,
        store: &mut Store,
    ) -> Option<Result<(VideoId, ResolvedStream), Failure>> {
        let (
            _,
            Pending::Stream {
                track,
                video,
                public,
            },
        ) = self.pending.take_if(|(active, job)| {
            *active == generation && matches!(job, Pending::Stream { .. })
        })?
        else {
            unreachable!();
        };
        let scope = if matches!(track, TrackId::Spotify(_)) {
            match self.scope(&track, public, store) {
                Ok(scope) => Some(scope),
                Err(error) => return Some(Err(error)),
            }
        } else {
            None
        };
        Some(match result {
            Ok(stream) => Ok((video, stream)),
            Err(SourceError::Removed(detail)) => {
                if let Some(scope) = scope {
                    match store.invalidate_recording_match(scope, &track, &video) {
                        Ok(true) => return Some(Err(needs_review())),
                        Ok(false) => {}
                        Err(error) => return Some(Err(local_error(error))),
                    }
                }
                Err(Failure::Removed(detail))
            }
            Err(SourceError::Unavailable(detail) | SourceError::Unsupported(detail)) => {
                Err(Failure::Unavailable(detail))
            }
            Err(error) => Err(Failure::Network(error.to_string())),
        })
    }

    pub fn confirm(
        &mut self,
        track: &TrackId,
        video: VideoId,
        store: &mut Store,
    ) -> Result<(), Failure> {
        self.confirm_scoped(track, false, video, store)
    }

    pub fn confirm_scoped(
        &mut self,
        track: &TrackId,
        public: bool,
        video: VideoId,
        store: &mut Store,
    ) -> Result<(), Failure> {
        let scope = self.scope(track, public, store)?;
        if store.track(track).map_err(local_error)?.is_none() {
            return Err(Failure::Unavailable(
                "The saved Spotify track was not found".into(),
            ));
        }
        store
            .save_recording_match(scope, track, &StoredMatch::Manual(video))
            .map_err(local_error)
    }

    pub(crate) fn items(
        &self,
        public: bool,
        store: &Store,
    ) -> Result<Vec<crate::store::RecordingItem>, Failure> {
        match self.enabled_scope(public, store)? {
            Some(scope) => store.recording_items(scope).map_err(local_error),
            None => Ok(Vec::new()),
        }
    }

    pub(crate) fn dismiss(
        &self,
        track: &TrackId,
        public: bool,
        store: &mut Store,
    ) -> Result<(), Failure> {
        let scope = self.scope(track, public, store)?;
        store.dismiss_review(scope, track).map_err(local_error)
    }

    pub(crate) fn forget(
        &self,
        track: &TrackId,
        public: bool,
        video: &VideoId,
        store: &mut Store,
    ) -> Result<bool, Failure> {
        let scope = self.scope(track, public, store)?;
        store
            .forget_recording(scope, track, video)
            .map_err(local_error)
    }

    pub fn review_keys(&self, store: &Store) -> Result<Vec<TrackId>, Failure> {
        self.review_keys_scoped(false, store)
    }

    pub fn review_keys_scoped(&self, public: bool, store: &Store) -> Result<Vec<TrackId>, Failure> {
        match self.enabled_scope(public, store)? {
            Some(scope) => store.recording_review_keys(scope).map_err(local_error),
            None => Ok(Vec::new()),
        }
    }

    pub fn review(
        &self,
        track: &TrackId,
        store: &Store,
    ) -> Result<Option<Vec<Candidate>>, Failure> {
        self.review_scoped(track, false, store)
    }

    pub fn review_scoped(
        &self,
        track: &TrackId,
        public: bool,
        store: &Store,
    ) -> Result<Option<Vec<Candidate>>, Failure> {
        match self.enabled_scope(public, store)? {
            Some(scope) => store.recording_review(scope, track).map_err(local_error),
            None => Ok(None),
        }
    }

    fn enabled_scope(
        &self,
        public: bool,
        store: &Store,
    ) -> Result<Option<RecordingScope<'_>>, Failure> {
        if public {
            return Ok(
                (self.public != PublicRecordings::Disabled).then_some(RecordingScope::Public)
            );
        }
        let Some(account) = self.fixture_account.as_deref() else {
            return Ok(None);
        };
        Ok(
            (store.spotify_account().map_err(local_error)?.as_deref() == Some(account))
                .then_some(RecordingScope::Account(account)),
        )
    }

    fn scope(
        &self,
        track: &TrackId,
        public: bool,
        store: &Store,
    ) -> Result<RecordingScope<'_>, Failure> {
        let scope = self.enabled_scope(public, store)?.ok_or_else(|| {
            Failure::Unavailable("Spotify-to-YouTube playback is unavailable in this build".into())
        })?;
        if public && !store.is_public_spotify_track(track).map_err(local_error)? {
            return Err(Failure::Unavailable(
                "The saved public Spotify track was not found".into(),
            ));
        }
        Ok(scope)
    }
}

fn local_error(error: StoreError) -> Failure {
    Failure::Network(format!(
        "Could not read or save the recording choice. {error}"
    ))
}

fn needs_review() -> Failure {
    Failure::NeedsRecording("Choose a recording for this Spotify track".into())
}

/// Accept a YouTube video ID or a video link. No media is fetched at confirmation.
pub fn parse_video(input: &str) -> Result<VideoId, InputError> {
    const INVALID: InputError = InputError("Paste a valid YouTube video link or video ID");
    let input = input.trim();
    let id = VideoId(input.into());
    if id.is_valid() {
        return Ok(id);
    }
    let url = Url::parse(input).map_err(|_| INVALID)?;
    if !matches!(url.scheme(), "http" | "https")
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(INVALID);
    }
    let path: Vec<_> = url.path().split('/').collect();
    let id = match (url.host_str(), path.as_slice()) {
        (Some("youtu.be"), ["", id]) => VideoId((*id).into()),
        (
            Some("youtube.com" | "www.youtube.com" | "m.youtube.com" | "music.youtube.com"),
            ["", "watch"],
        ) => {
            let mut ids = url.query_pairs().filter(|(key, _)| key == "v");
            let (_, id) = ids.next().ok_or(INVALID)?;
            if ids.next().is_some() {
                return Err(INVALID);
            }
            VideoId(id.into_owned())
        }
        (
            Some("youtube.com" | "www.youtube.com" | "m.youtube.com"),
            ["", "shorts" | "live" | "embed", id],
        ) => VideoId((*id).into()),
        _ => return Err(INVALID),
    };
    id.is_valid().then_some(id).ok_or(INVALID)
}
