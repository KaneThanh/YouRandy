#![cfg(windows)]

use std::time::{Duration, Instant};

use yourandy::{
    catalog::{Listing, PlaylistId, Track, TrackId, VideoId},
    desktop::{Desktop, DesktopEffect, DesktopEvent},
    formats::ResolvedStream,
    matching::Candidate,
    player::{AudioOutput, Player, PlayerEvent},
    recordings::Recordings,
    store::{Checkpoint, Store},
    ui::UiAction,
    windows_host::MediaCommand,
};

fn video(letter: char) -> VideoId {
    VideoId(letter.to_string().repeat(11))
}

#[test]
fn volume_can_be_changed_before_playback_and_restored_after_reopen() {
    let directory = tempfile::tempdir().unwrap();
    let database = directory.path().join("volume.sqlite3");
    let open = || Desktop::new(Store::open(&database).unwrap(), Recordings::default()).unwrap();
    let mut desktop = open();
    assert_eq!(desktop.view().volume, 100);
    for percent in [0, 100, 38] {
        let effects = action(&mut desktop, UiAction::SetVolume(percent), Instant::now());
        assert!(matches!(effects.as_slice(), [DesktopEffect::SetVolume(n)] if *n == percent));
        assert_eq!(desktop.view().volume, percent);
        assert!(desktop.snapshot().is_none());
    }
    drop(desktop);
    assert_eq!(open().view().volume, 38);
}

fn youtube(letter: char) -> TrackId {
    TrackId::YouTube(video(letter))
}

fn track(id: TrackId, title: &str) -> Track {
    Track {
        id,
        title: title.into(),
        artists: vec!["Artist".into()],
        duration_ms: Some(180_000),
    }
}

fn listing(id: PlaylistId, tracks: Vec<Track>) -> Listing {
    Listing {
        id,
        title: "Test playlist".into(),
        tracks,
        unavailable: 0,
    }
}

fn action(desktop: &mut Desktop, action: UiAction, now: Instant) -> Vec<DesktopEffect> {
    desktop.dispatch(DesktopEvent::Action(action), now)
}

fn import(effects: Vec<DesktopEffect>) -> (u64, usize, PlaylistId) {
    effects
        .into_iter()
        .find_map(|effect| match effect {
            DesktopEffect::Import { attempt, row, id } => Some((attempt, row, id)),
            _ => None,
        })
        .expect("a playlist import")
}

fn finish(
    desktop: &mut Desktop,
    (attempt, row, _): (u64, usize, PlaylistId),
    result: Result<Listing, String>,
    now: Instant,
) -> Vec<DesktopEffect> {
    let result = result.map(|listing| {
        let account =
            matches!(listing.id, PlaylistId::Spotify(_)).then(|| "fixture-account".into());
        (account, listing)
    });
    desktop.dispatch(
        DesktopEvent::Imported {
            attempt,
            row,
            result,
        },
        now,
    )
}

fn stream() -> ResolvedStream {
    ResolvedStream {
        url: "https://example.test/audio".into(),
        headers: Default::default(),
        format_id: "fixture".into(),
    }
}

#[test]
fn saved_links_survive_restart_and_recall_without_importing() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.sqlite3");
    let now = Instant::now();
    let key = "1234567890123456789012";
    let youtube = PlaylistId::YouTube(key.into());
    let spotify = PlaylistId::Spotify(key.into());
    let mut desktop = Desktop::new(Store::open(&path).unwrap(), Recordings::default()).unwrap();
    let input = format!(
        "{key}\n{}\n{}\nhttps://invalid.example",
        youtube.provider_link(),
        spotify.provider_link()
    );
    action(&mut desktop, UiAction::Import(input), now);
    drop(desktop);

    let mut desktop = Desktop::new(Store::open(&path).unwrap(), Recordings::default()).unwrap();
    assert!(desktop.view().playlists.is_empty());
    let effects = action(&mut desktop, UiAction::RecallLinks, now);
    assert!(
        matches!(effects.as_slice(), [DesktopEffect::ShowSavedLinks(links)] if links.iter().map(|link| &link.id).eq([&youtube, &spotify]) && links.iter().all(|link| link.details.is_none()))
    );
    assert!(desktop.view().playlists.is_empty());
}

fn resolving(effects: Vec<DesktopEffect>, expected: VideoId) -> u64 {
    effects
        .into_iter()
        .find_map(|effect| match effect {
            DesktopEffect::Resolve { generation, video } if video == expected => Some(generation),
            _ => None,
        })
        .expect("a stream resolution for the expected recording")
}

#[test]
fn failed_final_playlist_keeps_old_session_and_preserves_opening_order() {
    let directory = tempfile::tempdir().unwrap();
    let database = directory.path().join("desktop.sqlite3");
    let mut store = Store::open(&database).unwrap();
    let old_id = PlaylistId::YouTube("PLold".into());
    let old_tracks = [youtube('X'), youtube('Y')];
    store
        .save_listing(&listing(
            old_id.clone(),
            vec![
                track(old_tracks[0].clone(), "Old first"),
                track(old_tracks[1].clone(), "Old second"),
            ],
        ))
        .unwrap();
    let old = store.replace_session(&[old_id], &old_tracks, 0).unwrap();
    let now = Instant::now();
    let mut desktop = Desktop::new(store, Recordings::default()).unwrap();
    assert!(desktop.snapshot().is_none());
    let generation = resolving(action(&mut desktop, UiAction::Resume, now), video('X'));
    desktop.dispatch(
        DesktopEvent::Stream {
            generation,
            result: Ok(stream()),
        },
        now,
    );
    desktop.dispatch(
        DesktopEvent::Player(PlayerEvent::PlaybackRestarted { generation }),
        now,
    );

    let p = import(action(
        &mut desktop,
        UiAction::Import("PLplaylistP\nPLplaylistQ".into()),
        now,
    ));
    let q = import(finish(
        &mut desktop,
        p.clone(),
        Ok(listing(
            p.2,
            vec![track(youtube('A'), "A"), track(youtube('B'), "B")],
        )),
        now,
    ));
    assert!(!desktop.view().can_shuffle);
    finish(&mut desktop, q.clone(), Err("Last page failed".into()), now);
    assert!(!desktop.view().can_shuffle);
    assert!(desktop.view().playing);
    assert_eq!(desktop.snapshot().unwrap().session_id, old.session_id);
    action(&mut desktop, UiAction::TogglePlaylist(q.1), now);
    assert!(desktop.view().can_shuffle);
    action(&mut desktop, UiAction::TogglePlaylist(q.1), now);
    let retry = import(action(&mut desktop, UiAction::RetryImport(q.1), now));
    finish(&mut desktop, q, Err("Stale completion".into()), now);
    assert!(!desktop.view().can_shuffle);
    finish(
        &mut desktop,
        retry.clone(),
        Ok(listing(retry.2, vec![track(youtube('C'), "C")])),
        now,
    );
    action(&mut desktop, UiAction::AddOpening(2), now);
    action(&mut desktop, UiAction::AddOpening(0), now);
    let connection = rusqlite::Connection::open(&database).unwrap();
    connection
        .execute_batch(
            "CREATE TRIGGER refuse_replacement BEFORE DELETE ON sessions
         BEGIN SELECT RAISE(ABORT, 'fixture replacement error'); END;",
        )
        .unwrap();
    assert!(action(&mut desktop, UiAction::Shuffle, now).is_empty());
    let view = desktop.view();
    assert!(view.playing);
    assert!(view.status.contains("fixture replacement error"));
    assert_eq!(desktop.snapshot().unwrap().session_id, old.session_id);
    connection
        .execute_batch("DROP TRIGGER refuse_replacement;")
        .unwrap();
    let generation = resolving(action(&mut desktop, UiAction::Shuffle, now), video('C'));
    let saved = Store::open(&database).unwrap().resume().unwrap().unwrap();
    assert_eq!(
        saved
            .entries
            .iter()
            .take(2)
            .map(|e| &e.id)
            .collect::<Vec<_>>(),
        [&youtube('C'), &youtube('A')]
    );
    assert_ne!(saved.session_id, old.session_id);
    assert!(matches!(
        action(&mut desktop, UiAction::Close, now).as_slice(),
        [DesktopEffect::Close]
    ));
    let next_generation = resolving(
        desktop.dispatch(DesktopEvent::Media(MediaCommand::Next), now),
        video('A'),
    );
    assert!(next_generation > generation);
    assert_eq!(desktop.view().queue_cursor, Some(1));
    assert_eq!(desktop.view().title, "A");
}

fn loading(effects: &[DesktopEffect]) -> Option<u64> {
    effects.iter().find_map(|effect| match effect {
        DesktopEffect::Load { generation, .. } => Some(*generation),
        _ => None,
    })
}

fn prefetch_attempt(effects: &[DesktopEffect], expected: VideoId) -> u64 {
    effects
        .iter()
        .find_map(|effect| match effect {
            DesktopEffect::Prefetch { attempt, video } if *video == expected => Some(*attempt),
            _ => None,
        })
        .expect("a look-ahead for the expected video")
}

fn resolves(effects: &[DesktopEffect]) -> bool {
    effects
        .iter()
        .any(|effect| matches!(effect, DesktopEffect::Resolve { .. }))
}

#[test]
fn queue_click_reopens_finished_order_and_preserves_each_entries_heard_time() {
    let directory = tempfile::tempdir().unwrap();
    let database = directory.path().join("jump.sqlite3");
    let mut store = Store::open(&database).unwrap();
    let playlist = PlaylistId::YouTube("PLjump".into());
    let order = [youtube('A'), youtube('B')];
    store
        .save_listing(&listing(
            playlist.clone(),
            vec![
                track(order[0].clone(), "First"),
                track(order[1].clone(), "Second"),
            ],
        ))
        .unwrap();
    let saved = store
        .replace_session(&[playlist.clone()], &order, 1)
        .unwrap();
    store
        .checkpoint(&Checkpoint {
            session_id: saved.session_id,
            entry_index: 0,
            heard_ms: 4_000,
            cursor: 1,
            offset_ms: 14_000,
            video_id: Some(video('B')),
            finished: true,
        })
        .unwrap();
    let now = Instant::now();
    let mut desktop = Desktop::new(store, Recordings::default()).unwrap();
    let a = resolving(
        action(&mut desktop, UiAction::PlayQueueRow(0), now),
        video('A'),
    );
    desktop.dispatch(
        DesktopEvent::Stream {
            generation: a,
            result: Ok(stream()),
        },
        now,
    );
    let effects = desktop.dispatch(
        DesktopEvent::Player(PlayerEvent::PlaybackRestarted { generation: a }),
        now,
    );
    let fetch_b = prefetch_attempt(&effects, video('B'));
    let later = now + Duration::from_secs(1);
    desktop.dispatch(DesktopEvent::Media(MediaCommand::Pause), later);
    let a2 = resolving(
        action(&mut desktop, UiAction::PlayQueueRow(0), later),
        video('A'),
    );
    assert!(desktop
        .dispatch(
            DesktopEvent::Player(PlayerEvent::PlaybackRestarted { generation: a }),
            later
        )
        .is_empty());
    assert!(desktop
        .dispatch(
            DesktopEvent::Player(PlayerEvent::Eof { generation: a }),
            later
        )
        .is_empty());
    assert!(desktop
        .dispatch(
            DesktopEvent::Stream {
                generation: a,
                result: Ok(stream())
            },
            later
        )
        .is_empty());
    let effects = desktop.dispatch(
        DesktopEvent::Stream {
            generation: a2,
            result: Ok(stream()),
        },
        later,
    );
    assert!(matches!(
        effects.as_slice(),
        [DesktopEffect::Load {
            offset_ms: 0,
            paused: false,
            ..
        }]
    ));
    let effects = desktop.dispatch(
        DesktopEvent::Player(PlayerEvent::PlaybackRestarted { generation: a2 }),
        later,
    );
    let fetch_b2 = prefetch_attempt(&effects, video('B'));
    let end = later + Duration::from_secs(6);
    action(&mut desktop, UiAction::PlayQueueRow(1), end);
    assert!(desktop
        .dispatch(
            DesktopEvent::Prefetched {
                attempt: fetch_b,
                result: Ok(stream())
            },
            end
        )
        .is_empty());
    let effects = desktop.dispatch(
        DesktopEvent::Prefetched {
            attempt: fetch_b2,
            result: Ok(stream()),
        },
        end,
    );
    let b = loading(&effects).unwrap();

    let store = Store::open(&database).unwrap();
    let resumed = store.resume().unwrap().unwrap();
    assert_eq!(resumed.session_id, saved.session_id);
    assert_eq!(resumed.cursor, 1);
    assert_eq!(resumed.offset_ms, 0);
    assert!(!resumed.finished);
    assert_eq!(
        resumed
            .entries
            .iter()
            .map(|e| e.id.clone())
            .collect::<Vec<_>>(),
        order
    );
    assert!(resumed.entries[0].pinned && resumed.entries[0].counted);
    assert_eq!(resumed.entries[0].heard_ms, 11_000);
    assert_eq!(
        store.weighted_tracks(&[playlist]).unwrap()[0].heard_count,
        1
    );

    desktop.dispatch(
        DesktopEvent::Player(PlayerEvent::Eof { generation: b }),
        end,
    );
    resolving(
        action(&mut desktop, UiAction::PlayQueueRow(0), end),
        video('A'),
    );
    assert_eq!(desktop.snapshot().unwrap().session_id, saved.session_id);
}

#[test]
fn next_uses_the_prefetched_stream_and_waits_for_one_in_flight() {
    let directory = tempfile::tempdir().unwrap();
    let mut store = Store::open(&directory.path().join("desktop.sqlite3")).unwrap();
    let id = PlaylistId::YouTube("PLprefetch".into());
    let order = [youtube('A'), youtube('B'), youtube('C'), youtube('D')];
    store
        .save_listing(&listing(
            id.clone(),
            order.iter().map(|t| track(t.clone(), "T")).collect(),
        ))
        .unwrap();
    store.replace_session(&[id], &order, 0).unwrap();
    let now = Instant::now();
    let mut desktop = Desktop::new(store, Recordings::default()).unwrap();
    let a = resolving(action(&mut desktop, UiAction::Resume, now), video('A'));
    desktop.dispatch(
        DesktopEvent::Stream {
            generation: a,
            result: Ok(stream()),
        },
        now,
    );

    // Audio start fetches only the next entry's link.
    let effects = desktop.dispatch(
        DesktopEvent::Player(PlayerEvent::PlaybackRestarted { generation: a }),
        now,
    );
    let fetch_b = prefetch_attempt(&effects, video('B'));
    desktop.dispatch(
        DesktopEvent::Prefetched {
            attempt: fetch_b,
            result: Ok(stream()),
        },
        now,
    );
    let effects = desktop.dispatch(DesktopEvent::Media(MediaCommand::Next), now);
    assert!(
        !resolves(&effects),
        "a ready link must not start yt-dlp again"
    );
    let b = loading(&effects).expect("Next loads the prefetched stream at once");

    // Next while the look-ahead is still running waits for it instead of a second extractor.
    let effects = desktop.dispatch(
        DesktopEvent::Player(PlayerEvent::PlaybackRestarted { generation: b }),
        now,
    );
    let fetch_c = prefetch_attempt(&effects, video('C'));
    let effects = desktop.dispatch(DesktopEvent::Media(MediaCommand::Next), now);
    assert!(!resolves(&effects) && loading(&effects).is_none());
    let effects = desktop.dispatch(
        DesktopEvent::Prefetched {
            attempt: fetch_c,
            result: Ok(stream()),
        },
        now,
    );
    let c = loading(&effects).expect("the awaited look-ahead loads C");

    // Back leaves the look-ahead path: cancel it and resolve the earlier entry normally.
    let effects = desktop.dispatch(
        DesktopEvent::Player(PlayerEvent::PlaybackRestarted { generation: c }),
        now,
    );
    prefetch_attempt(&effects, video('D'));
    let effects = desktop.dispatch(DesktopEvent::Media(MediaCommand::Back), now);
    assert!(effects
        .iter()
        .any(|effect| matches!(effect, DesktopEffect::CancelPrefetch)));
    resolving(effects, video('B'));

    // A link older than an hour is fetched again instead of risking an expired URL.
    let mut store = Store::open(&directory.path().join("expiry.sqlite3")).unwrap();
    let id = PlaylistId::YouTube("PLexpiry".into());
    let order = [youtube('B'), youtube('C')];
    store
        .save_listing(&listing(
            id.clone(),
            order.iter().map(|t| track(t.clone(), "T")).collect(),
        ))
        .unwrap();
    store.replace_session(&[id], &order, 0).unwrap();
    let mut desktop = Desktop::new(store, Recordings::default()).unwrap();
    let a = resolving(action(&mut desktop, UiAction::Resume, now), video('B'));
    desktop.dispatch(
        DesktopEvent::Stream {
            generation: a,
            result: Ok(stream()),
        },
        now,
    );
    let effects = desktop.dispatch(
        DesktopEvent::Player(PlayerEvent::PlaybackRestarted { generation: a }),
        now,
    );
    let fetch_c = prefetch_attempt(&effects, video('C'));
    desktop.dispatch(
        DesktopEvent::Prefetched {
            attempt: fetch_c,
            result: Ok(stream()),
        },
        now,
    );
    let later = now + Duration::from_secs(61 * 60);
    resolving(
        desktop.dispatch(DesktopEvent::Media(MediaCommand::Next), later),
        video('C'),
    );
}

#[test]
fn removed_videos_are_listed_and_skipped_without_waiting() {
    use yourandy::source::SourceError;
    let directory = tempfile::tempdir().unwrap();
    let database = directory.path().join("desktop.sqlite3");
    let mut store = Store::open(&database).unwrap();
    let id = PlaylistId::YouTube("PLremoved".into());
    let order = [
        youtube('A'),
        youtube('B'),
        youtube('C'),
        youtube('D'),
        youtube('E'),
    ];
    store
        .save_listing(&listing(
            id.clone(),
            order
                .iter()
                .zip(["A song", "B song", "C song", "D song", "E song"])
                .map(|(t, title)| track(t.clone(), title))
                .collect(),
        ))
        .unwrap();
    // C was listed as gone earlier but plays now, so it must leave the list.
    store.mark_unavailable(&youtube('C')).unwrap();
    store.replace_session(&[id], &order, 0).unwrap();
    let now = Instant::now();
    let mut desktop = Desktop::new(store, Recordings::default()).unwrap();
    let a = resolving(action(&mut desktop, UiAction::Resume, now), video('A'));
    desktop.dispatch(
        DesktopEvent::Stream {
            generation: a,
            result: Ok(stream()),
        },
        now,
    );
    let effects = desktop.dispatch(
        DesktopEvent::Player(PlayerEvent::PlaybackRestarted { generation: a }),
        now,
    );
    let fetch_b = prefetch_attempt(&effects, video('B'));

    // The look-ahead finds B removed: list it now, and Next skips straight to C.
    desktop.dispatch(
        DesktopEvent::Prefetched {
            attempt: fetch_b,
            result: Err(SourceError::Removed("gone".into())),
        },
        now,
    );
    let effects = desktop.dispatch(DesktopEvent::Media(MediaCommand::Next), now);
    let c = resolving(effects, video('C'));
    assert_eq!(desktop.view().queue_cursor, Some(2));
    desktop.dispatch(
        DesktopEvent::Stream {
            generation: c,
            result: Ok(stream()),
        },
        now,
    );

    // A removal found while loading also lists the track and moves on by itself.
    let d = resolving(
        desktop.dispatch(DesktopEvent::Media(MediaCommand::Next), now),
        video('D'),
    );
    resolving(
        desktop.dispatch(
            DesktopEvent::Stream {
                generation: d,
                result: Err(SourceError::Removed("gone".into())),
            },
            now,
        ),
        video('E'),
    );

    let listed = Store::open(&database)
        .unwrap()
        .unavailable_tracks()
        .unwrap();
    let mut titles: Vec<_> = listed.into_iter().map(|(_, title)| title).collect();
    titles.sort();
    assert_eq!(titles, ["B song", "D song"]);
    assert_eq!(desktop.view().unavailable.len(), 2);
}

#[test]
fn search_filters_tracks_and_queue_by_every_word_ignoring_case_and_accents() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::open(&directory.path().join("desktop.sqlite3")).unwrap();
    let now = Instant::now();
    let mut desktop = Desktop::new(store, Recordings::default()).unwrap();
    let p = import(action(
        &mut desktop,
        UiAction::Import("PLsearch".into()),
        now,
    ));
    finish(
        &mut desktop,
        p.clone(),
        Ok(listing(
            p.2,
            vec![
                track(youtube('A'), "Hỗn hợp mùa hè"),
                track(youtube('B'), "Other song"),
                track(youtube('C'), "Bản HON HOP đêm"),
                track(youtube('D'), "Hợp âm"),
            ],
        )),
        now,
    );
    let titles = |rows: &yourandy::ui::Rows| {
        (0..rows.len())
            .map(|i| rows.get(i).unwrap())
            .collect::<Vec<_>>()
    };

    action(&mut desktop, UiAction::SearchTracks("hon  Hợp".into()), now);
    assert_eq!(
        titles(&desktop.view().tracks),
        ["Hỗn hợp mùa hè", "Bản HON HOP đêm"]
    );
    // A row picked from the filtered list adds that track, not the unfiltered row at the same index.
    action(&mut desktop, UiAction::AddOpening(1), now);
    assert_eq!(titles(&desktop.view().opening), ["Bản HON HOP đêm"]);
    action(&mut desktop, UiAction::SearchTracks("dem".into()), now);
    assert_eq!(titles(&desktop.view().tracks), ["Bản HON HOP đêm"]);
    action(&mut desktop, UiAction::SearchTracks(String::new()), now);
    assert_eq!(desktop.view().tracks.len(), 4);

    resolving(action(&mut desktop, UiAction::Shuffle, now), video('C'));
    action(&mut desktop, UiAction::SearchQueue("HOP".into()), now);
    let view = desktop.view();
    let queue = titles(&view.queue);
    assert_eq!(queue.len(), 3, "{queue:?}");
    assert_eq!(queue[0], "▶ Bản HON HOP đêm");
    assert_eq!(view.queue_cursor, Some(0));
    action(&mut desktop, UiAction::SearchQueue("other".into()), now);
    let view = desktop.view();
    assert_eq!(titles(&view.queue), ["Other song"]);
    assert_eq!(view.queue_cursor, None, "the playing track is filtered out");
    resolving(
        action(&mut desktop, UiAction::PlayQueueRow(0), now),
        video('B'),
    );
    assert_eq!(desktop.view().queue_cursor, Some(0));
    assert!(action(&mut desktop, UiAction::PlayQueueRow(1), now).is_empty());
}

#[test]
fn spotify_playback_searches_after_commit_and_remembers_manual_correction() {
    let directory = tempfile::tempdir().unwrap();
    let database = directory.path().join("desktop.sqlite3");
    let store = Store::open(&database).unwrap();
    let account = "fixture-account";
    let now = Instant::now();
    let mut desktop =
        Desktop::new(store, Recordings::with_fixture_account(account.into())).unwrap();
    let playlist = import(action(
        &mut desktop,
        UiAction::Import("https://open.spotify.com/playlist/01AAAAAAAAAAAAAAAAAAAA".into()),
        now,
    ));
    let tracks: Vec<_> = (0..3_000)
        .map(|index| {
            track(
                TrackId::Spotify(format!("track{index:04}")),
                &format!("Song {index}"),
            )
        })
        .collect();
    let a = tracks[2999].id.clone();
    let b = tracks[0].id.clone();
    let c = tracks[1].id.clone();
    let effects = finish(
        &mut desktop,
        playlist.clone(),
        Ok(listing(playlist.2, tracks)),
        now,
    );
    assert!(effects.is_empty());
    for index in [2999, 0, 1] {
        assert!(action(&mut desktop, UiAction::AddOpening(index), now).is_empty());
    }
    let generation = search(action(&mut desktop, UiAction::Shuffle, now), &a);
    let saved = Store::open(&database).unwrap().resume().unwrap().unwrap();
    assert_eq!(saved.entries.len(), 3_000);
    assert_eq!(saved.entries[0].id, a);

    let candidate = Candidate {
        video_id: video('A'),
        title: "Song 2999".into(),
        artists: vec!["Artist".into()],
        channel: Some("Artist - Topic".into()),
        duration_ms: Some(180_000),
        official: true,
    };
    resolving(
        desktop.dispatch(
            DesktopEvent::Candidates {
                generation,
                result: Ok(vec![candidate]),
            },
            now,
        ),
        video('A'),
    );
    desktop.dispatch(
        DesktopEvent::Stream {
            generation,
            result: Ok(stream()),
        },
        now,
    );
    desktop.dispatch(
        DesktopEvent::Player(PlayerEvent::PlaybackRestarted { generation }),
        now,
    );
    let next = now + Duration::from_millis(4_999);
    let b_generation = search(action(&mut desktop, UiAction::Next, next), &b);
    let effects = desktop.dispatch(
        DesktopEvent::Candidates {
            generation: b_generation,
            result: Ok(Vec::new()),
        },
        next,
    );
    search(effects, &c);
    assert_eq!(desktop.snapshot().unwrap().entries[1].heard_ms, 0);
    action(
        &mut desktop,
        UiAction::ConfirmRecording(b.clone(), video('B')),
        next,
    );
    action(&mut desktop, UiAction::Exit, next);
    drop(desktop);

    let mut desktop = Desktop::new(
        Store::open(&database).unwrap(),
        Recordings::with_fixture_account(account.into()),
    )
    .unwrap();
    search(action(&mut desktop, UiAction::Resume, next), &c);
    resolving(action(&mut desktop, UiAction::Back, next), video('B'));
    assert_eq!(desktop.snapshot().unwrap().entries[1].id, b);
}

fn search(effects: Vec<DesktopEffect>, expected: &TrackId) -> u64 {
    let searches = effects
        .into_iter()
        .filter_map(|effect| match effect {
            DesktopEffect::Search { generation, track } => Some((generation, track.id)),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(searches.len(), 1);
    assert_eq!(&searches[0].1, expected);
    searches[0].0
}

#[test]
#[ignore = "requires YOURANDY_LIBMPV_DIR with a compatible x64 libmpv-2.dll"]
fn native_loading_failure_refreshes_once_at_the_saved_offset() {
    use std::{
        io::{BufRead, BufReader, Write},
        net::TcpListener,
        path::PathBuf,
        thread,
    };

    let directory = tempfile::tempdir().unwrap();
    let mut store = Store::open(&directory.path().join("desktop.sqlite3")).unwrap();
    let id = PlaylistId::YouTube("PLoriginal".into());
    store
        .save_listing(&listing(id.clone(), vec![track(youtube('A'), "A")]))
        .unwrap();
    let saved = store.replace_session(&[id], &[youtube('A')], 0).unwrap();
    store
        .checkpoint(&Checkpoint {
            session_id: saved.session_id,
            entry_index: 0,
            heard_ms: 4_999,
            cursor: 0,
            offset_ms: 7_321,
            video_id: Some(video('A')),
            finished: false,
        })
        .unwrap();
    let mut desktop = Desktop::new(store, Recordings::default()).unwrap();
    let libmpv = PathBuf::from(std::env::var_os("YOURANDY_LIBMPV_DIR").unwrap());
    let mut player = Player::open_from(&libmpv, AudioOutput::Null).unwrap();
    let server = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let url = format!("http://{}/temporary.wav", server.local_addr().unwrap());
    server.set_nonblocking(true).unwrap();
    let server = thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(12);
        let mut served = 0;
        while served < 2 && Instant::now() < deadline {
            match server.accept() {
                Ok((mut socket, _)) => {
                    socket.set_nonblocking(false).unwrap();
                    socket
                        .set_read_timeout(Some(Duration::from_secs(1)))
                        .unwrap();
                    for line in BufReader::new(&mut socket).lines() {
                        if line.unwrap().is_empty() {
                            break;
                        }
                    }
                    socket.write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
                    served += 1;
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(5));
                }
                Err(error) => panic!("fixture listener: {error}"),
            }
        }
        served
    });

    let mut generation = resolving(
        action(&mut desktop, UiAction::Resume, Instant::now()),
        video('A'),
    );
    for attempt in 0..2 {
        let effects = desktop.dispatch(
            DesktopEvent::Stream {
                generation,
                result: Ok(ResolvedStream {
                    url: url.clone(),
                    ..stream()
                }),
            },
            Instant::now(),
        );
        let (stream, offset_ms, paused) = effects
            .into_iter()
            .find_map(|effect| match effect {
                DesktopEffect::Load {
                    generation: active,
                    stream,
                    offset_ms,
                    paused,
                } if active == generation => Some((stream, offset_ms, paused)),
                _ => None,
            })
            .unwrap();
        assert_eq!(offset_ms, 7_321);
        player.load(generation, stream, offset_ms, paused).unwrap();
        let failure = loop {
            let event = player
                .wait_event(Duration::from_secs(5))
                .expect("a libmpv event for the refused stream");
            if matches!(event, PlayerEvent::Failed { .. }) {
                break event;
            }
        };
        let effects = desktop.dispatch(DesktopEvent::Player(failure), Instant::now());
        if attempt == 0 {
            generation = resolving(effects, video('A'));
        } else {
            assert!(
                matches!(effects.as_slice(), [DesktopEffect::Cancel(active)] if *active == generation)
            );
            assert!(desktop.view().can_retry_playback);
        }
    }
    assert_eq!(desktop.snapshot().unwrap().cursor, 0);
    assert_eq!(desktop.snapshot().unwrap().entries[0].heard_ms, 4_999);
    assert_eq!(server.join().unwrap(), 2);
}
