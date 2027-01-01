#![cfg(windows)]

use std::time::{Duration, Instant};
use tempfile::{tempdir, TempDir};
use yourandy::{
    catalog::{Listing, PlaylistId, Track, TrackId, VideoId},
    formats::ResolvedStream,
    player::PlayerEvent,
    session::{Effect, Failure, Input, Session},
    store::{SessionSnapshot, Store},
};

fn video(ch: char) -> VideoId {
    VideoId(ch.to_string().repeat(11))
}

fn track(ch: char) -> TrackId {
    TrackId::YouTube(video(ch))
}

fn resolved(generation: u64, ch: char) -> Input {
    Input::Resolved {
        generation,
        result: Ok((
            video(ch),
            ResolvedStream {
                artist: String::new(),
                format_id: "opus".into(),
                url: format!("https://fixture.invalid/{ch}"),
                headers: Default::default(),
            },
        )),
    }
}

struct Fixture {
    store: Store,
    dir: TempDir,
    session: Session,
    start: Instant,
    playlist: PlaylistId,
}

impl Fixture {
    fn new(order: &str) -> Self {
        let dir = tempdir().unwrap();
        let mut store = Store::open(&dir.path().join("music.db")).unwrap();
        let playlist = PlaylistId::YouTube("PLfixture".into());
        let tracks = order
            .chars()
            .map(|ch| Track {
                id: track(ch),
                title: ch.to_string(),
                artists: vec![],
                duration_ms: None,
            })
            .collect();
        store
            .save_listing(&Listing {
                id: playlist.clone(),
                title: "fixture".into(),
                tracks,
                unavailable: 0,
                duplicates: 0,
            })
            .unwrap();
        let order: Vec<_> = order.chars().map(track).collect();
        store
            .replace_session(std::slice::from_ref(&playlist), &order, 1)
            .unwrap();
        Self {
            store,
            dir,
            session: Session::default(),
            start: Instant::now(),
            playlist,
        }
    }

    fn snapshot(&self) -> SessionSnapshot {
        self.store.resume().unwrap().unwrap()
    }

    fn send(&mut self, ms: u64, input: Input) -> Vec<Effect> {
        let now = self.start + Duration::from_millis(ms);
        let mut effects = self.session.dispatch(input, now);
        let mut index = 0;
        while index < effects.len() {
            if let Effect::Checkpoint { id, value } = &effects[index] {
                let saved = Input::Saved {
                    id: *id,
                    result: self.store.checkpoint(value).map_err(|e| e.to_string()),
                };
                effects.extend(self.session.dispatch(saved, now));
            }
            index += 1;
        }
        effects
    }

    fn begin(&mut self) -> u64 {
        let snapshot = self.snapshot();
        request(&self.send(0, Input::Committed(snapshot)), 'A')
    }
}

fn request(effects: &[Effect], ch: char) -> u64 {
    let requests: Vec<_> = effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::Resolve { generation, track } => Some((*generation, track)),
            _ => None,
        })
        .collect();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].1, &track(ch));
    requests[0].0
}

#[test]
fn loading_tracks_only_the_current_generation_and_playback_intent() {
    let mut f = Fixture::new("AB");
    assert!(!f.session.loading());
    let a = f.begin();
    assert!(f.session.loading());
    f.send(1, Input::Pause);
    assert!(!f.session.loading());
    f.send(2, Input::Play);
    f.send(3, resolved(a, 'A'));
    assert!(f.session.loading());
    f.send(
        4,
        Input::Player(PlayerEvent::PlaybackRestarted { generation: a }),
    );
    assert!(!f.session.loading());
    f.send(
        5,
        Input::Player(PlayerEvent::Buffering {
            generation: a,
            buffering: true,
        }),
    );
    assert!(f.session.loading());
    f.send(
        6,
        Input::Player(PlayerEvent::Buffering {
            generation: a,
            buffering: false,
        }),
    );
    assert!(!f.session.loading());
    let b = request(&f.send(7, Input::Next), 'B');
    f.send(8, resolved(b, 'B'));
    f.send(
        9,
        Input::Player(PlayerEvent::PlaybackRestarted { generation: a }),
    );
    assert!(f.session.loading());
    f.send(10, failure(b, Failure::Network("offline".into())));
    assert!(!f.session.loading());
    f.send(11, Input::Retry);
    assert!(f.session.loading());
    f.send(12, Input::Discard);
    assert!(!f.session.loading());
}

#[test]
fn late_resolution_and_eof_cannot_replace_the_second_next() {
    let mut fixture = Fixture::new("ABC");
    let a = fixture.begin();
    let effects = fixture.send(1, Input::Next);
    assert!(effects
        .iter()
        .any(|e| matches!(e, Effect::Cancel { generation } if *generation == a)));
    let b = request(&effects, 'B');
    let c = request(&fixture.send(2, Input::Next), 'C');
    assert_ne!(b, c);
    assert!(fixture.send(3, resolved(b, 'B')).is_empty());
    assert!(fixture
        .send(4, Input::Player(PlayerEvent::Eof { generation: a }))
        .is_empty());
    let effects = fixture.send(5, resolved(c, 'C'));
    assert!(effects.iter().any(|e| matches!(e, Effect::Load { generation, offset_ms: 0, paused: false, .. } if *generation == c)));
    assert_eq!(fixture.snapshot().cursor, 2);
}

#[test]
fn discarding_deleted_queue_cancels_the_load_without_reusing_its_generation() {
    let mut fixture = Fixture::new("AB");
    let first = fixture.begin();
    let effects = fixture.send(10, Input::Discard);
    assert!(matches!(
        effects.as_slice(),
        [Effect::Cancel { generation }] if *generation == first
    ));
    assert!(fixture.session.snapshot().is_none());
    let saved = fixture.snapshot();
    let next = request(&fixture.send(12, Input::Committed(saved)), 'A');
    assert!(next > first);
    assert!(fixture.send(15, resolved(first, 'A')).is_empty());
}

impl Fixture {
    fn play(&mut self, ms: u64, generation: u64, ch: char) {
        self.send(ms, resolved(generation, ch));
        self.send(ms, Input::Player(PlayerEvent::Ready { generation }));
        self.send(
            ms,
            Input::Player(PlayerEvent::PlaybackRestarted { generation }),
        );
    }

    fn history(&self, ch: char) -> u64 {
        self.store
            .weighted_tracks(std::slice::from_ref(&self.playlist))
            .unwrap()
            .into_iter()
            .find(|entry| entry.id == track(ch))
            .unwrap()
            .heard_count
    }
}

fn failure(generation: u64, cause: Failure) -> Input {
    Input::Failed { generation, cause }
}

fn missing(generation: u64) -> Input {
    Input::Resolved {
        generation,
        result: Err(Failure::Unavailable("removed".into())),
    }
}

fn no_resolve(effects: &[Effect]) {
    assert!(effects
        .iter()
        .all(|effect| !matches!(effect, Effect::Resolve { .. })));
}

#[test]
fn pause_buffer_and_seek_leave_only_five_seconds_of_audio() {
    let mut f = Fixture::new("AB");
    let g = f.begin();
    f.play(100, g, 'A');
    f.send(3100, Input::Pause);
    assert_eq!(f.snapshot().entries[0].heard_ms, 3000);
    f.send(20_000, Input::Play);
    f.send(
        20_000,
        Input::Player(PlayerEvent::Paused {
            generation: g,
            paused: false,
        }),
    );
    f.send(
        20_000,
        Input::Player(PlayerEvent::PlaybackRestarted { generation: g }),
    );
    f.send(
        21_000,
        Input::Player(PlayerEvent::Buffering {
            generation: g,
            buffering: true,
        }),
    );
    f.send(
        41_000,
        Input::Player(PlayerEvent::Buffering {
            generation: g,
            buffering: false,
        }),
    );
    f.send(
        41_000,
        Input::Player(PlayerEvent::Seeking {
            generation: g,
            seeking: true,
        }),
    );
    f.send(
        51_000,
        Input::Player(PlayerEvent::Progress {
            generation: g,
            position_ms: 180_000,
        }),
    );
    let mut effects = f.send(
        51_000,
        Input::Player(PlayerEvent::Seeking {
            generation: g,
            seeking: false,
        }),
    );
    effects.extend(f.send(
        51_000,
        Input::Player(PlayerEvent::PlaybackRestarted { generation: g }),
    ));
    assert!(effects.iter().any(
        |e| matches!(e, Effect::Schedule(t) if *t == f.start + Duration::from_millis(52_000))
    ));
    f.send(51_999, Input::Timer);
    assert_eq!(f.history('A'), 0);
    f.send(52_000, Input::Timer);
    assert_eq!(f.history('A'), 1);
    assert_eq!(f.snapshot().entries[0].heard_ms, 5000);
    f.send(55_000, Input::Next);
    let g = request(&f.send(55_001, Input::Back), 'A');
    f.play(55_002, g, 'A');
    f.send(61_002, Input::Pause);
    assert_eq!(f.history('A'), 1);
    assert_eq!(f.snapshot().entries[0].heard_ms, 14_000);
}

#[test]
fn manual_seek_saves_the_target_without_counting_the_jump_or_seek_wait() {
    let mut f = Fixture::new("AB");
    let generation = f.begin();
    f.play(100, generation, 'A');
    f.send(
        2_100,
        Input::SeekAccepted {
            generation,
            position_ms: 60_000,
        },
    );
    f.send(
        7_100,
        Input::Player(PlayerEvent::Progress {
            generation,
            position_ms: 2_400,
        }),
    );
    assert_eq!(f.snapshot().offset_ms, 60_000);
    assert_eq!(f.session.snapshot().unwrap().offset_ms, 60_000);
    assert_eq!(f.snapshot().entries[0].heard_ms, 2_000);
    assert_eq!(f.history('A'), 0);

    f.send(
        8_100,
        Input::Player(PlayerEvent::PlaybackRestarted { generation }),
    );
    f.send(11_099, Input::Timer);
    assert_eq!(f.history('A'), 0);
    f.send(11_100, Input::Timer);
    assert_eq!(f.history('A'), 1);
}

#[test]
fn restart_at_4999_ms_restores_position_and_counts_the_next_millisecond() {
    let mut f = Fixture::new("AB");
    let first = f.begin();
    let second = request(&f.send(0, Input::Next), 'B');
    assert_ne!(first, second);
    f.play(10, second, 'B');
    f.send(
        5009,
        Input::Player(PlayerEvent::Progress {
            generation: second,
            position_ms: 61_000,
        }),
    );
    let effects = f.send(5009, Input::Exit);
    assert!(effects.iter().any(|e| matches!(e, Effect::Shutdown)));
    assert_eq!(f.history('B'), 0);
    f.store = Store::open(&f.dir.path().join("music.db")).unwrap();
    f.session = Session::default();
    let snapshot = f.snapshot();
    assert_eq!(snapshot.entries[1].heard_ms, 4999);
    let g = request(&f.send(70_000, Input::Resume(snapshot)), 'B');
    let effects = f.send(75_000, resolved(g, 'B'));
    assert!(effects.iter().any(|e| matches!(
        e,
        Effect::Load {
            offset_ms: 61_000,
            ..
        }
    )));
    f.send(75_000, Input::Player(PlayerEvent::Ready { generation: g }));
    f.send(
        75_000,
        Input::Player(PlayerEvent::PlaybackRestarted { generation: g }),
    );
    f.send(75_001, Input::Timer);
    assert_eq!(f.snapshot().entries[1].heard_ms, 5000);
    assert_eq!(f.history('B'), 1);
}

#[test]
fn back_skips_an_unavailable_entry_towards_the_start() {
    let mut f = Fixture::new("ABC");
    f.begin();
    f.send(0, Input::Next);
    let c = request(&f.send(1, Input::Next), 'C');
    f.play(2, c, 'C');
    let b = request(&f.send(20_002, Input::Back), 'B');
    let a = request(&f.send(20_003, missing(b)), 'A');
    f.play(20_004, a, 'A');
    no_resolve(&f.send(20_005, Input::Back));
    let snapshot = f.snapshot();
    assert_eq!(snapshot.cursor, 0);
    assert_eq!(snapshot.entries[1].id, track('B'));
    assert_eq!(snapshot.entries[1].heard_ms, 0);
}

#[test]
fn three_track_failures_wait_for_manual_retry_and_network_errors_keep_the_cursor() {
    let mut f = Fixture::new("ABCD");
    let a = f.begin();
    let b = request(&f.send(1, missing(a)), 'B');
    let c = request(&f.send(2, missing(b)), 'C');
    let effects = f.send(3, missing(c));
    no_resolve(&effects);
    assert!(effects
        .iter()
        .any(|e| matches!(e, Effect::Status(s) if s.contains("removed"))));
    let c = request(&f.send(4, Input::Retry), 'C');
    no_resolve(&f.send(5, failure(c, Failure::Network("offline".into()))));
    assert_eq!(f.snapshot().cursor, 2);
    let c = request(&f.send(6, Input::Retry), 'C');
    let d = request(&f.send(7, missing(c)), 'D');
    no_resolve(&f.send(8, missing(d)));
}

#[test]
fn removed_videos_skip_past_the_three_failure_limit_until_one_plays() {
    let mut f = Fixture::new("ABCDEF");
    let mut generation = f.begin();
    for next in ['B', 'C', 'D', 'E'] {
        let removed = failure(generation, Failure::Removed("gone".into()));
        generation = request(&f.send(1, removed), next);
    }
    f.play(2, generation, 'E');
    assert_eq!(f.snapshot().cursor, 4);
    let f_gen = request(&f.send(20_000, Input::Next), 'F');
    no_resolve(&f.send(20_001, failure(f_gen, Failure::Removed("gone".into()))));
    assert_eq!(
        f.snapshot().cursor,
        5,
        "the last entry has nothing to skip to"
    );
}

#[test]
fn stream_retries_preserve_offset_and_pause() {
    let mut f = Fixture::new("AB");
    let g = f.begin();
    f.play(0, g, 'A');
    f.send(
        2000,
        Input::Player(PlayerEvent::Progress {
            generation: g,
            position_ms: 57_000,
        }),
    );
    let refreshed = request(
        &f.send(2000, failure(g, Failure::Expired("expired".into()))),
        'A',
    );
    assert_ne!(refreshed, g);
    f.send(3000, Input::Pause);
    let effects = f.send(4000, resolved(refreshed, 'A'));
    assert!(effects.iter().any(|e| matches!(e, Effect::Load { generation, offset_ms: 57_000, paused: true, .. } if *generation == refreshed)));
    let effects = f.send(
        4001,
        failure(refreshed, Failure::Expired("expired again".into())),
    );
    assert!(!effects
        .iter()
        .any(|e| matches!(e, Effect::Resolve { track: id, .. } if *id == track('A'))));
    assert_eq!(
        f.session.deadline(),
        Some(f.start + Duration::from_millis(6001))
    );
    f.send(6000, Input::Timer);
    let last = request(&f.send(6001, Input::Timer), 'A');
    let effects = f.send(6100, resolved(last, 'A'));
    assert!(effects.iter().any(|e| matches!(
        e,
        Effect::Load {
            offset_ms: 57_000,
            paused: true,
            ..
        }
    )));
    assert_eq!(f.session.snapshot().unwrap().entries[0].heard_ms, 2000);
}

#[test]
fn next_cancels_delayed_stream_retry() {
    let mut f = Fixture::new("AB");
    let first = f.begin();
    f.send(0, resolved(first, 'A'));
    let retry = request(
        &f.send(10, failure(first, Failure::Expired("load".into()))),
        'A',
    );
    f.send(20, resolved(retry, 'A'));
    f.send(30, failure(retry, Failure::Expired("load".into())));
    assert!(f.session.loading());
    let next = request(&f.send(40, Input::Next), 'B');
    f.play(50, next, 'B');
    assert!(!f
        .send(2030, Input::Timer)
        .iter()
        .any(|e| matches!(e, Effect::Resolve { .. })));
    assert_eq!(f.session.loaded_generation(), Some(next));
}

#[test]
fn unsupported_recovery_seek_restarts_the_same_track_at_zero() {
    let mut f = Fixture::new("AB");
    let g = f.begin();
    f.play(0, g, 'A');
    f.send(
        1000,
        Input::Player(PlayerEvent::Progress {
            generation: g,
            position_ms: 8000,
        }),
    );
    let g = request(
        &f.send(1000, failure(g, Failure::Expired("expired".into()))),
        'A',
    );
    f.send(1100, resolved(g, 'A'));
    let effects = f.send(
        1101,
        failure(g, Failure::SeekUnsupported("cannot seek".into())),
    );
    assert!(effects.iter().any(|e| matches!(e, Effect::Status(_))));
    let effects = if effects.iter().any(|e| matches!(e, Effect::Resolve { .. })) {
        let g = request(&effects, 'A');
        f.send(1102, resolved(g, 'A'))
    } else {
        effects
    };
    assert!(effects
        .iter()
        .any(|e| matches!(e, Effect::Load { offset_ms: 0, .. })));
}

#[test]
fn eof_loops_in_the_same_session_and_resume_starts_at_the_first_track() {
    let mut f = Fixture::new("AB");
    let mut a = f.begin();
    let original = f.snapshot();
    for lap in 0..3 {
        let start = lap * 12_000;
        f.play(start, a, 'A');
        let b = request(
            &f.send(
                start + 6000,
                Input::Player(PlayerEvent::Eof { generation: a }),
            ),
            'B',
        );
        f.play(start + 6000, b, 'B');
        f.send(
            start + 11000,
            Input::Player(PlayerEvent::Progress {
                generation: b,
                position_ms: 5000,
            }),
        );
        a = request(
            &f.send(
                start + 12000,
                Input::Player(PlayerEvent::Eof { generation: b }),
            ),
            'A',
        );
        let saved = f.snapshot();
        assert_eq!(saved.session_id, original.session_id);
        assert_eq!(
            (saved.cursor, saved.offset_ms, saved.finished),
            (0, 0, false)
        );
        assert!(saved.entries[0].pinned);
        assert_eq!((f.history('A'), f.history('B')), (1, 1));
    }
    f.session = Session::default();
    let saved = f.snapshot();
    request(&f.send(37000, Input::Resume(saved)), 'A');
}

#[test]
fn replay_of_a_legacy_finished_session_starts_fresh_entries_in_the_saved_order() {
    let mut f = Fixture::new("AB");
    let a = f.begin();
    f.play(0, a, 'A');
    let b = request(
        &f.send(6000, Input::Player(PlayerEvent::Eof { generation: a })),
        'B',
    );
    f.play(6001, b, 'B');
    let mut finished = f.snapshot();
    finished.finished = true;
    assert_eq!(f.history('A'), 1);
    let empty_listing = Listing {
        id: f.playlist.clone(),
        title: "playlist after removal".into(),
        tracks: Vec::new(),
        unavailable: 0,
        duplicates: 0,
    };
    f.store.save_listing(&empty_listing).unwrap();
    f.session = Session::default();
    no_resolve(&f.send(7000, Input::Resume(finished.clone())));
    let effects = f.send(7001, Input::ReplayOrder);
    assert!(effects
        .iter()
        .any(|e| matches!(e, Effect::Replay { session_id } if *session_id == finished.session_id)));
    let order: Vec<_> = finished.entries.iter().map(|e| e.id.clone()).collect();
    let replay = f
        .store
        .replace_session(&finished.playlists, &order, 1)
        .unwrap();
    assert_ne!(replay.session_id, finished.session_id);
    request(&f.send(7002, Input::Committed(replay)), 'A');
    let entries = f.snapshot().entries;
    assert_eq!(
        entries.iter().map(|e| &e.id).collect::<Vec<_>>(),
        [&track('A'), &track('B')]
    );
    assert!(entries[0].pinned);
    assert!(entries.iter().all(|e| !e.counted && e.heard_ms == 0));
    // A later import can see the same lifetime count even after the source removed A.
    let mut listing = empty_listing;
    listing.tracks.push(Track {
        id: track('A'),
        title: "A".into(),
        artists: vec![],
        duration_ms: None,
    });
    f.store.save_listing(&listing).unwrap();
    assert_eq!(f.history('A'), 1);
}

#[test]
fn failed_save_retries_listening_history_before_later_cursor_updates() {
    let mut f = Fixture::new("ABC");
    let a = f.begin();
    f.play(0, a, 'A');
    let db = rusqlite::Connection::open(f.dir.path().join("music.db")).unwrap();
    db.execute_batch(
        "CREATE TRIGGER fail_save BEFORE UPDATE ON sessions
         BEGIN SELECT RAISE(ABORT, 'fixture disk error'); END;",
    )
    .unwrap();
    let effects = f.send(5000, Input::Timer);
    assert!(effects
        .iter()
        .any(|e| matches!(e, Effect::Status(s) if s.contains("fixture disk error"))));
    assert_eq!(f.history('A'), 0);
    assert_eq!(f.snapshot().cursor, 0);
    f.send(5100, Input::Next);
    db.execute_batch("DROP TRIGGER fail_save").unwrap();
    f.send(5200, Input::Retry);
    f.send(10_200, Input::Timer);
    assert_eq!(f.snapshot().cursor, 1);
    assert_eq!(f.history('A'), 1);
    assert_eq!(f.snapshot().entries[0].heard_ms, 5100);
}

#[test]
fn rejected_replacement_preserves_the_audible_generation_and_saved_cursor() {
    let mut f = Fixture::new("AB");
    f.begin();
    let b = request(&f.send(10, Input::Next), 'B');
    f.play(20, b, 'B');
    let effects = f.send(3020, Input::PrepareReplacement);
    assert!(effects
        .iter()
        .any(|e| matches!(e, Effect::ReplacementReady)));
    assert!(effects.iter().all(|e| !matches!(e, Effect::Cancel { .. })));
    let original = f.snapshot();
    assert!(f
        .store
        .replace_session(&original.playlists, &[track('A'), track('A')], 1)
        .is_err());
    let snapshot = f.snapshot();
    assert_eq!(original, snapshot);
    assert_eq!(snapshot.cursor, 1);
    f.send(5020, Input::Timer);
    assert_eq!(f.history('B'), 1);
}

#[test]
fn second_exit_after_a_failed_final_checkpoint_uses_the_last_successful_save() {
    let mut f = Fixture::new("AB");
    let a = f.begin();
    f.play(0, a, 'A');
    f.send(1000, Input::Pause);
    f.send(2000, Input::Play);
    f.send(
        2000,
        Input::Player(PlayerEvent::Paused {
            generation: a,
            paused: false,
        }),
    );
    let db = rusqlite::Connection::open(f.dir.path().join("music.db")).unwrap();
    db.execute_batch(
        "CREATE TRIGGER disk_full BEFORE UPDATE ON sessions
        BEGIN SELECT RAISE(ABORT, 'disk full'); END;",
    )
    .unwrap();
    let failed = f.send(6000, Input::Exit);
    assert!(failed
        .iter()
        .any(|effect| matches!(effect, Effect::Status(s) if s.contains("disk full"))));
    assert!(!failed
        .iter()
        .any(|effect| matches!(effect, Effect::Shutdown)));
    let retry = f.send(6001, Input::Retry);
    assert!(retry
        .iter()
        .any(|effect| matches!(effect, Effect::Checkpoint { .. })));
    assert!(!retry
        .iter()
        .any(|effect| matches!(effect, Effect::Shutdown)));
    assert!(f
        .send(6002, Input::Exit)
        .iter()
        .any(|effect| matches!(effect, Effect::Shutdown)));
    assert_eq!(f.snapshot().entries[0].heard_ms, 1000);
    assert_eq!(f.history('A'), 0);
    assert!(f.send(11_100, Input::Timer).is_empty());
}

#[test]
fn retry_after_an_explicit_pause_during_an_outage_loads_paused() {
    let mut f = Fixture::new("AB");
    let a = f.begin();
    f.send(1, failure(a, Failure::Network("offline".into())));
    assert!(f.session.waiting_for_retry());
    f.send(2, Input::Pause);
    let a = request(&f.send(3, Input::Retry), 'A');
    let effects = f.send(4, resolved(a, 'A'));
    assert!(effects
        .iter()
        .any(|effect| matches!(effect, Effect::Load { paused: true, .. })));
}
