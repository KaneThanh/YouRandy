//! Match only the queue entry requested by the current Session generation.
//! Workers return data to the owner thread, which validates it before saving.
use url::Url;

use crate::catalog::{InputError, Track, TrackId, VideoId};
use crate::formats::ResolvedStream;
use crate::matching::{choose_recording, Candidate, MatchDecision};
use crate::session::Failure;
use crate::source::SourceError;
use crate::store::{Store, StoreError, StoredMatch};

#[derive(Debug, PartialEq, Eq)]
pub enum Lookup {
    Video(VideoId),
    Search(Track),
}

enum Pending {
    Search(Track),
    Stream { track: TrackId, video: VideoId },
}

/// The desktop's default does not send Spotify metadata to a playback source.
/// The fixture account constructor is for local tests of that workflow.
#[derive(Default)]
pub struct Recordings {
    fixture_account: Option<String>,
    pending: Option<(u64, Pending)>,
}

impl Recordings {
    pub(crate) fn fixture_enabled(&self) -> bool {
        self.fixture_account.is_some()
    }

    pub fn with_fixture_account(account: String) -> Self {
        Self {
            fixture_account: Some(account),
            pending: None,
        }
    }

    pub fn begin(
        &mut self,
        generation: u64,
        track: TrackId,
        store: &Store,
    ) -> Result<Lookup, Failure> {
        self.pending = None;
        let video = match &track {
            TrackId::YouTube(video) => video.clone(),
            TrackId::Spotify(_) => {
                let account = self.account(store)?;
                match store
                    .recording_match(account, &track)
                    .map_err(local_error)?
                {
                    Some(StoredMatch::Manual(video) | StoredMatch::Automatic(video)) => video,
                    Some(StoredMatch::NeedsReview) => return Err(needs_review()),
                    None => {
                        let metadata =
                            store.track(&track).map_err(local_error)?.ok_or_else(|| {
                                Failure::Unavailable("The saved Spotify track was not found".into())
                            })?;
                        self.pending = Some((generation, Pending::Search(metadata.clone())));
                        return Ok(Lookup::Search(metadata));
                    }
                }
            }
        };
        self.pending = Some((
            generation,
            Pending::Stream {
                track,
                video: video.clone(),
            },
        ));
        Ok(Lookup::Video(video))
    }

    /// The video a track plays from, if it has one: its own, or a confirmed Spotify match.
    pub fn video(&self, track: &TrackId, store: &Store) -> Option<VideoId> {
        match track {
            TrackId::YouTube(video) => Some(video.clone()),
            TrackId::Spotify(_) => {
                let account = self.current_account(store).ok().flatten()?;
                match store.recording_match(account, track).ok().flatten()? {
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
        if self.pending.as_ref().is_some_and(|(_, job)| {
            !matches!(
                job,
                Pending::Stream {
                    track: TrackId::YouTube(_),
                    ..
                }
            )
        }) {
            self.pending = None;
        }
    }

    pub fn complete_search(
        &mut self,
        generation: u64,
        result: Result<Vec<Candidate>, SourceError>,
        store: &mut Store,
    ) -> Option<Result<VideoId, Failure>> {
        let (_, Pending::Search(track)) = self
            .pending
            .take_if(|(active, job)| *active == generation && matches!(job, Pending::Search(_)))?
        else {
            unreachable!();
        };
        let account = self.current_account(store).transpose()?;
        let result = account.and_then(|account| {
            // A user can confirm a recording while this search is running.
            // Use their saved choice even if the search subsequently fails.
            if let Some(StoredMatch::Manual(video)) = store
                .recording_match(account, &track.id)
                .map_err(local_error)?
            {
                return Ok(video);
            }
            // A failed lookup is retryable. Only a completed lookup can mark
            // an entry for review, even if the completed list is empty.
            let candidates = result.map_err(|error| Failure::Network(error.to_string()))?;
            match choose_recording(&track, &candidates) {
                MatchDecision::Accepted(video) => {
                    store
                        .save_recording_match(
                            account,
                            &track.id,
                            &StoredMatch::Automatic(video.clone()),
                        )
                        .map_err(local_error)?;
                    Ok(video)
                }
                MatchDecision::NeedsReview(candidates) => {
                    store
                        .save_recording_review(account, &track.id, &candidates)
                        .map_err(local_error)?;
                    Err(needs_review())
                }
            }
        });
        if let Ok(video) = &result {
            self.pending = Some((
                generation,
                Pending::Stream {
                    track: track.id,
                    video: video.clone(),
                },
            ));
        }
        Some(result)
    }

    pub fn complete_stream(
        &mut self,
        generation: u64,
        result: Result<ResolvedStream, SourceError>,
        store: &mut Store,
    ) -> Option<Result<(VideoId, ResolvedStream), Failure>> {
        let (_, Pending::Stream { track, video }) = self.pending.take_if(|(active, job)| {
            *active == generation && matches!(job, Pending::Stream { .. })
        })?
        else {
            unreachable!();
        };
        let account = if matches!(track, TrackId::Spotify(_)) {
            match self.current_account(store) {
                Ok(Some(account)) => Some(account),
                Ok(None) => return None,
                Err(error) => return Some(Err(error)),
            }
        } else {
            None
        };
        Some(match result {
            Ok(stream) => Ok((video, stream)),
            Err(error @ (SourceError::Unavailable(_) | SourceError::Removed(_))) => {
                if let Some(account) = account {
                    match store.invalidate_recording_match(account, &track, &video) {
                        Ok(true) => return Some(Err(needs_review())),
                        Ok(false) => {}
                        Err(error) => return Some(Err(local_error(error))),
                    }
                }
                Err(match error {
                    SourceError::Removed(detail) => Failure::Removed(detail),
                    other => Failure::Unavailable(other.to_string()),
                })
            }
            Err(SourceError::Unsupported(detail)) => Err(Failure::Unavailable(detail)),
            Err(error) => Err(Failure::Network(error.to_string())),
        })
    }

    pub fn confirm(
        &mut self,
        track: &TrackId,
        video: VideoId,
        store: &mut Store,
    ) -> Result<(), Failure> {
        let account = self.account(store)?;
        if store.track(track).map_err(local_error)?.is_none() {
            return Err(Failure::Unavailable(
                "The saved Spotify track was not found".into(),
            ));
        }
        store
            .save_recording_match(account, track, &StoredMatch::Manual(video))
            .map_err(local_error)
    }

    pub fn review_keys(&self, store: &Store) -> Result<Vec<TrackId>, Failure> {
        let Some(account) = self.current_account(store)? else {
            return Ok(Vec::new());
        };
        store.recording_review_keys(account).map_err(local_error)
    }

    pub fn review(
        &self,
        track: &TrackId,
        store: &Store,
    ) -> Result<Option<Vec<Candidate>>, Failure> {
        let Some(account) = self.current_account(store)? else {
            return Ok(None);
        };
        store.recording_review(account, track).map_err(local_error)
    }

    fn current_account(&self, store: &Store) -> Result<Option<&str>, Failure> {
        let Some(account) = self.fixture_account.as_deref() else {
            return Ok(None);
        };
        Ok(
            (store.spotify_account().map_err(local_error)?.as_deref() == Some(account))
                .then_some(account),
        )
    }

    fn account(&self, store: &Store) -> Result<&str, Failure> {
        self.current_account(store)?.ok_or_else(|| {
            Failure::Unavailable("Spotify-to-YouTube playback is unavailable in this build".into())
        })
    }
}

fn local_error(error: StoreError) -> Failure {
    Failure::Network(format!(
        "Could not read or save the recording choice. {error}"
    ))
}

fn needs_review() -> Failure {
    Failure::Unavailable("Choose a recording for this Spotify track".into())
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
