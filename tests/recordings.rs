#![cfg(windows)]

use rand::SeedableRng;
use std::time::{Duration, Instant};
use tempfile::{tempdir, TempDir};
use yourandy::{
    catalog::{Listing, PlaylistId, Track, TrackId, VideoId},
    formats::ResolvedStream,
    matching::Candidate,
    player::PlayerEvent,
    recordings::{parse_video, Lookup, Recordings},
    session::{Effect, Failure, Input, Session},
    shuffle::build_queue,
    source::SourceError,
    store::{RecordingScope, Store, StoredMatch},
};

const ACCOUNT: &str = "fixture-account";

fn video(ch: char) -> VideoId {
    VideoId(ch.to_string().repeat(11))
}

fn track(id: &str) -> TrackId {
    TrackId::Spotify(id.into())
}

fn metadata(id: &str) -> Track {
    Track {
        id: track(id),
        title: format!("Song {id}"),
        artists: vec!["An Artist".into()],
        duration_ms: Some(180_000),
    }
}

fn candidate(id: &str, ch: char) -> Candidate {
    Candidate {
        video_id: video(ch),
        title: format!("Song {id}"),
        artists: vec!["An Artist".into()],
        channel: Some("An Artist - Topic".into()),
        duration_ms: Some(180_000),
        official: true,
    }
}

fn stream() -> ResolvedStream {
    ResolvedStream {
        artist: String::new(),
        format_id: "opus".into(),
        url: "https://fixture.invalid/stream".into(),
        headers: Default::default(),
    }
}

struct Fixture {
    dir: TempDir,
    db: Store,
    playback: Session,
    recordings: Recordings,
    start: Instant,
    public: bool,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempdir().unwrap();
        let db = Store::open(&dir.path().join("music.db")).unwrap();
        Self {
            dir,
            db,
            playback: Session::default(),
            recordings: Recordings::with_fixture_account(ACCOUNT.into()),
            start: Instant::now(),
            public: false,
        }
    }

    fn public() -> Self {
        Self {
            recordings: Recordings::with_public_fixture(),
            public: true,
            ..Self::new()
        }
    }

    fn reopen(&mut self) {
        self.db = Store::open(&self.dir.path().join("music.db")).unwrap();
        self.playback = Session::default();
        self.recordings = if self.public {
            Recordings::with_public_fixture()
        } else {
            Recordings::with_fixture_account(ACCOUNT.into())
        };
    }

    fn listing(&mut self, tracks: Vec<Track>) -> PlaylistId {
        let id = if self.public {
            PlaylistId::SpotifyPublic("fixture".into())
        } else {
            PlaylistId::Spotify("fixture".into())
        };
        let listing = Listing {
            id: id.clone(),
            title: "Fixture playlist".into(),
            tracks,
            unavailable: 0,
            duplicates: 0,
        };
        if self.public {
            self.db.save_public_spotify_listing(&listing).unwrap();
        } else {
            self.db.save_spotify_listing(ACCOUNT, &listing).unwrap();
        }
        id
    }

    fn commit_abc(&mut self) -> (u64, Lookup) {
        let playlist = self.listing(vec![metadata("A"), metadata("B"), metadata("C")]);
        let snapshot = self
            .db
            .replace_session(&[playlist], &[track("A"), track("B"), track("C")], 1)
            .unwrap();
        let effects = self.send(0, Input::Committed(snapshot));
        self.lookup(&effects)
    }

    fn send(&mut self, ms: u64, input: Input) -> Vec<Effect> {
        let now = self.start + Duration::from_millis(ms);
        let mut effects = self.playback.dispatch(input, now);
        let mut index = 0;
        while index < effects.len() {
            match &effects[index] {
                Effect::Cancel { generation } => self.recordings.cancel(*generation),
                Effect::Checkpoint { id, value } => {
                    effects.extend(self.playback.dispatch(
                        Input::Saved {
                            id: *id,
                            result: self.db.checkpoint(value).map_err(|error| error.to_string()),
                        },
                        now,
                    ));
                }
                _ => {}
            }
            index += 1;
        }
        effects
    }

    fn lookup(&mut self, effects: &[Effect]) -> (u64, Lookup) {
        let (generation, track) = effects
            .iter()
            .find_map(|effect| match effect {
                Effect::Resolve { generation, track } => Some((*generation, track.clone())),
                _ => None,
            })
            .expect("current queue entry should resolve");
        (
            generation,
            self.recordings
                .begin_scoped(generation, track, self.public, &self.db)
                .unwrap(),
        )
    }

    fn finish_search(
        &mut self,
        generation: u64,
        candidates: Vec<Candidate>,
    ) -> Result<VideoId, Failure> {
        self.recordings
            .complete_search(generation, Ok(candidates), &mut self.db)
            .unwrap()
    }

    fn finish_stream(&mut self, generation: u64, ms: u64) -> Vec<Effect> {
        let result = self
            .recordings
            .complete_stream(generation, Ok(stream()), &mut self.db)
            .unwrap();
        self.send(ms, Input::Resolved { generation, result })
    }
}

#[test]
fn commits_three_thousand_source_ids_before_searching_the_pinned_opener() {
    let mut fixture = Fixture::new();
    let tracks: Vec<_> = (0..3_000)
        .map(|index| metadata(&index.to_string()))
        .collect();
    let opener = tracks.last().unwrap().clone();
    let source = fixture.listing(tracks);
    let weighted = fixture
        .db
        .weighted_tracks(std::slice::from_ref(&source))
        .unwrap();
    let mut rng = rand::rngs::StdRng::seed_from_u64(753);
    let order = build_queue(&weighted, std::slice::from_ref(&opener.id), &mut rng).unwrap();
    assert!(fixture.db.resume().unwrap().is_none());
    assert!(fixture
        .send(0, Input::PrepareReplacement)
        .iter()
        .all(|effect| !matches!(effect, Effect::Resolve { .. })));
    let snapshot = fixture.db.replace_session(&[source], &order, 1).unwrap();
    assert_eq!(fixture.db.resume().unwrap().unwrap(), snapshot);
    assert_eq!(snapshot.entries.len(), 3_000);
    assert_eq!(snapshot.entries[0].id, opener.id);
    assert!(snapshot.entries[0].pinned);
    let effects = fixture.send(1, Input::Committed(snapshot));
    assert_eq!(
        effects
            .iter()
            .filter(|effect| matches!(effect, Effect::Resolve { .. }))
            .count(),
        1
    );
    let (generation, lookup) = fixture.lookup(&effects);
    assert_eq!(lookup, Lookup::Search(opener.clone()));
    assert_eq!(
        fixture
            .finish_search(generation, vec![candidate("2999", 'x')])
            .unwrap(),
        video('x')
    );
    assert_eq!(
        fixture.db.recording_match(ACCOUNT, &opener.id).unwrap(),
        Some(StoredMatch::Automatic(video('x')))
    );
    assert!(fixture
        .finish_stream(generation, 2)
        .iter()
        .any(|effect| matches!(effect, Effect::Load { offset_ms: 0, .. })));
}

#[test]
fn below_threshold_suggestions_skip_forward_and_a_saved_correction_plays_on_back_after_reopen() {
    let mut fixture = Fixture::public();
    let (a, _) = fixture.commit_abc();
    fixture.finish_search(a, vec![candidate("A", 'a')]).unwrap();
    fixture.finish_stream(a, 1);
    let effects = fixture.send(2, Input::Next);
    let (b, lookup) = fixture.lookup(&effects);
    assert_eq!(lookup, Lookup::Search(metadata("B")));
    let mut b_candidates = vec![candidate("B", 'b'), candidate("B", 'x')];
    b_candidates[0].title.push_str(" (Live)");
    b_candidates[1].title.push_str(" (Remix)");
    for row in &mut b_candidates {
        row.duration_ms = Some(240_000);
    }
    let result = fixture.finish_search(b, b_candidates.clone());
    let effects = fixture.send(
        3,
        Input::Resolved {
            generation: b,
            result: result.map(|video| (video, stream())),
        },
    );
    let (c, lookup) = fixture.lookup(&effects);
    assert_eq!(lookup, Lookup::Search(metadata("C")));
    assert_eq!(
        fixture
            .recordings
            .review_scoped(&track("B"), true, &fixture.db)
            .unwrap(),
        Some(b_candidates.clone())
    );
    fixture.finish_search(c, vec![candidate("C", 'c')]).unwrap();
    fixture.finish_stream(c, 4);
    let snapshot = fixture.db.resume().unwrap().unwrap();
    assert_eq!(snapshot.cursor, 2);
    assert_eq!(snapshot.entries[1].id, track("B"));
    assert_eq!(snapshot.entries[1].heard_ms, 0);
    assert!(!snapshot.entries[1].counted);

    fixture.reopen();
    assert_eq!(
        fixture
            .recordings
            .review_keys_scoped(true, &fixture.db)
            .unwrap(),
        vec![track("B")]
    );
    assert_eq!(
        fixture
            .recordings
            .review_scoped(&track("B"), true, &fixture.db)
            .unwrap(),
        Some(b_candidates)
    );
    fixture
        .recordings
        .confirm_scoped(&track("B"), true, video('x'), &mut fixture.db)
        .unwrap();
    fixture.reopen();
    let snapshot = fixture.db.resume().unwrap().unwrap();
    let effects = fixture.send(5, Input::Resume(snapshot));
    assert_eq!(fixture.lookup(&effects).1, Lookup::Video(video('c')));
    let effects = fixture.send(6, Input::Back);
    let (b, lookup) = fixture.lookup(&effects);
    assert_eq!(lookup, Lookup::Video(video('x')));
    assert!(fixture
        .finish_stream(b, 7)
        .iter()
        .any(|effect| matches!(effect, Effect::Load { offset_ms: 0, .. })));
}

#[test]
fn stale_search_after_two_next_commands_or_disconnect_never_saves_a_match() {
    let mut fixture = Fixture::new();
    let (a, _) = fixture.commit_abc();
    let effects = fixture.send(1, Input::Next);
    let (b, _) = fixture.lookup(&effects);
    let effects = fixture.send(2, Input::Next);
    let (c, _) = fixture.lookup(&effects);
    for (generation, id) in [(a, "A"), (b, "B")] {
        assert!(fixture
            .recordings
            .complete_search(generation, Ok(vec![candidate(id, 'x')]), &mut fixture.db)
            .is_none());
        assert_eq!(
            fixture.db.recording_match(ACCOUNT, &track(id)).unwrap(),
            None
        );
    }
    fixture.recordings.disconnect();
    fixture.db.disconnect_saved_spotify().unwrap();
    assert!(fixture
        .recordings
        .complete_search(c, Ok(vec![candidate("C", 'x')]), &mut fixture.db)
        .is_none());
    assert_eq!(
        fixture.db.recording_match(ACCOUNT, &track("C")).unwrap(),
        None
    );
    assert!(fixture.db.resume().unwrap().is_none());
}

#[test]
fn network_failure_waits_for_retry_and_a_newer_manual_choice_wins() {
    let mut fixture = Fixture::new();
    let (a, _) = fixture.commit_abc();
    let error = SourceError::Network("YouTube rate limited the search".into());
    let result = fixture
        .recordings
        .complete_search(a, Err(error), &mut fixture.db)
        .unwrap();
    assert!(matches!(result, Err(Failure::Network(_))));
    fixture.send(
        1,
        Input::Resolved {
            generation: a,
            result: result.map(|video| (video, stream())),
        },
    );
    assert!(fixture.playback.waiting_for_retry());
    assert_eq!(fixture.db.resume().unwrap().unwrap().cursor, 0);
    assert_eq!(
        fixture.db.recording_match(ACCOUNT, &track("A")).unwrap(),
        None
    );
    let effects = fixture.send(2, Input::Retry);
    let (a, lookup) = fixture.lookup(&effects);
    assert_eq!(lookup, Lookup::Search(metadata("A")));
    fixture
        .recordings
        .confirm(&track("A"), video('x'), &mut fixture.db)
        .unwrap();
    assert_eq!(
        fixture.finish_search(a, vec![candidate("A", 'a')]).unwrap(),
        video('x')
    );
    assert_eq!(
        fixture.db.recording_match(ACCOUNT, &track("A")).unwrap(),
        Some(StoredMatch::Manual(video('x')))
    );
}

#[test]
fn resumed_video_keeps_its_offset_and_a_correction_keeps_the_source_heard_count() {
    let mut fixture = Fixture::public();
    let (a, _) = fixture.commit_abc();
    fixture.finish_search(a, vec![candidate("A", 'a')]).unwrap();
    fixture.finish_stream(a, 1);
    fixture.send(
        2,
        Input::Player(PlayerEvent::PlaybackRestarted { generation: a }),
    );
    fixture.send(
        5_001,
        Input::Player(PlayerEvent::Progress {
            generation: a,
            position_ms: 24_999,
        }),
    );
    assert!(!fixture.playback.snapshot().unwrap().entries[0].counted);
    fixture.send(
        5_002,
        Input::Player(PlayerEvent::Progress {
            generation: a,
            position_ms: 25_000,
        }),
    );
    assert!(fixture.db.resume().unwrap().unwrap().entries[0].counted);

    fixture.reopen();
    let snapshot = fixture.db.resume().unwrap().unwrap();
    let effects = fixture.send(6_001, Input::Resume(snapshot));
    let (a, lookup) = fixture.lookup(&effects);
    assert_eq!(lookup, Lookup::Video(video('a')));
    assert!(fixture
        .finish_stream(a, 6_002)
        .iter()
        .any(|effect| matches!(
            effect,
            Effect::Load {
                offset_ms: 25_000,
                ..
            }
        )));
    fixture
        .recordings
        .confirm_scoped(&track("A"), true, video('x'), &mut fixture.db)
        .unwrap();
    assert_eq!(
        fixture.playback.snapshot().unwrap().video_id,
        Some(video('a'))
    );
    fixture.reopen();
    let snapshot = fixture.db.resume().unwrap().unwrap();
    let effects = fixture.send(6_003, Input::Resume(snapshot));
    let (a, lookup) = fixture.lookup(&effects);
    assert_eq!(lookup, Lookup::Video(video('x')));
    assert!(fixture
        .finish_stream(a, 6_004)
        .iter()
        .any(|effect| matches!(effect, Effect::Load { offset_ms: 0, .. })));
    assert!(fixture.playback.snapshot().unwrap().entries[0].counted);
}

#[test]
fn removed_video_becomes_review_only_if_it_is_still_the_saved_choice() {
    let mut fixture = Fixture::new();
    let (a, _) = fixture.commit_abc();
    fixture.finish_search(a, vec![candidate("A", 'a')]).unwrap();
    fixture
        .recordings
        .confirm(&track("A"), video('x'), &mut fixture.db)
        .unwrap();
    let gone = || SourceError::Removed("Video was removed".into());
    assert!(matches!(
        fixture
            .recordings
            .complete_stream(a, Err(gone()), &mut fixture.db),
        Some(Err(Failure::Removed(_)))
    ));
    assert_eq!(
        fixture.db.recording_match(ACCOUNT, &track("A")).unwrap(),
        Some(StoredMatch::Manual(video('x')))
    );

    assert_eq!(
        fixture
            .recordings
            .begin(a + 1, track("A"), &fixture.db)
            .unwrap(),
        Lookup::Video(video('x'))
    );
    assert!(matches!(
        fixture
            .recordings
            .complete_stream(a + 1, Err(gone()), &mut fixture.db),
        Some(Err(Failure::NeedsRecording(_)))
    ));
    assert_eq!(
        fixture.db.recording_match(ACCOUNT, &track("A")).unwrap(),
        Some(StoredMatch::NeedsReview)
    );
    assert_eq!(
        fixture.recordings.review(&track("A"), &fixture.db).unwrap(),
        Some(Vec::new())
    );
}

#[test]
fn release_gate_never_requests_spotify_candidates_or_a_saved_video() {
    let mut fixture = Fixture::new();
    fixture.commit_abc();
    fixture
        .recordings
        .confirm(&track("A"), video('a'), &mut fixture.db)
        .unwrap();
    let mut release = Recordings::default();
    assert!(matches!(
        release.begin(1, track("A"), &fixture.db),
        Err(Failure::Unavailable(_))
    ));
    assert_eq!(
        release
            .begin(2, TrackId::YouTube(video('x')), &fixture.db)
            .unwrap(),
        Lookup::Video(video('x'))
    );
}

#[test]
fn disconnect_keeps_an_in_flight_youtube_resolution() {
    let mut fixture = Fixture::new();
    assert_eq!(
        fixture
            .recordings
            .begin(1, TrackId::YouTube(video('x')), &fixture.db)
            .unwrap(),
        Lookup::Video(video('x'))
    );
    fixture.recordings.disconnect();
    assert_eq!(
        fixture
            .recordings
            .complete_stream(1, Ok(stream()), &mut fixture.db)
            .unwrap()
            .unwrap()
            .0,
        video('x')
    );
}

#[test]
fn changing_account_requires_disconnecting_the_saved_catalog_first() {
    let mut fixture = Fixture::new();
    fixture.commit_abc();
    let other = Listing {
        id: PlaylistId::Spotify("other-list".into()),
        title: "Another account's playlist".into(),
        tracks: vec![metadata("another")],
        unavailable: 0,
        duplicates: 0,
    };
    assert!(fixture.db.save_spotify_listing("other", &other).is_err());
    assert_eq!(
        fixture.db.spotify_account().unwrap().as_deref(),
        Some(ACCOUNT)
    );
    assert!(fixture.db.resume().unwrap().is_some());
    assert_eq!(fixture.db.track(&track("another")).unwrap(), None);
    fixture
        .db
        .save_recording_match("other", &track("A"), &StoredMatch::Manual(video('x')))
        .unwrap();
    fixture.db.disconnect_saved_spotify().unwrap();
    fixture.db.disconnect_saved_spotify().unwrap();
    assert_eq!(fixture.db.spotify_account().unwrap(), None);
    assert_eq!(
        fixture.db.recording_match("other", &track("A")).unwrap(),
        Some(StoredMatch::Manual(video('x')))
    );
    assert!(fixture.db.resume().unwrap().is_none());
    fixture.db.save_spotify_listing("other", &other).unwrap();
    assert_eq!(
        fixture.db.spotify_account().unwrap().as_deref(),
        Some("other")
    );
}

#[test]
fn public_recordings_use_only_the_explicit_fixture_and_the_public_scope() {
    let mut fixture = Fixture::new();
    let id = track("A");
    fixture.listing(vec![metadata("A")]);
    let public = Listing {
        id: PlaylistId::SpotifyPublic("fixture".into()),
        title: "Public fixture".into(),
        tracks: vec![metadata("A")],
        unavailable: 0,
        duplicates: 0,
    };
    fixture.db.save_public_spotify_listing(&public).unwrap();
    fixture
        .db
        .save_recording_match(ACCOUNT, &id, &StoredMatch::Manual(video('x')))
        .unwrap();
    assert!(Recordings::default()
        .begin_scoped(1, id.clone(), true, &fixture.db)
        .is_err());
    let mut recordings = Recordings::with_public_fixture();
    assert!(matches!(
        recordings.begin_scoped(1, id.clone(), true, &fixture.db),
        Ok(Lookup::Search(_))
    ));
    assert_eq!(
        recordings
            .complete_search(1, Ok(vec![candidate("A", 'a')]), &mut fixture.db)
            .unwrap()
            .unwrap(),
        video('a')
    );
    assert!(recordings
        .complete_stream(1, Err(SourceError::Removed("gone".into())), &mut fixture.db)
        .unwrap()
        .is_err());
    assert_eq!(
        recordings.review_keys_scoped(true, &fixture.db).unwrap(),
        vec![id.clone()]
    );
    recordings
        .confirm_scoped(
            &id,
            true,
            parse_video("https://youtu.be/bbbbbbbbbbb").unwrap(),
            &mut fixture.db,
        )
        .unwrap();
    assert_eq!(
        recordings
            .begin_scoped(2, id.clone(), true, &fixture.db)
            .unwrap(),
        Lookup::Video(video('b'))
    );
    assert_eq!(
        fixture
            .db
            .recording_match(RecordingScope::Public, &id)
            .unwrap(),
        Some(StoredMatch::Manual(video('b')))
    );
    assert_eq!(
        fixture.db.recording_match(ACCOUNT, &id).unwrap(),
        Some(StoredMatch::Manual(video('x')))
    );
}

#[test]
fn an_all_unmatched_public_playlist_stops_at_the_failure_limit() {
    let mut fixture = Fixture::public();
    let (mut generation, _) = fixture.commit_abc();
    let network = fixture
        .recordings
        .complete_search(
            generation,
            Err(SourceError::Network("offline".into())),
            &mut fixture.db,
        )
        .unwrap()
        .unwrap_err();
    fixture.send(
        1,
        Input::Failed {
            generation,
            cause: network,
        },
    );
    assert_eq!(fixture.playback.snapshot().unwrap().cursor, 0);
    assert!(fixture
        .recordings
        .review_keys_scoped(true, &fixture.db)
        .unwrap()
        .is_empty());
    let effects = fixture.send(2, Input::Retry);
    (generation, _) = fixture.lookup(&effects);
    for (cursor, id) in ["A", "B", "C"].into_iter().enumerate() {
        let cause = fixture.finish_search(generation, Vec::new()).unwrap_err();
        let effects = fixture.send(3 + cursor as u64, Input::Failed { generation, cause });
        if cursor == 2 {
            assert!(fixture.playback.waiting_for_retry());
            assert!(!effects
                .iter()
                .any(|effect| matches!(effect, Effect::Resolve { .. })));
        } else {
            (generation, _) = fixture.lookup(&effects);
        }
        assert_eq!(
            fixture
                .recordings
                .review_scoped(&track(id), true, &fixture.db)
                .unwrap(),
            Some(Vec::new())
        );
    }
    let saved = fixture.db.resume().unwrap().unwrap();
    assert_eq!(saved.cursor, 2);
    assert!(saved
        .entries
        .iter()
        .all(|entry| entry.heard_ms == 0 && !entry.counted));
}

#[test]
fn a_sign_in_restriction_preserves_the_confirmed_public_recording() {
    let mut fixture = Fixture::public();
    fixture.listing(vec![metadata("A")]);
    let id = track("A");
    let chosen = video('a');
    fixture
        .recordings
        .confirm_scoped(&id, true, chosen.clone(), &mut fixture.db)
        .unwrap();
    fixture
        .recordings
        .begin_scoped(1, id.clone(), true, &fixture.db)
        .unwrap();
    assert!(matches!(
        fixture.recordings.complete_stream(
            1,
            Err(SourceError::Unavailable(
                "This recording is unavailable while signed out".into()
            )),
            &mut fixture.db,
        ),
        Some(Err(Failure::Unavailable(_)))
    ));
    assert_eq!(
        fixture
            .db
            .recording_match(RecordingScope::Public, &id)
            .unwrap(),
        Some(StoredMatch::Manual(chosen))
    );
    assert!(fixture
        .recordings
        .review_keys_scoped(true, &fixture.db)
        .unwrap()
        .is_empty());
}

#[test]
fn pasted_video_links_are_validated_without_opening_a_source() {
    for input in [
        "abcdefghijk",
        "https://youtu.be/abcdefghijk?si=share",
        "https://music.youtube.com/watch?v=abcdefghijk&list=PLmore",
        "https://www.youtube.com/shorts/abcdefghijk",
    ] {
        assert_eq!(parse_video(input).unwrap(), VideoId("abcdefghijk".into()));
    }
    for input in [
        "https://example.com/watch?v=abcdefghijk",
        "https://youtu.be/short",
        "https://youtube.com/watch?v=abcdefghijk&v=lmnopqrstuv",
        "https://youtu.be/abcdefghijk/extra",
    ] {
        assert!(parse_video(input).is_err());
    }
}
