#![cfg(windows)]

use std::time::{Duration, Instant};

use yourandy::{
    catalog::{Listing, PlaylistId, Track, TrackId, VideoId},
    desktop::{Desktop, DesktopEffect, DesktopEvent, PublicRecordingFixture},
    formats::ResolvedStream,
    matching::Candidate,
    player::{AudioOutput, Player, PlayerEvent},
    recordings::Recordings,
    source::SourceError,
    spotify_public::SpotifyPublicReader,
    store::{Checkpoint, RecordingScope, Store, StoredMatch},
    ui::{PlaylistRow, PlaylistState, TrackRow, UiAction},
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
        duplicates: 0,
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
            result: result.map_err(Into::into),
        },
        now,
    )
}

fn stream() -> ResolvedStream {
    ResolvedStream {
        url: "https://example.test/audio".into(),
        headers: Default::default(),
        artist: String::new(),
        format_id: "fixture".into(),
    }
}

#[test]
fn first_shuffle_reuses_the_single_prepared_lookup_before_or_after_it_finishes() {
    for ready in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let mut desktop = Desktop::new(
            Store::open(&dir.path().join("first.sqlite")).unwrap(),
            Recordings::default(),
        )
        .unwrap();
        let now = Instant::now();
        let request = import(action(
            &mut desktop,
            UiAction::Import("PLfixture".into()),
            now,
        ));
        assert!(desktop
            .dispatch(DesktopEvent::PrepareFirstShuffle, now)
            .is_empty());
        let songs = listing(
            request.2.clone(),
            vec![track(youtube('A'), "A"), track(youtube('B'), "B")],
        );
        finish(&mut desktop, request, Ok(songs), now);
        let (attempt, videos) =
            fetch_of(&desktop.dispatch(DesktopEvent::PrepareFirstShuffle, now)).unwrap();
        assert_eq!(videos.last(), Some(&video('A')));
        assert_eq!(videos.len(), if videos[0] == video('A') { 1 } else { 2 });
        assert!(desktop.snapshot().is_none());
        assert!(desktop
            .dispatch(DesktopEvent::PrepareFirstShuffle, now)
            .is_empty());
        let first = videos[0].clone();
        if ready {
            assert!(loading(&fetched(
                &mut desktop,
                attempt,
                first.clone(),
                Ok(stream()),
                now
            ))
            .is_none());
            desktop.dispatch(DesktopEvent::FetchDone { attempt }, now);
        }
        assert!(!desktop.view().loading);
        let effects = action(&mut desktop, UiAction::Shuffle, now);
        assert!(desktop.view().loading);
        assert_eq!(
            desktop.snapshot().unwrap().entries[0].id,
            TrackId::YouTube(first.clone())
        );
        if ready {
            assert!(loading(&effects).is_some());
        } else {
            assert!(fetch_of(&effects).is_none());
            assert!(loading(&fetched(&mut desktop, attempt, first, Ok(stream()), now)).is_some());
        }
    }
}

#[test]
fn ordered_play_uses_playlist_and_track_order_and_ignores_opening() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ordered.sqlite3");
    let now = Instant::now();
    let mut desktop = Desktop::new(Store::open(&path).unwrap(), Recordings::default()).unwrap();
    let first = import(action(
        &mut desktop,
        UiAction::Import("PLplaylistZ\nPLplaylistA".into()),
        now,
    ));
    let first_id = first.2.clone();
    let second = import(finish(
        &mut desktop,
        first,
        Ok(listing(
            first_id.clone(),
            vec![track(youtube('C'), "C"), track(youtube('A'), "A")],
        )),
        now,
    ));
    assert!(action(&mut desktop, UiAction::PlayInOrder, now).is_empty());
    assert!(desktop.snapshot().is_none());
    let second_id = second.2.clone();
    finish(
        &mut desktop,
        second,
        Ok(listing(
            second_id.clone(),
            vec![track(youtube('A'), "A"), track(youtube('B'), "B")],
        )),
        now,
    );
    action(&mut desktop, UiAction::AddOpening(2), now);
    let (attempt, videos) =
        fetch_of(&desktop.dispatch(DesktopEvent::PrepareFirstShuffle, now)).unwrap();
    assert_eq!(&videos[..2], &[video('B'), video('C')]);
    let effects = action(&mut desktop, UiAction::PlayInOrder, now);
    assert!(fetch_of(&effects).is_none() && !cancels_fetch(&effects));
    assert!(loading(&fetched(
        &mut desktop,
        attempt,
        video('C'),
        Ok(stream()),
        now
    ))
    .is_some());
    let saved = Store::open(&path).unwrap().resume().unwrap().unwrap();
    assert_eq!(saved.playlists, [first_id.clone(), second_id.clone()]);
    assert!(saved.entries.iter().all(|entry| !entry.pinned));
    assert!(saved.entries.iter().map(|entry| &entry.id).eq([
        &youtube('C'),
        &youtube('A'),
        &youtube('B')
    ]));
    let before = desktop.view();
    let active = desktop.snapshot().cloned();
    let effects = action(&mut desktop, UiAction::ForgetLink(first_id), now);
    assert!(
        matches!(effects.as_slice(), [DesktopEffect::ShowSavedLinks(links)] if links.len() == 1 && links[0].id == second_id)
    );
    let after = desktop.view();
    assert_eq!(before.playlist_rows, after.playlist_rows);
    assert_eq!(before.queue.len(), after.queue.len());
    assert_eq!(desktop.snapshot(), active.as_ref());
    assert_eq!(Store::open(&path).unwrap().resume().unwrap(), Some(saved));
    assert_eq!(desktop.view().opening.len(), 1);
}

#[test]
fn opening_edits_retain_the_ordinary_draw_and_only_fetch_missing_starters() {
    let (_directory, mut desktop) = numbered_queue(1);
    let now = Instant::now();
    let request = import(action(
        &mut desktop,
        UiAction::Import("PLchoices".into()),
        now,
    ));
    let songs = listing(
        request.2.clone(),
        ('A'..='F').map(|c| track(youtube(c), "Choice")).collect(),
    );
    finish(&mut desktop, request, Ok(songs), now);
    let prepare = |desktop: &mut Desktop| desktop.dispatch(DesktopEvent::PrepareFirstShuffle, now);
    let (attempt, videos) = fetch_of(&prepare(&mut desktop)).unwrap();
    let ordinary = videos[0].clone();
    for id in &videos {
        fetched(&mut desktop, attempt, id.clone(), Ok(stream()), now);
    }
    desktop.dispatch(DesktopEvent::FetchDone { attempt }, now);
    let choices: Vec<_> = ('A'..='F')
        .enumerate()
        .filter(|(_, c)| !videos.contains(&video(*c)))
        .collect();
    let [(first, a), (second, b)] = [choices[0], choices[1]];
    action(&mut desktop, UiAction::AddOpening(first), now);
    let (attempt, wanted) = fetch_of(&prepare(&mut desktop)).unwrap();
    assert_eq!(wanted, [video(a)]);
    action(&mut desktop, UiAction::AddOpening(second), now);
    assert!(prepare(&mut desktop).is_empty());
    fetched(&mut desktop, attempt, video(a), Ok(stream()), now);
    desktop.dispatch(DesktopEvent::FetchDone { attempt }, now);
    action(&mut desktop, UiAction::MoveOpeningUp(1), now);
    let (attempt, wanted) = fetch_of(&prepare(&mut desktop)).unwrap();
    assert_eq!(wanted, [video(b)]);
    fetched(&mut desktop, attempt, video(b), Ok(stream()), now);
    desktop.dispatch(DesktopEvent::FetchDone { attempt }, now);
    for index in [1, 0] {
        action(&mut desktop, UiAction::RemoveOpening(index), now);
        assert!(prepare(&mut desktop).is_empty());
    }
    assert!(loading(&action(&mut desktop, UiAction::Shuffle, now)).is_some());
    assert_eq!(
        desktop.snapshot().unwrap().entries[0].id,
        TrackId::YouTube(ordinary)
    );
}

#[test]
fn preparing_a_selection_preserves_resumable_playing_and_paused_sessions() {
    for state in ["resumable", "playing", "paused"] {
        let (directory, mut desktop) = numbered_queue(7);
        let now = Instant::now();
        let path = directory.path().join("cache.sqlite3");
        if state != "resumable" {
            let generation = resume_with_cache(&mut desktop, now, Ok(()));
            desktop.dispatch(
                DesktopEvent::Player(PlayerEvent::PlaybackRestarted { generation }),
                now,
            );
            if state == "paused" {
                desktop.dispatch(DesktopEvent::Media(MediaCommand::Pause), now);
            }
        }
        let saved = Store::open(&path).unwrap().resume().unwrap();
        let active = desktop.snapshot().cloned();
        let request = import(action(
            &mut desktop,
            UiAction::Import("PLselection".into()),
            now,
        ));
        let songs = listing(request.2.clone(), vec![track(youtube('A'), "A")]);
        finish(&mut desktop, request, Ok(songs), now);
        let prep = |desktop: &mut Desktop| desktop.dispatch(DesktopEvent::PrepareFirstShuffle, now);
        let (obsolete, ids) = fetch_of(&prep(&mut desktop)).unwrap();
        assert_eq!(ids, [video('A')]);
        action(&mut desktop, UiAction::TogglePlaylist(1), now);
        assert!(cancels_fetch(&prep(&mut desktop)));
        assert!(fetched(
            &mut desktop,
            obsolete,
            video('A'),
            Ok(numbered_stream(99)),
            now
        )
        .is_empty());
        action(&mut desktop, UiAction::TogglePlaylist(1), now);
        let (attempt, ids) = fetch_of(&prep(&mut desktop)).unwrap();
        assert_eq!(ids, [video('A')]);
        assert!(fetched(&mut desktop, attempt, video('A'), Ok(stream()), now).is_empty());
        assert!(desktop
            .dispatch(DesktopEvent::FetchDone { attempt }, now)
            .is_empty());
        assert_eq!(desktop.snapshot(), active.as_ref(), "{state}");
        assert_eq!(
            Store::open(&path).unwrap().resume().unwrap(),
            saved,
            "{state}"
        );
        assert!(loading(&action(&mut desktop, UiAction::PlayInOrder, now)).is_some());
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
    Store::open(&path)
        .unwrap()
        .remember_playlists(std::slice::from_ref(&spotify))
        .unwrap();
    let mut desktop = Desktop::new(Store::open(&path).unwrap(), Recordings::default()).unwrap();
    let input = format!(
        "{key}\n{}\n{}\nhttps://invalid.example",
        youtube.provider_link(),
        spotify.provider_link()
    );
    action(&mut desktop, UiAction::Import(input), now);
    drop(desktop);

    let mut desktop = Desktop::new(Store::open(&path).unwrap(), Recordings::default()).unwrap();
    // Only the Favourites row.
    assert_eq!(desktop.view().playlists.len(), 1);
    let effects = action(&mut desktop, UiAction::RecallLinks, now);
    assert!(
        matches!(effects.as_slice(), [DesktopEffect::ShowSavedLinks(links)] if links.iter().map(|link| &link.id).eq([&youtube]) && links.iter().all(|link| link.details.is_none()))
    );
    let effects = action(&mut desktop, UiAction::ForgetLink(youtube), now);
    assert!(
        matches!(effects.as_slice(), [DesktopEffect::ShowSavedLinks(links)] if links.is_empty())
    );
    let history = Store::open(&path).unwrap().playlist_history().unwrap();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].id, spotify);
    assert_eq!(desktop.view().playlists.len(), 1);
}

#[test]
fn pasting_a_playlist_after_a_video_link_recovers_without_extra_selection() {
    let dir = tempfile::tempdir().unwrap();
    let mut desktop = Desktop::new(
        Store::open(&dir.path().join("links.sqlite3")).unwrap(),
        Recordings::default(),
    )
    .unwrap();
    let now = Instant::now();
    let video_link = "https://youtu.be/aaaaaaaaaaa";
    let attempt = import(action(
        &mut desktop,
        UiAction::Import(format!(
            "{video_link}\nhttps://www.youtube.com/watch?v=aaaaaaaaaaa&list=PLgood"
        )),
        now,
    ));
    let listing = listing(attempt.2.clone(), vec![track(youtube('A'), "A")]);
    finish(&mut desktop, attempt, Ok(listing), now);
    let view = desktop.view();
    let failed = &view.playlist_rows[1];
    assert_eq!(failed.name, video_link);
    assert!(
        matches!(&failed.state, yourandy::ui::PlaylistState::Failed(message) if message == "Video link. Paste a playlist.")
    );
    assert!(!failed.can_retry && !failed.selected);
    assert!(view.can_shuffle);
    desktop.dispatch(DesktopEvent::Timer, now + Duration::from_millis(2_999));
    assert!(matches!(
        &desktop.view().playlist_rows[1].state,
        yourandy::ui::PlaylistState::Failed(message) if !message.is_empty()
    ));
    desktop.dispatch(DesktopEvent::Timer, now + Duration::from_secs(3));
    assert!(matches!(
        &desktop.view().playlist_rows[1].state,
        yourandy::ui::PlaylistState::Failed(message) if message.is_empty()
    ));
    action(
        &mut desktop,
        UiAction::Import(video_link.into()),
        now + Duration::from_secs(4),
    );
    assert!(matches!(
        &desktop.view().playlist_rows[1].state,
        yourandy::ui::PlaylistState::Failed(message) if !message.is_empty()
    ));
}

#[test]
fn unsupported_spotify_links_show_a_brief_error_below_each_link() {
    let dir = tempfile::tempdir().unwrap();
    let mut desktop = Desktop::new(
        Store::open(&dir.path().join("links.sqlite3")).unwrap(),
        Recordings::default(),
    )
    .unwrap();
    let now = Instant::now();
    let links = ["artist", "track"]
        .map(|kind| format!("https://open.spotify.com/{kind}/01AAAAAAAAAAAAAAAAAAAA"));
    let effects = action(&mut desktop, UiAction::Import(links.join("\n")), now);
    assert!(effects.is_empty());
    for (row, link) in desktop.view().playlist_rows[1..].iter().zip(&links) {
        assert_eq!(&row.name, link);
        assert!(
            matches!(&row.state, PlaylistState::Failed(message) if message.contains("Spotify playlist"))
        );
        assert!(!row.selected && !row.can_retry);
    }
    desktop.dispatch(DesktopEvent::Timer, now + Duration::from_secs(3));
    for row in &desktop.view().playlist_rows[1..] {
        assert!(matches!(&row.state, PlaylistState::Failed(message) if message.is_empty()));
    }
}

const PUBLIC_SPOTIFY_ID: &str = "01AAAAAAAAAAAAAAAAAAAA";
const PUBLIC_SPOTIFY_LINK: &str = "https://open.spotify.com/playlist/01AAAAAAAAAAAAAAAAAAAA";

fn with_public_spotify_fixture(desktop: Desktop) -> Desktop {
    let reader = SpotifyPublicReader::fixture(
        "unused-python".into(),
        "unused-script".into(),
        "unused-fixture".into(),
        Duration::from_secs(1),
    );
    desktop.with_public_spotify_fixture(PUBLIC_SPOTIFY_ID.into(), reader)
}

fn prepared_recording(effects: &[DesktopEffect]) -> (u64, TrackId) {
    effects
        .iter()
        .find_map(|effect| match effect {
            DesktopEffect::PrepareRecording { attempt, track } => {
                Some((*attempt, track.id.clone()))
            }
            _ => None,
        })
        .expect("a public recording lookup")
}

fn public_fetch(effects: &[DesktopEffect]) -> (u64, Vec<VideoId>) {
    effects
        .iter()
        .find_map(|effect| match effect {
            DesktopEffect::FetchPublic { attempt, videos } => Some((*attempt, videos.clone())),
            _ => None,
        })
        .expect("an offline stream fetch")
}

fn public_candidate(song: &Track, video_id: VideoId) -> Candidate {
    Candidate {
        video_id,
        title: song.title.clone(),
        artists: song.artists.clone(),
        channel: Some("Artist - Topic".into()),
        duration_ms: song.duration_ms,
        official: true,
    }
}

fn finish_public_match(
    desktop: &mut Desktop,
    attempt: u64,
    song: &Track,
    video_id: VideoId,
    now: Instant,
) -> Vec<DesktopEffect> {
    desktop.dispatch(
        DesktopEvent::PreparedRecording {
            attempt,
            result: Ok(vec![public_candidate(song, video_id)]),
        },
        now,
    )
}

#[test]
fn preparing_a_public_spotify_starter_reuses_the_lookup_when_play_is_pressed() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("public-starter.sqlite");
    let mut desktop = with_public_spotify_fixture(
        Desktop::new(Store::open(&path).unwrap(), Recordings::default()).unwrap(),
    )
    .with_public_recording_fixture(Default::default());
    let now = Instant::now();
    let request = import(action(
        &mut desktop,
        UiAction::Import(PUBLIC_SPOTIFY_LINK.into()),
        now,
    ));
    let song = track(TrackId::Spotify("01BBBBBBBBBBBBBBBBBBBB".into()), "Song");
    finish(
        &mut desktop,
        request.clone(),
        Ok(listing(request.2, vec![song.clone()])),
        now,
    );

    let effects = desktop.dispatch(DesktopEvent::PrepareFirstShuffle, now);
    let (attempt, id) = prepared_recording(&effects);
    assert_eq!(id, song.id);
    assert!(!desktop.view().loading);
    assert!(desktop.snapshot().is_none());
    let effects = action(&mut desktop, UiAction::PlayInOrder, now);
    assert!(!effects.iter().any(|effect| matches!(
        effect,
        DesktopEffect::PrepareRecording { .. } | DesktopEffect::Search { .. }
    )));
    assert!(desktop.view().loading);
    assert_eq!(desktop.view().loading_percent, 25);
    assert_eq!(desktop.snapshot().unwrap().entries[0].id, song.id);
    action(&mut desktop, UiAction::Close, now);
    desktop.dispatch(DesktopEvent::Media(MediaCommand::Pause), now);
    let (attempt, videos) = public_fetch(&finish_public_match(
        &mut desktop,
        attempt,
        &song,
        video('S'),
        now,
    ));
    assert_eq!(videos, [video('S')]);
    assert!(matches!(
        fetched(&mut desktop, attempt, video('S'), Ok(stream()), now).as_slice(),
        [DesktopEffect::Load { paused: true, .. }]
    ));
    assert_eq!(
        Store::open(&path)
            .unwrap()
            .recording_match(RecordingScope::Public, &song.id)
            .unwrap(),
        Some(StoredMatch::Automatic(video('S')))
    );
}

#[test]
fn failed_public_foreground_match_waits_for_explicit_retry() {
    let dir = tempfile::tempdir().unwrap();
    let now = Instant::now();
    let mut desktop = with_public_spotify_fixture(
        Desktop::new(
            Store::open(&dir.path().join("public-match-retry.sqlite")).unwrap(),
            Recordings::default(),
        )
        .unwrap(),
    )
    .with_public_recording_fixture(Default::default());
    let request = import(action(
        &mut desktop,
        UiAction::Import(PUBLIC_SPOTIFY_LINK.into()),
        now,
    ));
    let song = track(TrackId::Spotify("01BBBBBBBBBBBBBBBBBBBB".into()), "Song");
    finish(
        &mut desktop,
        request.clone(),
        Ok(listing(request.2, vec![song.clone()])),
        now,
    );
    let (attempt, _) = prepared_recording(&action(&mut desktop, UiAction::PlayInOrder, now));
    let effects = desktop.dispatch(
        DesktopEvent::PreparedRecording {
            attempt,
            result: Err(SourceError::Tool("Temporary lookup failure".into())),
        },
        now,
    );
    assert!(effects
        .iter()
        .all(|effect| !matches!(effect, DesktopEffect::PrepareRecording { .. })));
    assert!(!desktop.view().loading);
    assert_eq!(desktop.snapshot().unwrap().cursor, 0);
    let (retry, id) = prepared_recording(&action(&mut desktop, UiAction::RetryPlayback, now));
    assert_ne!(attempt, retry);
    assert_eq!(id, song.id);
}

#[test]
fn three_unmatched_spotify_tracks_show_recovery_instructions_until_next() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open(&dir.path().join("public-review-limit.sqlite")).unwrap();
    let playlist = PlaylistId::SpotifyPublic(PUBLIC_SPOTIFY_ID.into());
    let songs: Vec<_> = (0..5)
        .map(|index| track(TrackId::Spotify(format!("track{index}")), "Song"))
        .collect();
    store
        .save_public_spotify_listing(&listing(playlist.clone(), songs.clone()))
        .unwrap();
    for song in &songs[1..4] {
        store
            .save_recording_match(RecordingScope::Public, &song.id, &StoredMatch::NeedsReview)
            .unwrap();
    }
    for index in [0, 4] {
        store
            .save_recording_match(
                RecordingScope::Public,
                &songs[index].id,
                &StoredMatch::Automatic(numbered(index)),
            )
            .unwrap();
    }
    store
        .replace_session(
            &[playlist],
            &songs.iter().map(|song| song.id.clone()).collect::<Vec<_>>(),
            0,
        )
        .unwrap();
    let mut desktop = Desktop::new(store, Recordings::default())
        .unwrap()
        .with_public_recording_fixture(Default::default());
    let now = Instant::now();
    let (attempt, _) = public_fetch(&action(&mut desktop, UiAction::Resume, now));
    let generation = loading(&fetched(
        &mut desktop,
        attempt,
        numbered(0),
        Ok(stream()),
        now,
    ))
    .expect("the first song loads");
    fetched(&mut desktop, attempt, numbered(4), Ok(stream()), now);
    desktop.dispatch(DesktopEvent::FetchDone { attempt }, now);
    desktop.dispatch(
        DesktopEvent::Player(PlayerEvent::PlaybackRestarted { generation }),
        now,
    );
    let effects = desktop.dispatch(DesktopEvent::Player(PlayerEvent::Eof { generation }), now);
    assert!(loading(&effects).is_none());
    let view = desktop.view();
    assert_eq!(view.queue_cursor, Some(3));
    assert!(view.status_error);
    assert!(view.status.contains("3 tracks in a row"), "{}", view.status);
    assert!(view.status.contains("Next") && view.status.contains("Needs a recording"));
    assert!(view.can_next && view.can_retry_playback);
    assert_eq!(view.recordings.len(), 3);

    assert!(loading(&next(&mut desktop, now)).is_some());
    assert_eq!(desktop.view().queue_cursor, Some(4));
    assert!(!desktop.view().status_error);
}

#[test]
fn public_starter_and_youtube_entry_share_an_offline_link_in_playlist_order() {
    let dir = tempfile::tempdir().unwrap();
    let now = Instant::now();
    let song = track(
        TrackId::Spotify("01BBBBBBBBBBBBBBBBBBBB".into()),
        "Shared recording",
    );
    let recording = video('S');
    let mut fixture = PublicRecordingFixture::default();
    fixture.streams.insert(recording.clone(), Ok(stream()));
    let mut desktop = with_public_spotify_fixture(
        Desktop::new(
            Store::open(&dir.path().join("shared.sqlite")).unwrap(),
            Recordings::default(),
        )
        .unwrap(),
    )
    .with_public_recording_fixture(fixture);
    let first = import(action(
        &mut desktop,
        UiAction::Import(format!("PLmixed\n{PUBLIC_SPOTIFY_LINK}")),
        now,
    ));
    let youtube_playlist = first.2.clone();
    let second = import(finish(
        &mut desktop,
        first,
        Ok(listing(
            youtube_playlist,
            vec![track(youtube('S'), "Same video")],
        )),
        now,
    ));
    finish(
        &mut desktop,
        second.clone(),
        Ok(listing(second.2, vec![song.clone()])),
        now,
    );
    action(&mut desktop, UiAction::AddOpening(1), now);
    let (lookup, id) =
        prepared_recording(&desktop.dispatch(DesktopEvent::PrepareFirstShuffle, now));
    assert_eq!(id, song.id);
    let (batch, videos) = public_fetch(&finish_public_match(
        &mut desktop,
        lookup,
        &song,
        recording.clone(),
        now,
    ));
    assert_eq!(videos, [recording.clone()]);
    assert!(fetched(&mut desktop, batch, recording, Ok(stream()), now).is_empty());
    assert!(desktop
        .dispatch(DesktopEvent::FetchDone { attempt: batch }, now)
        .is_empty());

    let first = loading(&action(&mut desktop, UiAction::PlayInOrder, now)).unwrap();
    let entries = &desktop.snapshot().unwrap().entries;
    assert_eq!(
        entries.iter().map(|entry| &entry.id).collect::<Vec<_>>(),
        [&youtube('S'), &song.id]
    );
    assert!(entries.iter().all(|entry| !entry.pinned));
    desktop.dispatch(
        DesktopEvent::Player(PlayerEvent::PlaybackRestarted { generation: first }),
        now,
    );
    action(&mut desktop, UiAction::Close, now);
    let next = desktop.dispatch(DesktopEvent::Media(MediaCommand::Next), now);
    assert!(matches!(
        next.last(),
        Some(DesktopEffect::Load { offset_ms: 0, .. })
    ));
    assert_eq!(desktop.snapshot().unwrap().cursor, 1);
    let back = desktop.dispatch(DesktopEvent::Media(MediaCommand::Back), now);
    assert!(loading(&back).is_some());
    assert_eq!(desktop.snapshot().unwrap().cursor, 0);
}

#[test]
fn changing_public_opening_discards_obsolete_matches_and_keeps_the_ordinary_shuffle() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("public-opening.sqlite");
    let now = Instant::now();
    let mut desktop = with_public_spotify_fixture(
        Desktop::new(Store::open(&path).unwrap(), Recordings::default()).unwrap(),
    )
    .with_public_recording_fixture(Default::default());
    let request = import(action(
        &mut desktop,
        UiAction::Import(PUBLIC_SPOTIFY_LINK.into()),
        now,
    ));
    let songs: Vec<_> = ('A'..='D')
        .map(|letter| {
            track(
                TrackId::Spotify(letter.to_string()),
                &format!("Song {letter}"),
            )
        })
        .collect();
    finish(
        &mut desktop,
        request.clone(),
        Ok(listing(request.2, songs.clone())),
        now,
    );
    let prepare = |desktop: &mut Desktop| desktop.dispatch(DesktopEvent::PrepareFirstShuffle, now);
    let (attempt, ordinary) = prepared_recording(&prepare(&mut desktop));
    let song = songs.iter().find(|song| song.id == ordinary).unwrap();
    let (fetch, _) = public_fetch(&finish_public_match(
        &mut desktop,
        attempt,
        song,
        video('Q'),
        now,
    ));
    fetched(&mut desktop, fetch, video('Q'), Ok(stream()), now);
    let remaining = desktop.dispatch(DesktopEvent::FetchDone { attempt: fetch }, now);
    if ordinary != songs[0].id {
        let (attempt, id) = prepared_recording(&remaining);
        assert_eq!(id, songs[0].id);
        let (fetch, _) = public_fetch(&finish_public_match(
            &mut desktop,
            attempt,
            &songs[0],
            video('P'),
            now,
        ));
        fetched(&mut desktop, fetch, video('P'), Ok(stream()), now);
        desktop.dispatch(DesktopEvent::FetchDone { attempt: fetch }, now);
    }

    let openings: Vec<_> = (1..songs.len())
        .filter(|&index| songs[index].id != ordinary)
        .collect();
    action(&mut desktop, UiAction::AddOpening(openings[0]), now);
    let (old, _) = prepared_recording(&prepare(&mut desktop));
    action(&mut desktop, UiAction::AddOpening(openings[1]), now);
    action(&mut desktop, UiAction::MoveOpeningUp(1), now);
    let (new, id) = prepared_recording(&prepare(&mut desktop));
    assert_eq!(id, songs[openings[1]].id);
    assert!(
        finish_public_match(&mut desktop, old, &songs[openings[0]], video('O'), now).is_empty()
    );
    assert_eq!(
        Store::open(&path)
            .unwrap()
            .recording_match(RecordingScope::Public, &songs[openings[0]].id)
            .unwrap(),
        None
    );
    action(&mut desktop, UiAction::RemoveOpening(1), now);
    action(&mut desktop, UiAction::RemoveOpening(0), now);
    assert!(prepare(&mut desktop).is_empty());
    assert!(
        finish_public_match(&mut desktop, new, &songs[openings[1]], video('N'), now).is_empty()
    );

    let effects = action(&mut desktop, UiAction::Shuffle, now);
    assert!(loading(&effects).is_some());
    assert_eq!(desktop.snapshot().unwrap().entries[0].id, ordinary);
    assert!(desktop
        .snapshot()
        .unwrap()
        .entries
        .iter()
        .all(|entry| !entry.pinned));
}

#[test]
fn public_resume_preloads_six_and_rapid_next_retires_the_old_fetch() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("public-resume.sqlite");
    let open = || {
        Desktop::new(Store::open(&path).unwrap(), Recordings::default())
            .unwrap()
            .with_public_recording_fixture(Default::default())
    };
    let mut store = Store::open(&path).unwrap();
    let playlist = PlaylistId::SpotifyPublic(PUBLIC_SPOTIFY_ID.into());
    let songs: Vec<_> = (0..10)
        .map(|index| {
            track(
                TrackId::Spotify(format!("track{index}")),
                &format!("Song {index}"),
            )
        })
        .collect();
    store
        .save_public_spotify_listing(&listing(playlist.clone(), songs.clone()))
        .unwrap();
    for (index, song) in songs.iter().enumerate() {
        store
            .save_recording_match(
                RecordingScope::Public,
                &song.id,
                &StoredMatch::Manual(numbered(index)),
            )
            .unwrap();
    }
    store
        .replace_session(
            &[playlist],
            &songs.iter().map(|song| song.id.clone()).collect::<Vec<_>>(),
            0,
        )
        .unwrap();
    drop(store);

    let now = Instant::now();
    let mut desktop = open();
    let (original, videos) = public_fetch(&action(&mut desktop, UiAction::Resume, now));
    assert_eq!(videos, (0..7).map(numbered).collect::<Vec<_>>());
    action(&mut desktop, UiAction::Close, now);
    let effects = desktop.dispatch(DesktopEvent::Media(MediaCommand::Next), now);
    assert!(cancels_fetch(&effects));
    let (second, videos) = public_fetch(&effects);
    assert_eq!(videos, (1..8).map(numbered).collect::<Vec<_>>());
    let effects = desktop.dispatch(DesktopEvent::Media(MediaCommand::Next), now);
    assert!(cancels_fetch(&effects));
    let (latest, videos) = public_fetch(&effects);
    assert_eq!(videos, (2..9).map(numbered).collect::<Vec<_>>());
    for stale in [original, second] {
        assert!(fetched(&mut desktop, stale, numbered(2), Ok(stream()), now).is_empty());
    }
    assert!(desktop.view().loading);
    let generation = loading(&fetched(
        &mut desktop,
        latest,
        numbered(2),
        Ok(stream()),
        now,
    ))
    .unwrap();
    desktop.dispatch(
        DesktopEvent::Player(PlayerEvent::PlaybackRestarted { generation }),
        now,
    );
    desktop.dispatch(
        DesktopEvent::SeekAccepted {
            generation,
            position_ms: 42_000,
        },
        now,
    );
    let saved = desktop.snapshot().unwrap().clone();
    assert_eq!(saved.cursor, 2);
    action(&mut desktop, UiAction::Exit, now);
    drop(desktop);

    let mut desktop = open();
    let (resumed, videos) = public_fetch(&action(&mut desktop, UiAction::Resume, now));
    assert_eq!(videos.first(), Some(&numbered(2)));
    let effects = fetched(&mut desktop, resumed, numbered(2), Ok(stream()), now);
    assert!(effects.iter().any(|effect| matches!(
        effect,
        DesktopEffect::Load {
            offset_ms: 42_000,
            ..
        }
    )));
    assert_eq!(desktop.snapshot().unwrap().entries, saved.entries);
}

#[test]
fn mixed_import_waits_for_every_selected_source_and_leaves_playback_running() {
    let dir = tempfile::tempdir().unwrap();
    let database = dir.path().join("mixed.sqlite3");
    let mut store = Store::open(&database).unwrap();
    let old_id = PlaylistId::YouTube("PLold".into());
    let old_track = youtube('X');
    store
        .save_listing(&listing(
            old_id.clone(),
            vec![track(old_track.clone(), "Playing")],
        ))
        .unwrap();
    let old_session = store.replace_session(&[old_id], &[old_track], 0).unwrap();
    let mut desktop =
        with_public_spotify_fixture(Desktop::new(store, Recordings::default()).unwrap());
    let now = Instant::now();
    let attempt = fetching(&action(&mut desktop, UiAction::Resume, now), video('X'));
    let generation = loading(&fetched(
        &mut desktop,
        attempt,
        video('X'),
        Ok(stream()),
        now,
    ))
    .unwrap();
    desktop.dispatch(
        DesktopEvent::Player(PlayerEvent::PlaybackRestarted { generation }),
        now,
    );

    let first = import(action(
        &mut desktop,
        UiAction::Import(format!("PLmixed\n{PUBLIC_SPOTIFY_LINK}\nhttps://open.spotify.com/intl-th/playlist/{PUBLIC_SPOTIFY_ID}?si=shared")),
        now,
    ));
    let spotify = import(finish(
        &mut desktop,
        first.clone(),
        Ok(listing(first.2, vec![track(youtube('Y'), "New")])),
        now,
    ));
    assert_eq!(
        spotify.2,
        PlaylistId::SpotifyPublic(PUBLIC_SPOTIFY_ID.into())
    );
    assert_eq!(desktop.view().playlist_rows.len(), 3);
    assert!(!desktop.view().can_shuffle);
    for start in [UiAction::PlayInOrder, UiAction::Shuffle] {
        assert!(action(&mut desktop, start, now).is_empty());
    }
    finish(
        &mut desktop,
        spotify.clone(),
        Err("Network unavailable".into()),
        now,
    );
    assert!(!desktop.view().can_shuffle);
    assert!(desktop.view().playlist_rows[spotify.1].can_retry);
    action(&mut desktop, UiAction::TogglePlaylist(spotify.1), now);
    assert!(desktop.view().can_shuffle);
    action(&mut desktop, UiAction::TogglePlaylist(spotify.1), now);
    let retry = import(action(&mut desktop, UiAction::RetryImport(spotify.1), now));
    assert!(action(&mut desktop, UiAction::CancelImport(retry.1), now)
        .iter()
        .any(
            |effect| matches!(effect, DesktopEffect::CancelImport(attempt) if *attempt == retry.0)
        ));
    finish(
        &mut desktop,
        retry.clone(),
        Ok(listing(retry.2.clone(), vec![])),
        now,
    );
    assert!(matches!(
        desktop.view().playlist_rows[spotify.1].state,
        PlaylistState::Cancelled
    ));
    let success = import(action(&mut desktop, UiAction::RetryImport(spotify.1), now));
    finish(
        &mut desktop,
        success.clone(),
        Ok(listing(success.2, vec![])),
        now,
    );
    assert_eq!(desktop.view().playlist_rows[spotify.1].count, Some(0));
    assert!(desktop.view().can_shuffle);
    assert!(desktop.view().playing);
    assert_eq!(
        desktop.snapshot().unwrap().session_id,
        old_session.session_id
    );
}

#[test]
fn public_playlist_refresh_preserves_opening_selection_and_the_playing_session_on_failure() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("refresh.sqlite3");
    let mut store = Store::open(&db).unwrap();
    let playing = PlaylistId::YouTube("PLplaying".into());
    let playing_track = youtube('X');
    store
        .save_listing(&listing(
            playing.clone(),
            vec![track(playing_track.clone(), "Playing")],
        ))
        .unwrap();
    store
        .replace_session(&[playing], &[playing_track], 0)
        .unwrap();
    let mut desktop =
        with_public_spotify_fixture(Desktop::new(store, Recordings::default()).unwrap());
    let now = Instant::now();
    let attempt = fetching(&action(&mut desktop, UiAction::Resume, now), video('X'));
    let generation = loading(&fetched(
        &mut desktop,
        attempt,
        video('X'),
        Ok(stream()),
        now,
    ))
    .unwrap();
    desktop.dispatch(
        DesktopEvent::Player(PlayerEvent::PlaybackRestarted { generation }),
        now,
    );
    desktop.dispatch(
        DesktopEvent::SeekAccepted {
            generation,
            position_ms: 42_000,
        },
        now,
    );
    desktop.dispatch(
        DesktopEvent::Player(PlayerEvent::PlaybackRestarted { generation }),
        now,
    );
    assert!(desktop.view().playing);
    let playing = desktop.snapshot().unwrap().clone();

    let paste = |desktop: &mut Desktop| {
        import(action(
            desktop,
            UiAction::Import(PUBLIC_SPOTIFY_LINK.into()),
            now,
        ))
    };
    let original = paste(&mut desktop);
    let row = original.1;
    let id = original.2.clone();
    let ids: Vec<_> = (1..=148)
        .map(|position| TrackId::Spotify(format!("{position:022}")))
        .collect();
    let mut original_listing = listing(
        id.clone(),
        ids.iter()
            .enumerate()
            .map(|(index, id)| track(id.clone(), &format!("Original {}", index + 1)))
            .collect(),
    );
    original_listing.duplicates = 1;
    original_listing.unavailable = 2;
    finish(&mut desktop, original, Ok(original_listing), now);
    action(&mut desktop, UiAction::AddOpening(0), now);

    let refresh = paste(&mut desktop);
    desktop.dispatch(
        DesktopEvent::Progress {
            attempt: refresh.0,
            row,
            read: 100,
        },
        now,
    );
    finish(
        &mut desktop,
        refresh,
        Err("Could not read page two. Retry import.".into()),
        now,
    );
    assert!(desktop.view().playlist_rows[row].selected);
    assert_eq!(desktop.view().opening.len(), 1);
    assert!(!desktop.view().can_shuffle);
    let expect_original = || {
        let store = Store::open(&db).unwrap();
        let saved = store.playlist_history().unwrap();
        assert_eq!(saved[0].details, Some(("Test playlist".into(), 151)));
        assert_eq!(
            store
                .weighted_tracks(&[id.clone()])
                .unwrap()
                .into_iter()
                .map(|track| track.id)
                .collect::<Vec<_>>(),
            ids
        );
    };
    expect_original();

    let cancelled = import(action(&mut desktop, UiAction::RetryImport(row), now));
    assert!(
        matches!(action(&mut desktop, UiAction::CancelImport(row), now).as_slice(),
        [DesktopEffect::CancelImport(attempt)] if *attempt == cancelled.0)
    );
    let retried = import(action(&mut desktop, UiAction::RetryImport(row), now));
    finish(
        &mut desktop,
        cancelled,
        Ok(listing(id.clone(), Vec::new())),
        now,
    );
    assert!(matches!(
        desktop.view().playlist_rows[row].state,
        PlaylistState::Reading(_)
    ));
    expect_original();
    let mut replacement = listing(id.clone(), vec![track(ids[0].clone(), "Refreshed head")]);
    replacement.title = "Refreshed playlist".into();
    finish(&mut desktop, retried, Ok(replacement), now);
    assert!(desktop.view().playlist_rows[row].selected);
    assert_eq!(desktop.view().opening.len(), 1);
    assert!(desktop.view().can_shuffle);
    assert!(desktop.view().playing);
    assert_eq!(desktop.view().position_ms, 42_000);
    let current = desktop.snapshot().unwrap();
    assert_eq!(current.session_id, playing.session_id);
    assert_eq!(current.entries, playing.entries);
    assert_eq!(current.cursor, playing.cursor);
    assert_eq!(current.offset_ms, 42_000);
    let mut reopened = Desktop::new(Store::open(&db).unwrap(), Recordings::default()).unwrap();
    assert!(
        matches!(action(&mut reopened, UiAction::RecallLinks, now).as_slice(),
        [DesktopEffect::ShowSavedLinks(links)] if links.len() == 1 && links[0].id == id
            && links[0].details == Some(("Refreshed playlist".into(), 1)))
    );
}

#[test]
fn completed_public_playlist_is_saved_and_forgetting_the_link_keeps_the_catalog() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("spotify.sqlite3");
    let open = || Desktop::new(Store::open(&path).unwrap(), Recordings::default()).unwrap();
    let mut desktop = with_public_spotify_fixture(open());
    let now = Instant::now();
    let attempt = import(action(
        &mut desktop,
        UiAction::Import(PUBLIC_SPOTIFY_LINK.into()),
        now,
    ));
    let id = PlaylistId::SpotifyPublic(PUBLIC_SPOTIFY_ID.into());
    let song = track(TrackId::Spotify("01BBBBBBBBBBBBBBBBBBBB".into()), "Song");
    assert!(Store::open(&path)
        .unwrap()
        .playlist_history()
        .unwrap()
        .is_empty());
    finish(
        &mut desktop,
        attempt,
        Ok(listing(id.clone(), vec![song.clone()])),
        now,
    );
    assert!(desktop.view().can_shuffle);
    drop(desktop);

    let mut desktop = open();
    let links = action(&mut desktop, UiAction::RecallLinks, now);
    assert!(
        matches!(links.as_slice(), [DesktopEffect::ShowSavedLinks(links)] if links.len() == 1 && links[0].id == id)
    );
    let mut desktop = with_public_spotify_fixture(desktop);
    let recalled = import(action(
        &mut desktop,
        UiAction::Import(id.provider_link()),
        now,
    ));
    assert_eq!(recalled.2, id);
    action(&mut desktop, UiAction::ForgetLink(id.clone()), now);
    let store = Store::open(&path).unwrap();
    assert!(store.playlist_history().unwrap().is_empty());
    assert_eq!(store.weighted_tracks(&[id]).unwrap()[0].id, song.id);
}

#[test]
fn account_fixture_does_not_handle_pasted_public_spotify_links() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("spotify.sqlite3")).unwrap();
    let mut desktop = Desktop::new(
        store,
        Recordings::with_fixture_account("fixture-account".into()),
    )
    .unwrap();
    let effects = action(
        &mut desktop,
        UiAction::Import(PUBLIC_SPOTIFY_LINK.into()),
        Instant::now(),
    );
    assert!(effects.is_empty());
    assert!(matches!(&desktop.view().playlist_rows[1].state,
        PlaylistState::Failed(message) if message.contains("unavailable")
    ));
}

#[test]
fn shipping_app_declines_spotify_import_without_saving_it() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("import.sqlite3");
    let mut desktop = Desktop::new(Store::open(&path).unwrap(), Recordings::default()).unwrap();
    let effects = action(
        &mut desktop,
        UiAction::Import("https://open.spotify.com/playlist/01AAAAAAAAAAAAAAAAAAAA".into()),
        Instant::now(),
    );
    assert!(effects.is_empty());
    assert!(!desktop.view().can_shuffle);
    assert!(matches!(
        &desktop.view().playlist_rows[1].state,
        PlaylistState::Failed(message) if message.contains("Spotify")
            && message.contains("unavailable")
    ));
    assert!(!desktop.view().playlist_rows[1].can_retry);
    assert!(Store::open(&path)
        .unwrap()
        .playlist_history()
        .unwrap()
        .is_empty());
}

fn resolving(effects: Vec<DesktopEffect>, expected: VideoId) -> u64 {
    effects
        .into_iter()
        .find_map(|effect| match effect {
            DesktopEffect::Resolve {
                generation, video, ..
            } if video == expected => Some(generation),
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
    let attempt = fetching(&action(&mut desktop, UiAction::Resume, now), video('X'));
    let generation = loading(&fetched(
        &mut desktop,
        attempt,
        video('X'),
        Ok(stream()),
        now,
    ))
    .unwrap();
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
    assert!(view.status_error);
    assert_eq!(desktop.snapshot().unwrap().session_id, old.session_id);
    connection
        .execute_batch("DROP TRIGGER refuse_replacement;")
        .unwrap();
    let effects = action(&mut desktop, UiAction::Shuffle, now);
    assert_eq!(
        fetch_of(&effects).unwrap().1,
        [video('C'), video('A'), video('B')],
        "the new queue fetches its first entry and looks ahead"
    );
    let shuffled = fetching(&effects, video('C'));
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
    loading(&fetched(
        &mut desktop,
        shuffled,
        video('C'),
        Ok(stream()),
        now,
    ))
    .unwrap();
    // The job is working on A now, so Next waits for it instead of starting another extractor.
    let effects = desktop.dispatch(DesktopEvent::Media(MediaCommand::Next), now);
    assert!(fetch_of(&effects).is_none() && loading(&effects).is_none());
    assert_eq!(desktop.view().queue_cursor, Some(1));
    assert_eq!(desktop.view().title, "A");
}

fn loading(effects: &[DesktopEffect]) -> Option<u64> {
    effects.iter().find_map(|effect| match effect {
        DesktopEffect::Load { generation, .. } => Some(*generation),
        _ => None,
    })
}

fn fetch_of(effects: &[DesktopEffect]) -> Option<(u64, Vec<VideoId>)> {
    effects.iter().find_map(|effect| match effect {
        DesktopEffect::Fetch { attempt, videos } => Some((*attempt, videos.clone())),
        _ => None,
    })
}

/// The attempt of a fetch job that starts with the expected video.
fn fetching(effects: &[DesktopEffect], expected: VideoId) -> u64 {
    match fetch_of(effects) {
        Some((attempt, videos)) if videos.first() == Some(&expected) => attempt,
        other => panic!("expected a fetch starting with {expected:?}, got {other:?}"),
    }
}

fn fetched(
    desktop: &mut Desktop,
    attempt: u64,
    video: VideoId,
    result: Result<ResolvedStream, SourceError>,
    now: Instant,
) -> Vec<DesktopEffect> {
    desktop.dispatch(
        DesktopEvent::Fetched {
            attempt,
            video,
            result,
        },
        now,
    )
}

fn cancels_fetch(effects: &[DesktopEffect]) -> bool {
    effects
        .iter()
        .any(|effect| matches!(effect, DesktopEffect::CancelFetch))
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
    let effects = action(&mut desktop, UiAction::PlayQueueRow(0), now);
    assert_eq!(
        fetch_of(&effects).unwrap().1,
        [video('A'), video('B')],
        "one job fetches the clicked entry and the next one"
    );
    let attempt = fetching(&effects, video('A'));
    let a = loading(&fetched(
        &mut desktop,
        attempt,
        video('A'),
        Ok(stream()),
        now,
    ))
    .unwrap();
    let effects = desktop.dispatch(
        DesktopEvent::Player(PlayerEvent::PlaybackRestarted { generation: a }),
        now,
    );
    assert!(
        fetch_of(&effects).is_none(),
        "B is already in the running job"
    );
    let later = now + Duration::from_secs(1);
    desktop.dispatch(DesktopEvent::Media(MediaCommand::Pause), later);
    // A's link is cached, so clicking it again loads at once from the start.
    let effects = action(&mut desktop, UiAction::PlayQueueRow(0), later);
    assert!(fetch_of(&effects).is_none());
    let a2 = effects
        .iter()
        .find_map(|effect| match effect {
            DesktopEffect::Load {
                generation,
                offset_ms: 0,
                paused: false,
                ..
            } => Some(*generation),
            _ => None,
        })
        .expect("a load from the start");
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
    desktop.dispatch(
        DesktopEvent::Player(PlayerEvent::PlaybackRestarted { generation: a2 }),
        later,
    );
    let end = later + Duration::from_secs(6);
    let effects = action(&mut desktop, UiAction::PlayQueueRow(1), end);
    assert!(fetch_of(&effects).is_none() && loading(&effects).is_none());
    let effects = fetched(&mut desktop, attempt, video('B'), Ok(stream()), end);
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
    assert!(loading(&action(&mut desktop, UiAction::PlayQueueRow(0), end)).is_some());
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
            order
                .iter()
                .map(|t| Track {
                    artists: vec![],
                    ..track(t.clone(), "T")
                })
                .collect(),
        ))
        .unwrap();
    store.replace_session(&[id], &order, 0).unwrap();
    let now = Instant::now();
    let mut desktop = Desktop::new(store, Recordings::default()).unwrap();
    let attempt = fetching(&action(&mut desktop, UiAction::Resume, now), video('A'));
    let a = loading(&fetched(
        &mut desktop,
        attempt,
        video('A'),
        Ok(stream()),
        now,
    ))
    .unwrap();
    desktop.dispatch(
        DesktopEvent::Player(PlayerEvent::PlaybackRestarted { generation: a }),
        now,
    );

    // A ready link plays at once without starting yt-dlp again.
    fetched(
        &mut desktop,
        attempt,
        video('B'),
        Ok(ResolvedStream {
            artist: "Lead, Guest".into(),
            ..stream()
        }),
        now,
    );
    let effects = desktop.dispatch(DesktopEvent::Media(MediaCommand::Next), now);
    assert!(
        !resolves(&effects) && fetch_of(&effects).is_none(),
        "a ready link must not start yt-dlp again"
    );
    loading(&effects).expect("Next loads the prefetched stream at once");

    assert_eq!(desktop.view().artist, "Lead, Guest");

    // Next while the job is still fetching waits for it instead of a second extractor.
    let effects = desktop.dispatch(DesktopEvent::Media(MediaCommand::Next), now);
    assert!(!resolves(&effects) && fetch_of(&effects).is_none() && loading(&effects).is_none());
    assert!(desktop.view().artist.is_empty());
    let effects = fetched(&mut desktop, attempt, video('C'), Ok(stream()), now);
    loading(&effects).expect("the awaited job loads C");

    // A link older than an hour is fetched again instead of risking an expired URL,
    // and the running job is cancelled so only one extractor runs.
    let later = now + Duration::from_secs(61 * 60);
    let effects = desktop.dispatch(DesktopEvent::Media(MediaCommand::Back), later);
    assert!(cancels_fetch(&effects));
    fetching(&effects, video('B'));
}

#[test]
fn removed_videos_are_listed_and_skipped_without_waiting() {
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
    let attempt = fetching(&action(&mut desktop, UiAction::Resume, now), video('A'));
    let a = loading(&fetched(
        &mut desktop,
        attempt,
        video('A'),
        Ok(stream()),
        now,
    ))
    .unwrap();
    desktop.dispatch(
        DesktopEvent::Player(PlayerEvent::PlaybackRestarted { generation: a }),
        now,
    );

    // The look-ahead finds B removed: list it now, and Next skips straight to C.
    fetched(
        &mut desktop,
        attempt,
        video('B'),
        Err(SourceError::Removed("gone".into())),
        now,
    );
    let effects = desktop.dispatch(DesktopEvent::Media(MediaCommand::Next), now);
    assert!(fetch_of(&effects).is_none(), "C is in the running job");
    assert_eq!(desktop.view().queue_cursor, Some(2));
    loading(&fetched(
        &mut desktop,
        attempt,
        video('C'),
        Ok(stream()),
        now,
    ))
    .unwrap();

    // A removal found while loading also lists the track and moves on by itself.
    desktop.dispatch(DesktopEvent::Media(MediaCommand::Next), now);
    let effects = fetched(
        &mut desktop,
        attempt,
        video('D'),
        Err(SourceError::Removed("gone".into())),
        now,
    );
    // E is next in the same job, so the skip waits for it without a new extractor.
    assert!(fetch_of(&effects).is_none());
    assert_eq!(desktop.view().queue_cursor, Some(4));
    loading(&fetched(
        &mut desktop,
        attempt,
        video('E'),
        Ok(stream()),
        now,
    ))
    .unwrap();

    let listed = Store::open(&database)
        .unwrap()
        .unavailable_tracks()
        .unwrap();
    let mut titles: Vec<_> = listed.into_iter().map(|(_, title)| title).collect();
    titles.sort();
    assert_eq!(titles, ["B song", "D song"]);
    assert_eq!(desktop.view().unavailable.len(), 2);
}

/// An 11-character video ID for entry `index`.
fn numbered(index: usize) -> VideoId {
    VideoId(format!("v{index:010}"))
}

fn numbered_stream(index: usize) -> ResolvedStream {
    ResolvedStream {
        url: format!("https://example.test/{index}"),
        ..stream()
    }
}

fn loaded_url(effects: &[DesktopEffect]) -> Option<String> {
    effects.iter().find_map(|effect| match effect {
        DesktopEffect::Load { stream, .. } => Some(stream.url.clone()),
        _ => None,
    })
}

/// A saved queue of `count` YouTube entries in index order.
fn numbered_queue(count: usize) -> (tempfile::TempDir, Desktop) {
    let directory = tempfile::tempdir().unwrap();
    let mut store = Store::open(&directory.path().join("cache.sqlite3")).unwrap();
    let id = PlaylistId::YouTube("PLcache".into());
    let order: Vec<_> = (0..count)
        .map(|index| TrackId::YouTube(numbered(index)))
        .collect();
    store
        .save_listing(&listing(
            id.clone(),
            order.iter().map(|t| track(t.clone(), "T")).collect(),
        ))
        .unwrap();
    store.replace_session(&[id], &order, 0).unwrap();
    (
        directory,
        Desktop::new(store, Recordings::default()).unwrap(),
    )
}

/// Resume, then deliver entries 0 to 6 from the first job, with `entry_two` as an optional failure for entry 2, and finish it.
fn resume_with_cache(
    desktop: &mut Desktop,
    now: Instant,
    entry_two: Result<(), SourceError>,
) -> u64 {
    let attempt = fetching(&action(desktop, UiAction::Resume, now), numbered(0));
    let generation = loading(&fetched(
        desktop,
        attempt,
        numbered(0),
        Ok(numbered_stream(0)),
        now,
    ))
    .unwrap();
    for index in 1..7 {
        let result = match (index, &entry_two) {
            (2, Err(error)) => Err(error.clone()),
            _ => Ok(numbered_stream(index)),
        };
        assert!(fetched(desktop, attempt, numbered(index), result, now).is_empty());
    }
    assert!(
        desktop
            .dispatch(DesktopEvent::FetchDone { attempt }, now)
            .is_empty(),
        "nothing left to fetch, or a failed job is not retried in a loop"
    );
    generation
}

#[test]
fn status_tells_errors_from_information_until_dismissed() {
    let (_directory, mut desktop) = numbered_queue(3);
    let now = Instant::now();
    action(&mut desktop, UiAction::RecallLinks, now);
    let none_saved = "No saved playlist links yet.".to_string();
    assert_eq!(status(&desktop), (none_saved.clone(), false));
    // The text changed after the window sent this.
    action(&mut desktop, UiAction::DismissStatus("older".into()), now);
    assert_eq!(status(&desktop), (none_saved.clone(), false));
    action(&mut desktop, UiAction::DismissStatus(none_saved), now);
    assert_eq!(status(&desktop), (String::new(), false));

    // Playback skips a removed video by itself, but waits for the user without a network.
    let attempt = fetching(&action(&mut desktop, UiAction::Resume, now), numbered(0));
    let removed = Err(SourceError::Removed("gone".into()));
    fetched(&mut desktop, attempt, numbered(0), removed, now);
    let (text, error) = status(&desktop);
    assert!(text.contains("gone") && !error, "{text}");
    let offline = Err(SourceError::Network("offline".into()));
    fetched(&mut desktop, attempt, numbered(1), offline, now);
    let (text, error) = status(&desktop);
    assert!(text.contains("offline") && error, "{text}");
    assert!(desktop.view().can_retry_playback);
    action(&mut desktop, UiAction::RetryPlayback, now);
    // Nobody dismissed the earlier information.
    assert_status(&desktop, "gone", false);
}

/// The status text and whether it is an error.
fn status(desktop: &Desktop) -> (String, bool) {
    let view = desktop.view();
    (view.status, view.status_error)
}

fn assert_status(desktop: &Desktop, text: &str, error: bool) {
    let shown = status(desktop);
    assert!(shown.0.contains(text) && shown.1 == error, "{shown:?}");
}

fn dismiss(desktop: &mut Desktop, now: Instant) {
    let (text, _) = status(desktop);
    action(desktop, UiAction::DismissStatus(text), now);
}

/// Makes the store refuse `change`, such as "INSERT ON favourites", until the trigger is dropped.
fn refuse(directory: &tempfile::TempDir, change: &str, reason: &str) -> rusqlite::Connection {
    let db = rusqlite::Connection::open(directory.path().join("cache.sqlite3")).unwrap();
    db.execute_batch(&format!(
        "CREATE TRIGGER refuse BEFORE {change} BEGIN SELECT RAISE(ABORT, '{reason}'); END;"
    ))
    .unwrap();
    db
}

fn offline(desktop: &mut Desktop, attempt: u64, index: usize, now: Instant) {
    let result = Err(SourceError::Network("offline".into()));
    fetched(desktop, attempt, numbered(index), result, now);
    assert!(desktop.view().can_retry_playback);
}

#[test]
fn information_waits_behind_every_undismissed_error() {
    let (directory, mut desktop) = numbered_queue(4);
    let now = Instant::now();
    let attempt = fetching(&action(&mut desktop, UiAction::Resume, now), numbered(0));
    let db = refuse(&directory, "INSERT ON favourites", "favourite fixture");
    action(&mut desktop, UiAction::ToggleFavourite, now);
    assert_status(&desktop, "favourite fixture", true);
    db.execute_batch("DROP TRIGGER refuse").unwrap();

    // One event brings both an error and the information that playback moved on.
    refuse(&directory, "INSERT ON unavailable_tracks", "list fixture");
    let removed = Err(SourceError::Removed("gone".into()));
    fetched(&mut desktop, attempt, numbered(0), removed, now);
    assert_status(&desktop, "list fixture", true);
    dismiss(&mut desktop, now);
    assert_status(&desktop, "favourite fixture", true);
    dismiss(&mut desktop, now);
    assert_status(&desktop, "gone", false);
    dismiss(&mut desktop, now);
    assert_eq!(status(&desktop), (String::new(), false));
}

#[test]
fn playback_error_stays_while_waiting_and_goes_when_playback_moves_on() {
    let now = Instant::now();
    for command in [
        DesktopEvent::Action(UiAction::Next),
        DesktopEvent::Media(MediaCommand::Next),
    ] {
        let (directory, mut desktop) = numbered_queue(4);
        let attempt = fetching(&action(&mut desktop, UiAction::Resume, now), numbered(0));
        refuse(&directory, "INSERT ON favourites", "favourite fixture");
        action(&mut desktop, UiAction::ToggleFavourite, now);
        offline(&mut desktop, attempt, 0, now);
        // Retry playback belongs to this text, and no other message may take its place.
        assert_status(&desktop, "offline", true);
        action(&mut desktop, UiAction::RecallLinks, now);
        dismiss(&mut desktop, now);
        assert_status(&desktop, "offline", true);

        desktop.dispatch(command, now);
        assert!(!desktop.view().can_retry_playback);
        assert_status(&desktop, "favourite fixture", true);
        dismiss(&mut desktop, now);
        assert_status(&desktop, "No saved playlist links yet.", false);
    }
}

#[test]
fn save_error_goes_when_a_checkpoint_succeeds() {
    let (directory, mut desktop) = numbered_queue(4);
    let now = Instant::now();
    action(&mut desktop, UiAction::Resume, now);
    let db = refuse(&directory, "UPDATE ON sessions", "disk fixture");
    next(&mut desktop, now);
    assert_status(&desktop, "disk fixture", true);
    db.execute_batch("DROP TRIGGER refuse").unwrap();
    desktop.dispatch(DesktopEvent::Timer, now + Duration::from_secs(5));
    assert!(!desktop.view().can_retry_playback);
    assert_eq!(status(&desktop), (String::new(), false));
}

#[test]
fn retry_of_a_save_keeps_the_playback_error() {
    let (directory, mut desktop) = numbered_queue(4);
    let now = Instant::now();
    let attempt = fetching(&action(&mut desktop, UiAction::Resume, now), numbered(0));
    let db = refuse(&directory, "UPDATE ON sessions", "disk fixture");
    offline(&mut desktop, attempt, 0, now);
    assert_status(&desktop, "disk fixture", true);
    db.execute_batch("DROP TRIGGER refuse").unwrap();
    action(&mut desktop, UiAction::RetryPlayback, now);
    assert!(desktop.view().can_retry_playback);
    assert_status(&desktop, "offline", true);
    action(&mut desktop, UiAction::RetryPlayback, now);
    assert_eq!(status(&desktop), (String::new(), false));
}

#[test]
fn invalid_queue_position_is_an_error_until_a_queue_starts() {
    let (directory, mut desktop) = numbered_queue(4);
    let now = Instant::now();
    let db = rusqlite::Connection::open(directory.path().join("cache.sqlite3")).unwrap();
    db.execute_batch("UPDATE sessions SET cursor = 99").unwrap();
    action(&mut desktop, UiAction::Resume, now);
    assert_status(&desktop, "Invalid saved queue position", true);
    db.execute_batch("UPDATE sessions SET cursor = 0").unwrap();
    action(&mut desktop, UiAction::Resume, now);
    assert_eq!(status(&desktop), (String::new(), false));
}

#[test]
fn single_track_loops_on_eof_and_both_next_controls_using_the_cached_stream() {
    let (_directory, mut desktop) = numbered_queue(1);
    let now = Instant::now();
    let job = fetching(&action(&mut desktop, UiAction::Resume, now), numbered(0));
    let generation = loading(&fetched(&mut desktop, job, numbered(0), Ok(stream()), now)).unwrap();
    for event in [
        DesktopEvent::Player(PlayerEvent::Eof { generation }),
        DesktopEvent::Media(MediaCommand::Next),
        DesktopEvent::Action(UiAction::Next),
    ] {
        let effects = desktop.dispatch(event, now);
        assert!(loading(&effects).is_some());
        assert!(fetch_of(&effects).is_none());
        assert!(desktop.view().can_next);
        assert!(!desktop.view().can_replay);
    }
    assert_eq!(status(&desktop), (String::new(), false));
}

fn next(desktop: &mut Desktop, now: Instant) -> Vec<DesktopEffect> {
    desktop.dispatch(DesktopEvent::Media(MediaCommand::Next), now)
}

#[test]
fn cold_load_fetches_wanted_video_first_then_lookahead() {
    let (_directory, mut desktop) = numbered_queue(8);
    let effects = action(&mut desktop, UiAction::Resume, Instant::now());
    assert!(!resolves(&effects));
    assert_eq!(
        fetch_of(&effects).unwrap().1,
        (0..7).map(numbered).collect::<Vec<_>>()
    );
}

#[test]
fn cold_resume_puts_the_requested_track_then_missing_playlist_starters_before_lookahead() {
    let (_directory, mut desktop) = numbered_queue(12);
    let now = Instant::now();
    let request = import(action(
        &mut desktop,
        UiAction::Import("PLchoices".into()),
        now,
    ));
    let songs = listing(
        request.2.clone(),
        ('A'..='D').map(|c| track(youtube(c), "Choice")).collect(),
    );
    finish(&mut desktop, request, Ok(songs), now);
    action(&mut desktop, UiAction::AddOpening(3), now);
    let (_, starters) =
        fetch_of(&desktop.dispatch(DesktopEvent::PrepareFirstShuffle, now)).unwrap();
    let effects = action(&mut desktop, UiAction::Resume, now);
    assert!(cancels_fetch(&effects));
    let (attempt, ids) = fetch_of(&effects).unwrap();
    let expected: Vec<_> = [numbered(0)]
        .into_iter()
        .chain(starters.clone())
        .chain((1..7).map(numbered))
        .collect();
    assert_eq!(ids, expected);

    // Replace the first Opening during the active request. Its stream still starts first.
    let replacement = ('A'..='D')
        .enumerate()
        .find(|(_, c)| !starters.contains(&video(*c)))
        .unwrap();
    action(&mut desktop, UiAction::AddOpening(replacement.0), now);
    action(&mut desktop, UiAction::MoveOpeningUp(1), now);
    assert!(desktop
        .dispatch(DesktopEvent::PrepareFirstShuffle, now)
        .is_empty());
    assert!(loading(&fetched(
        &mut desktop,
        attempt,
        numbered(0),
        Ok(numbered_stream(0)),
        now
    ))
    .is_some());
    let effects = desktop.dispatch(DesktopEvent::PrepareFirstShuffle, now);
    assert!(cancels_fetch(&effects));
    assert_eq!(fetch_of(&effects).unwrap().1[0], video(replacement.1));
}

#[test]
fn burst_hits_cache_then_waits_on_running_job() {
    let (_directory, mut desktop) = numbered_queue(16);
    let now = Instant::now();
    resume_with_cache(&mut desktop, now, Ok(()));
    let _pending_import = import(action(
        &mut desktop,
        UiAction::Import("PLpending".into()),
        now,
    ));
    assert!(!desktop.view().can_shuffle);
    for index in 1..7 {
        let effects = next(&mut desktop, now);
        assert_eq!(loaded_url(&effects), Some(numbered_stream(index).url));
        assert!(fetch_of(&effects).is_none());
    }
    let effects = next(&mut desktop, now);
    assert!(loading(&effects).is_none());
    let attempt = fetching(&effects, numbered(7));
    assert_eq!(
        fetch_of(&effects).unwrap().1,
        (7..14).map(numbered).collect::<Vec<_>>()
    );
    let effects = fetched(
        &mut desktop,
        attempt,
        numbered(7),
        Ok(numbered_stream(7)),
        now,
    );
    assert_eq!(loaded_url(&effects), Some(numbered_stream(7).url));
    // The next press wants the video the extractor is working on, so it waits instead of restarting.
    let effects = next(&mut desktop, now);
    assert!(fetch_of(&effects).is_none() && loading(&effects).is_none());
    assert!(!cancels_fetch(&effects));
    let effects = fetched(
        &mut desktop,
        attempt,
        numbered(8),
        Ok(numbered_stream(8)),
        now,
    );
    assert_eq!(loaded_url(&effects), Some(numbered_stream(8).url));
}

#[test]
fn burst_past_in_flight_restarts_with_wanted_first() {
    let (_directory, mut desktop) = numbered_queue(20);
    let now = Instant::now();
    let attempt = fetching(&action(&mut desktop, UiAction::Resume, now), numbered(0));
    for index in 0..4 {
        fetched(
            &mut desktop,
            attempt,
            numbered(index),
            Ok(numbered_stream(index)),
            now,
        );
    }
    // The job is still working on v4, with v5 and v6 behind it.
    for _ in 1..4 {
        loading(&next(&mut desktop, now)).unwrap();
    }
    let effects = next(&mut desktop, now);
    assert!(fetch_of(&effects).is_none(), "v4 is in flight, so wait");
    let effects = next(&mut desktop, now);
    let cancel = effects
        .iter()
        .position(|effect| matches!(effect, DesktopEffect::CancelFetch))
        .expect("the job is cancelled");
    let fetch = effects
        .iter()
        .position(|effect| matches!(effect, DesktopEffect::Fetch { .. }))
        .expect("a new job");
    assert!(cancel < fetch);
    assert_eq!(
        fetch_of(&effects).unwrap().1,
        (5..12).map(numbered).collect::<Vec<_>>()
    );
}

#[test]
fn retired_attempt_cannot_replace_the_current_link() {
    let (_directory, mut desktop) = numbered_queue(20);
    let now = Instant::now();
    let first = fetching(&action(&mut desktop, UiAction::Resume, now), numbered(0));
    fetching(
        &action(&mut desktop, UiAction::PlayQueueRow(10), now),
        numbered(10),
    );
    let effects = action(&mut desktop, UiAction::PlayQueueRow(0), now);
    let current = fetching(&effects, numbered(0));
    assert_ne!(first, current);
    // Only the current attempt can satisfy this wait, including after a URL was rejected.
    let effects = fetched(
        &mut desktop,
        first,
        numbered(0),
        Ok(numbered_stream(0)),
        now,
    );
    assert!(loading(&effects).is_none());
    assert_eq!(
        loaded_url(&fetched(
            &mut desktop,
            current,
            numbered(0),
            Ok(numbered_stream(0)),
            now
        )),
        Some(numbered_stream(0).url)
    );
    fetched(
        &mut desktop,
        first,
        numbered(0),
        Ok(numbered_stream(99)),
        now,
    );
    // A stale failure does not end a wait that the current job can still answer.
    let effects = action(&mut desktop, UiAction::PlayQueueRow(15), now);
    let latest = fetching(&effects, numbered(15));
    assert!(fetched(
        &mut desktop,
        current,
        numbered(15),
        Err(SourceError::Network("old".into())),
        now
    )
    .is_empty());
    let effects = fetched(
        &mut desktop,
        latest,
        numbered(15),
        Ok(numbered_stream(15)),
        now,
    );
    assert_eq!(loaded_url(&effects), Some(numbered_stream(15).url));
    assert_eq!(
        loaded_url(&action(&mut desktop, UiAction::PlayQueueRow(0), now)),
        Some(numbered_stream(0).url)
    );
}

#[test]
fn old_generation_failure_keeps_current_link() {
    use yourandy::session::Failure;
    let (_directory, mut desktop) = numbered_queue(10);
    let now = Instant::now();
    let attempt = fetching(&action(&mut desktop, UiAction::Resume, now), numbered(0));
    let old = loading(&fetched(
        &mut desktop,
        attempt,
        numbered(0),
        Ok(numbered_stream(0)),
        now,
    ))
    .unwrap();
    for index in 1..7 {
        fetched(
            &mut desktop,
            attempt,
            numbered(index),
            Ok(numbered_stream(index)),
            now,
        );
    }
    loading(&next(&mut desktop, now)).unwrap();
    // A late refusal for the previous track must not drop the playing track's link.
    desktop.dispatch(
        DesktopEvent::PlaybackFailure {
            generation: old,
            cause: Failure::Expired("late".into()),
        },
        now,
    );
    loading(&next(&mut desktop, now)).unwrap();
    let effects = desktop.dispatch(DesktopEvent::Media(MediaCommand::Back), now);
    assert!(fetch_of(&effects).is_none());
    assert_eq!(loaded_url(&effects), Some(numbered_stream(1).url));
}

#[test]
fn back_after_next_reuses_cached_link() {
    let (_directory, mut desktop) = numbered_queue(8);
    let now = Instant::now();
    resume_with_cache(&mut desktop, now, Ok(()));
    loading(&next(&mut desktop, now)).unwrap();
    let effects = desktop.dispatch(DesktopEvent::Media(MediaCommand::Back), now);
    assert!(fetch_of(&effects).is_none() && !resolves(&effects));
    assert_eq!(loaded_url(&effects), Some(numbered_stream(0).url));
}

#[test]
fn burst_skips_cached_removed_entry_without_new_job() {
    let (_directory, mut desktop) = numbered_queue(8);
    let now = Instant::now();
    resume_with_cache(&mut desktop, now, Err(SourceError::Removed("gone".into())));
    assert_eq!(desktop.view().unavailable.len(), 1);
    loading(&next(&mut desktop, now)).unwrap();
    let effects = next(&mut desktop, now);
    assert!(fetch_of(&effects).is_none());
    assert_eq!(loaded_url(&effects), Some(numbered_stream(3).url));
    assert_eq!(desktop.view().queue_cursor, Some(3));
    assert_eq!(desktop.view().unavailable.len(), 1);
}

#[test]
fn dismissed_unavailable_is_checked_again_and_can_return() {
    let (_directory, mut desktop) = numbered_queue(8);
    let now = Instant::now();
    resume_with_cache(&mut desktop, now, Err(SourceError::Removed("gone".into())));
    let id = TrackId::YouTube(numbered(2));
    assert_eq!(&*desktop.view().unavailable_keys, &[id.clone()]);
    action(&mut desktop, UiAction::DismissUnavailable(id.clone()), now);
    assert!(desktop.view().unavailable.is_empty());
    loading(&next(&mut desktop, now)).unwrap();
    let attempt = fetching(&next(&mut desktop, now), numbered(2));
    fetched(
        &mut desktop,
        attempt,
        numbered(2),
        Err(SourceError::Removed("gone".into())),
        now,
    );
    assert_eq!(&*desktop.view().unavailable_keys, &[id]);
    assert_eq!(desktop.snapshot().unwrap().entries.len(), 8);
}

#[test]
fn incomplete_batch_results_are_not_cached() {
    let (_directory, mut desktop) = numbered_queue(8);
    let now = Instant::now();
    resume_with_cache(
        &mut desktop,
        now,
        Err(SourceError::Incomplete("no line".into())),
    );
    loading(&next(&mut desktop, now)).unwrap();
    let effects = next(&mut desktop, now);
    assert!(loading(&effects).is_none());
    fetching(&effects, numbered(2));
}

#[test]
fn cache_evicts_least_recent_past_capacity() {
    let (_directory, mut desktop) = numbered_queue(15);
    let now = Instant::now();
    let mut effects = action(&mut desktop, UiAction::Resume, now);
    for start in [0, 7, 14] {
        let (attempt, videos) = fetch_of(&effects).unwrap();
        for (index, video) in (start..).zip(videos) {
            fetched(
                &mut desktop,
                attempt,
                video,
                Ok(numbered_stream(index)),
                now,
            );
        }
        desktop.dispatch(DesktopEvent::FetchDone { attempt }, now);
        if start != 14 {
            effects = action(&mut desktop, UiAction::PlayQueueRow(start + 7), now);
        }
    }
    for index in 1..15 {
        let effects = action(&mut desktop, UiAction::PlayQueueRow(index), now);
        assert_eq!(loaded_url(&effects), Some(numbered_stream(index).url));
    }
    fetching(
        &action(&mut desktop, UiAction::PlayQueueRow(0), now),
        numbered(0),
    );
}

#[test]
fn playlist_starters_survive_cache_churn_as_playback_moves() {
    let (_directory, mut desktop) = numbered_queue(21);
    let now = Instant::now();
    resume_with_cache(&mut desktop, now, Ok(()));
    let request = import(action(
        &mut desktop,
        UiAction::Import("PLchoices".into()),
        now,
    ));
    let songs = listing(
        request.2.clone(),
        ('A'..='D').map(|c| track(youtube(c), "Choice")).collect(),
    );
    finish(&mut desktop, request, Ok(songs), now);
    action(&mut desktop, UiAction::AddOpening(3), now);
    let (attempt, choices) =
        fetch_of(&desktop.dispatch(DesktopEvent::PrepareFirstShuffle, now)).unwrap();
    assert_eq!(&choices[..2], &[video('D'), video('A')]);
    for choice in &choices {
        fetched(&mut desktop, attempt, choice.clone(), Ok(stream()), now);
    }
    desktop.dispatch(DesktopEvent::FetchDone { attempt }, now);
    for cursor in [7, 14] {
        let effects = action(&mut desktop, UiAction::PlayQueueRow(cursor), now);
        let (attempt, queue) = fetch_of(&effects).unwrap();
        for (index, id) in (cursor..).zip(queue) {
            fetched(&mut desktop, attempt, id, Ok(numbered_stream(index)), now);
        }
        assert!(desktop
            .dispatch(DesktopEvent::FetchDone { attempt }, now)
            .is_empty());
    }
    assert!(loading(&action(&mut desktop, UiAction::PlayInOrder, now)).is_some());
    assert!(loading(&action(&mut desktop, UiAction::Shuffle, now)).is_some());
}

#[test]
fn row_click_far_ahead_fetches_row_then_lookahead() {
    let (_directory, mut desktop) = numbered_queue(60);
    let now = Instant::now();
    fetching(&action(&mut desktop, UiAction::Resume, now), numbered(0));
    let effects = action(&mut desktop, UiAction::PlayQueueRow(50), now);
    assert!(cancels_fetch(&effects));
    assert_eq!(
        fetch_of(&effects).unwrap().1,
        (50..57).map(numbered).collect::<Vec<_>>()
    );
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

    fetching(&action(&mut desktop, UiAction::Shuffle, now), video('C'));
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
    // B is queued behind C in the shuffle's job, so the click restarts the job with B first.
    let effects = action(&mut desktop, UiAction::PlayQueueRow(0), now);
    assert!(cancels_fetch(&effects) && !resolves(&effects));
    fetching(&effects, video('B'));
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
    let playlist = import(desktop.dispatch(
        DesktopEvent::ImportAccountFixture(PUBLIC_SPOTIFY_ID.into()),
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
    assert_eq!(desktop.view().artist, "Artist");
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
        UiAction::ConfirmRecording(b.clone(), false, video('B')),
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
    assert_eq!(
        fetch_of(&action(&mut desktop, UiAction::Back, next))
            .unwrap()
            .1,
        [video('B')]
    );
    assert_eq!(desktop.snapshot().unwrap().entries[1].id, b);
}

fn search(effects: Vec<DesktopEffect>, expected: &TrackId) -> u64 {
    let searches = effects
        .into_iter()
        .filter_map(|effect| match effect {
            DesktopEffect::Search {
                generation, track, ..
            } => Some((generation, track.id)),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(searches.len(), 1);
    assert_eq!(&searches[0].1, expected);
    searches[0].0
}

#[test]
#[ignore = "requires YOURANDY_LIBMPV_DIR with a compatible x64 libmpv-2.dll"]
fn native_loading_failure_retries_with_a_delay_at_the_saved_offset() {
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
        while served < 3 && Instant::now() < deadline {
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

    let mut fetch = fetching(
        &action(&mut desktop, UiAction::Resume, Instant::now()),
        video('A'),
    );
    for attempt in 0..3 {
        let effects = fetched(
            &mut desktop,
            fetch,
            video('A'),
            Ok(ResolvedStream {
                url: url.clone(),
                ..stream()
            }),
            Instant::now(),
        );
        let generation = loading(&effects).unwrap();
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
        let now = Instant::now();
        let effects = desktop.dispatch(DesktopEvent::Player(failure), now);
        if attempt == 0 {
            // The refused link is dropped from the cache and fetched again.
            fetch = fetching(&effects, video('A'));
        } else if attempt == 1 {
            assert!(!desktop.view().can_retry_playback);
            fetch = fetching(
                &desktop.dispatch(DesktopEvent::Timer, now + Duration::from_secs(2)),
                video('A'),
            );
        } else {
            assert!(
                matches!(effects.as_slice(), [DesktopEffect::Cancel(active)] if *active == generation)
            );
            assert!(desktop.view().can_retry_playback);
        }
    }
    assert_eq!(desktop.snapshot().unwrap().cursor, 0);
    assert_eq!(desktop.snapshot().unwrap().entries[0].heard_ms, 4_999);
    assert_eq!(server.join().unwrap(), 3);
}

/// A two-track session whose first track has loaded; returns the fetch job's attempt and the load's generation.
fn loaded_pair(directory: &std::path::Path, now: Instant) -> (Desktop, u64, u64) {
    let mut store = Store::open(&directory.join("progress.sqlite3")).unwrap();
    let id = PlaylistId::YouTube("PLprogress".into());
    let tracks = [youtube('A'), youtube('B')];
    store
        .save_listing(&listing(
            id.clone(),
            vec![track(tracks[0].clone(), "A"), track(tracks[1].clone(), "B")],
        ))
        .unwrap();
    store.replace_session(&[id], &tracks, 0).unwrap();
    let mut desktop = Desktop::new(store, Recordings::default()).unwrap();
    let attempt = fetching(&action(&mut desktop, UiAction::Resume, now), video('A'));
    let generation = loading(&fetched(
        &mut desktop,
        attempt,
        video('A'),
        Ok(stream()),
        now,
    ))
    .unwrap();
    (desktop, attempt, generation)
}

fn progress(desktop: &mut Desktop, generation: u64, position_ms: u64, now: Instant) {
    desktop.dispatch(
        DesktopEvent::Player(PlayerEvent::Progress {
            generation,
            position_ms,
        }),
        now,
    );
}

#[test]
fn play_button_uses_preparation_steps_then_current_buffer_only() {
    let dir = tempfile::tempdir().unwrap();
    let now = Instant::now();
    let (mut desktop, _, generation) = loaded_pair(dir.path(), now);
    assert_eq!(desktop.view().loading_percent, 75);
    desktop.dispatch(DesktopEvent::Player(PlayerEvent::Ready { generation }), now);
    assert_eq!(desktop.view().loading_percent, 90);
    desktop.dispatch(
        DesktopEvent::Player(PlayerEvent::Buffering {
            generation,
            buffering: true,
        }),
        now,
    );
    desktop.take_dirty();
    desktop.dispatch(
        DesktopEvent::Player(PlayerEvent::CachePercent {
            generation,
            percent: 42,
        }),
        now,
    );
    assert!(desktop.take_dirty());
    assert_eq!(desktop.view().loading_percent, 42);
    desktop.dispatch(
        DesktopEvent::Player(PlayerEvent::CachePercent {
            generation: generation + 1,
            percent: 88,
        }),
        now,
    );
    assert_eq!(desktop.view().loading_percent, 42);
    assert!(!desktop.take_dirty());
    desktop.dispatch(
        DesktopEvent::Player(PlayerEvent::Buffering {
            generation,
            buffering: false,
        }),
        now,
    );
    desktop.dispatch(
        DesktopEvent::Player(PlayerEvent::PlaybackRestarted { generation }),
        now,
    );
    assert!(!desktop.view().loading);
    next(&mut desktop, now);
    assert_eq!(desktop.view().loading_percent, 50);
}

#[test]
fn progress_does_not_mark_view_dirty_without_second_change() {
    let directory = tempfile::tempdir().unwrap();
    let now = Instant::now();
    let (mut desktop, _, generation) = loaded_pair(directory.path(), now);
    desktop.take_dirty();
    desktop.take_progress();
    progress(&mut desktop, generation, 1_100, now);
    progress(&mut desktop, generation, 1_900, now);
    assert_eq!(desktop.take_progress(), Some((1_900, None)));
    assert_eq!(desktop.take_progress(), None);
    progress(&mut desktop, generation, 1_950, now);
    assert_eq!(desktop.take_progress(), None);
    desktop.dispatch(
        DesktopEvent::Player(PlayerEvent::Duration {
            generation,
            duration_ms: Some(180_000),
        }),
        now,
    );
    assert_eq!(desktop.take_progress(), Some((1_950, Some(180_000))));
    progress(&mut desktop, generation, 2_000, now);
    assert_eq!(desktop.take_progress(), Some((2_000, Some(180_000))));
    assert!(!desktop.take_dirty(), "progress never needs a full render");
}

#[test]
fn progress_that_counts_a_listen_asks_for_one_full_render() {
    let directory = tempfile::tempdir().unwrap();
    let now = Instant::now();
    let (mut desktop, _, generation) = loaded_pair(directory.path(), now);
    desktop.dispatch(
        DesktopEvent::Player(PlayerEvent::PlaybackRestarted { generation }),
        now,
    );
    desktop.take_dirty();
    let mut at = |ms| {
        let now = now + Duration::from_millis(ms);
        progress(&mut desktop, generation, ms, now);
        (
            desktop.take_dirty(),
            (desktop.view().queue_row)(0).unwrap().listens,
        )
    };
    assert_eq!(at(4_900), (false, Some(0)));
    assert_eq!(at(5_100), (true, Some(1)));
    assert_eq!(at(6_000), (false, Some(1)));
    // The next regular checkpoint changes no row.
    assert_eq!(at(10_500), (false, Some(1)));
}

#[test]
fn a_checkpoint_by_timer_asks_for_no_render() {
    let directory = tempfile::tempdir().unwrap();
    let now = Instant::now();
    let (mut desktop, _, generation) = loaded_pair(directory.path(), now);
    desktop.dispatch(
        DesktopEvent::Player(PlayerEvent::PlaybackRestarted { generation }),
        now,
    );
    desktop.take_dirty();
    desktop.dispatch(DesktopEvent::Timer, now + Duration::from_secs(5));
    assert!(desktop.take_dirty(), "the listen counts");
    desktop.dispatch(DesktopEvent::Timer, now + Duration::from_secs(10));
    assert!(!desktop.take_dirty());
}

#[test]
fn closing_the_window_ends_its_searches() {
    let (_directory, mut desktop) = numbered_queue(4);
    let now = Instant::now();
    action(&mut desktop, UiAction::Resume, now);
    let rows = (desktop.view().tracks.len(), desktop.view().queue.len());
    action(&mut desktop, UiAction::SearchTracks("no such".into()), now);
    action(&mut desktop, UiAction::SearchQueue("no such".into()), now);
    assert_eq!(desktop.view().queue.len(), 0);
    // A new window opens with empty search fields.
    action(&mut desktop, UiAction::Close, now);
    let view = desktop.view();
    assert_eq!((view.tracks.len(), view.queue.len()), rows);
}

#[test]
fn progress_resets_on_track_change() {
    let directory = tempfile::tempdir().unwrap();
    let now = Instant::now();
    let (mut desktop, attempt, generation) = loaded_pair(directory.path(), now);
    progress(&mut desktop, generation, 5_000, now);
    desktop.dispatch(
        DesktopEvent::Player(PlayerEvent::Duration {
            generation,
            duration_ms: Some(180_000),
        }),
        now,
    );
    let view = desktop.view();
    assert_eq!((view.position_ms, view.duration_ms), (5_000, Some(180_000)));
    desktop.dispatch(DesktopEvent::Media(MediaCommand::Next), now);
    let next = loading(&fetched(
        &mut desktop,
        attempt,
        video('B'),
        Ok(stream()),
        now,
    ))
    .unwrap();
    assert_ne!(next, generation);
    let view = desktop.view();
    assert_eq!((view.position_ms, view.duration_ms), (0, None));
    // A late event of the previous track is ignored.
    progress(&mut desktop, generation, 9_000, now);
    assert_eq!(desktop.view().position_ms, 0);
}

#[test]
fn seek_targets_only_the_current_seekable_track_with_a_known_length() {
    let directory = tempfile::tempdir().unwrap();
    let now = Instant::now();
    let (mut desktop, _, generation) = loaded_pair(directory.path(), now);
    let seek = |generation| UiAction::Seek {
        generation,
        position_ms: 100_000,
    };
    desktop.dispatch(
        DesktopEvent::Player(PlayerEvent::Seekable {
            generation,
            seekable: true,
        }),
        now,
    );
    assert_eq!(desktop.view().seek_generation, None);
    assert!(action(&mut desktop, seek(generation), now).is_empty());

    desktop.dispatch(
        DesktopEvent::Player(PlayerEvent::Duration {
            generation,
            duration_ms: Some(90_000),
        }),
        now,
    );
    assert_eq!(desktop.view().seek_generation, Some(generation));
    assert!(action(&mut desktop, seek(generation + 1), now).is_empty());
    assert!(
        matches!(action(&mut desktop, seek(generation), now).as_slice(),
        [DesktopEffect::Seek { generation: active, position_ms: 90_000 }] if *active == generation)
    );

    desktop.dispatch(
        DesktopEvent::Player(PlayerEvent::Seekable {
            generation,
            seekable: false,
        }),
        now,
    );
    assert_eq!(desktop.view().seek_generation, None);
    assert!(action(&mut desktop, seek(generation), now).is_empty());
}

#[test]
fn cold_row_switch_clears_progress_through_lookup_and_failure() {
    let directory = tempfile::tempdir().unwrap();
    let now = Instant::now();
    let (mut desktop, attempt, generation) = loaded_pair(directory.path(), now);
    progress(&mut desktop, generation, 7_000, now);
    desktop.dispatch(
        DesktopEvent::Player(PlayerEvent::Duration {
            generation,
            duration_ms: Some(90_000),
        }),
        now,
    );
    action(&mut desktop, UiAction::PlayQueueRow(1), now);
    assert_eq!(desktop.view().title, "B");
    assert_eq!(desktop.take_progress(), Some((0, None)));
    progress(&mut desktop, generation, 20_000, now);
    desktop.dispatch(
        DesktopEvent::Player(PlayerEvent::Duration {
            generation,
            duration_ms: Some(88_000),
        }),
        now,
    );
    fetched(
        &mut desktop,
        attempt,
        video('B'),
        Err(SourceError::Network("offline".into())),
        now,
    );
    let view = desktop.view();
    assert_eq!((view.position_ms, view.duration_ms), (0, None));
}

/// A desktop with one imported playlist of tracks A to E, its import row, and the database path.
fn five_tracks(directory: &std::path::Path, now: Instant) -> (Desktop, usize, PlaylistId) {
    let store = Store::open(&directory.join("favourites.sqlite3")).unwrap();
    let mut desktop = Desktop::new(store, Recordings::default()).unwrap();
    let p = import(action(&mut desktop, UiAction::Import("PLfive".into()), now));
    let tracks = "ABCDE"
        .chars()
        .map(|c| track(youtube(c), &format!("Song {c}")))
        .collect();
    finish(
        &mut desktop,
        p.clone(),
        Ok(listing(p.2.clone(), tracks)),
        now,
    );
    (desktop, p.1, p.2)
}

fn rows(rows: &yourandy::ui::Rows) -> Vec<String> {
    (0..rows.len()).map(|i| rows.get(i).unwrap()).collect()
}

#[test]
fn favourites_row_shuffles_only_hearted_tracks() {
    let directory = tempfile::tempdir().unwrap();
    let now = Instant::now();
    let (mut desktop, row, _) = five_tracks(directory.path(), now);
    let favourites = desktop.view().playlists.get(0).unwrap();
    assert!(favourites.contains("♥ Favourites (0)"), "{favourites}");
    // An empty Favourites row cannot be selected.
    action(&mut desktop, UiAction::TogglePlaylist(0), now);
    assert!(desktop
        .view()
        .playlists
        .get(0)
        .unwrap()
        .starts_with("Unselected"));

    action(&mut desktop, UiAction::ToggleFavouriteTrack(1), now);
    action(&mut desktop, UiAction::ToggleFavouriteTrack(3), now);
    let view = desktop.view();
    assert!((0..5)
        .map(|i| (view.track_favourite)(i))
        .eq([false, true, false, true, false]));
    action(&mut desktop, UiAction::TogglePlaylist(row), now);
    action(&mut desktop, UiAction::TogglePlaylist(0), now);
    let view = desktop.view();
    assert!(view.playlists.get(0).unwrap().contains("♥ Favourites (2)"));
    assert_eq!(rows(&view.tracks), ["Song B", "Song D"]);
    assert!(view.can_shuffle);

    action(&mut desktop, UiAction::Shuffle, now);
    let saved = desktop.snapshot().unwrap();
    assert_eq!(saved.playlists, [PlaylistId::Favourites]);
    let mut queued: Vec<_> = saved.entries.iter().map(|e| e.id.clone()).collect();
    queued.sort();
    assert_eq!(queued, [youtube('B'), youtube('D')]);
}

#[test]
fn favourites_row_counts_listens_like_any_track() {
    let directory = tempfile::tempdir().unwrap();
    let now = Instant::now();
    let (mut desktop, row, playlist) = five_tracks(directory.path(), now);
    action(&mut desktop, UiAction::ToggleFavouriteTrack(0), now);
    action(&mut desktop, UiAction::ToggleFavouriteTrack(2), now);
    action(&mut desktop, UiAction::TogglePlaylist(row), now);
    action(&mut desktop, UiAction::TogglePlaylist(0), now);
    let effects = action(&mut desktop, UiAction::Shuffle, now);
    let (attempt, videos) = fetch_of(&effects).unwrap();
    let first = videos[0].clone();
    let generation = loading(&fetched(
        &mut desktop,
        attempt,
        first.clone(),
        Ok(stream()),
        now,
    ))
    .unwrap();
    desktop.dispatch(
        DesktopEvent::Player(PlayerEvent::PlaybackRestarted { generation }),
        now,
    );
    action(&mut desktop, UiAction::Next, now + Duration::from_secs(6));

    let store = Store::open(&directory.path().join("favourites.sqlite3")).unwrap();
    let counts: Vec<_> = store
        .weighted_tracks(&[playlist])
        .unwrap()
        .into_iter()
        .map(|t| (t.id, t.heard_count))
        .collect();
    for (id, count) in counts {
        assert_eq!(
            count,
            u64::from(id == TrackId::YouTube(first.clone())),
            "{id:?}"
        );
    }
}

#[test]
fn heart_on_filtered_track_row_toggles_that_track() {
    let directory = tempfile::tempdir().unwrap();
    let now = Instant::now();
    let (mut desktop, _, _) = five_tracks(directory.path(), now);
    action(&mut desktop, UiAction::SearchTracks("song d".into()), now);
    action(&mut desktop, UiAction::ToggleFavouriteTrack(0), now);
    let view = desktop.view();
    assert!((view.track_favourite)(0));
    assert!(view.playlists.get(0).unwrap().contains("♥ Favourites (1)"));
    action(&mut desktop, UiAction::SearchTracks(String::new()), now);
    let view = desktop.view();
    assert!((0..5)
        .map(|i| (view.track_favourite)(i))
        .eq([false, false, false, true, false]));

    action(&mut desktop, UiAction::Shuffle, now);
    action(&mut desktop, UiAction::SearchQueue("song b".into()), now);
    action(&mut desktop, UiAction::ToggleFavouriteQueueRow(0), now);
    let view = desktop.view();
    assert!((view.queue_favourite)(0));
    action(&mut desktop, UiAction::SearchQueue(String::new()), now);
    let view = desktop.view();
    let hearted: Vec<_> = desktop
        .snapshot()
        .unwrap()
        .entries
        .iter()
        .enumerate()
        .filter(|(i, _)| (view.queue_favourite)(*i))
        .map(|(_, e)| e.id.clone())
        .collect();
    assert_eq!(hearted.len(), 2);
    assert!(hearted.contains(&youtube('B')) && hearted.contains(&youtube('D')));
}

#[test]
fn open_on_youtube_emits_watch_url() {
    let directory = tempfile::tempdir().unwrap();
    let mut store = Store::open(&directory.path().join("open.sqlite3")).unwrap();
    let playlist = PlaylistId::YouTube("PLopen".into());
    let id = TrackId::YouTube(VideoId("abcdefghijk".into()));
    store
        .save_listing(&listing(
            playlist.clone(),
            vec![track(id.clone(), "Open me")],
        ))
        .unwrap();
    store
        .replace_session(&[playlist], &[id.clone()], 0)
        .unwrap();
    let mut desktop = Desktop::new(store, Recordings::default()).unwrap();
    let now = Instant::now();
    let view = desktop.view();
    assert!(view.title.is_empty());
    assert!(!view.can_open_youtube && !view.can_favourite);
    assert!(action(&mut desktop, UiAction::OpenOnYouTube, now).is_empty());
    action(&mut desktop, UiAction::ToggleFavourite, now);
    assert!(!(desktop.view().queue_favourite)(0));
    action(&mut desktop, UiAction::ToggleFavouriteQueueRow(0), now);
    assert!((desktop.view().queue_favourite)(0));
    action(&mut desktop, UiAction::ToggleFavouriteQueueRow(0), now);
    action(&mut desktop, UiAction::Resume, now);
    let view = desktop.view();
    assert!(view.can_open_youtube && view.can_favourite && !view.favourite);
    let effects = action(&mut desktop, UiAction::OpenOnYouTube, now);
    assert!(matches!(effects.as_slice(),
        [DesktopEffect::OpenUrl(url)] if url == "https://www.youtube.com/watch?v=abcdefghijk"));
    action(&mut desktop, UiAction::ToggleFavourite, now);
    assert!(desktop.view().favourite);
    assert!((desktop.view().queue_favourite)(0));
}

#[test]
fn open_on_youtube_disabled_without_video() {
    let directory = tempfile::tempdir().unwrap();
    let mut store = Store::open(&directory.path().join("spotify.sqlite3")).unwrap();
    let account = "fixture-account";
    let playlist = PlaylistId::Spotify("01AAAAAAAAAAAAAAAAAAAA".into());
    let id = TrackId::Spotify("unmatched".into());
    store
        .save_spotify_listing(
            account,
            &listing(playlist.clone(), vec![track(id.clone(), "No match")]),
        )
        .unwrap();
    store.replace_session(&[playlist], &[id], 0).unwrap();
    let mut desktop =
        Desktop::new(store, Recordings::with_fixture_account(account.into())).unwrap();
    action(&mut desktop, UiAction::Resume, Instant::now());
    assert!(desktop.view().can_favourite);
    assert!(!desktop.view().can_open_youtube);
    assert!(action(&mut desktop, UiAction::OpenOnYouTube, Instant::now()).is_empty());
}

fn row(number: usize, title: &str, listens: u64) -> Option<TrackRow> {
    Some(TrackRow {
        number,
        title: title.into(),
        listens: Some(listens),
    })
}

#[test]
fn playlist_rows_carry_name_selection_count_and_every_state() {
    let directory = tempfile::tempdir().unwrap();
    let now = Instant::now();
    let (mut desktop, five, _) = five_tracks(directory.path(), now);
    action(&mut desktop, UiAction::ToggleFavouriteTrack(1), now);
    let reading = import(action(
        &mut desktop,
        UiAction::Import("PLreading\nPLqueued\nPLcancelled\nhttps://invalid.example".into()),
        now,
    ));
    desktop.dispatch(
        DesktopEvent::Progress {
            attempt: reading.0,
            row: reading.1,
            read: 40,
        },
        now,
    );
    action(&mut desktop, UiAction::CancelImport(4), now);
    action(&mut desktop, UiAction::TogglePlaylist(five), now);

    let expected = |name: &str, selected, count, state| PlaylistRow {
        can_retry: name != "https://invalid.example",
        name: name.into(),
        favourites: name == "Favourites",
        selected,
        count,
        state,
    };
    let ready = |unavailable| PlaylistState::Ready { unavailable };
    let view = desktop.view();
    assert_eq!(view.playlists.len(), view.playlist_rows.len());
    assert_eq!(
        *view.playlist_rows,
        [
            expected("Favourites", false, Some(1), ready(0)),
            expected("Test playlist", false, Some(5), ready(0)),
            expected("PLreading", true, None, PlaylistState::Reading(40)),
            expected("PLqueued", true, None, PlaylistState::Queued),
            expected("PLcancelled", true, None, PlaylistState::Cancelled),
            expected(
                "https://invalid.example",
                false,
                None,
                PlaylistState::Failed(
                    "Choose a YouTube playlist or Spotify playlist or album".into()
                )
            ),
        ]
    );

    let mut finished = listing(reading.2.clone(), vec![track(youtube('F'), "Song F")]);
    finished.title = "Renamed".into();
    finished.unavailable = 3;
    finish(&mut desktop, reading, Ok(finished), now);
    action(&mut desktop, UiAction::TogglePlaylist(0), now);
    let view = desktop.view();
    assert_eq!(
        view.playlist_rows[0],
        expected("Favourites", true, Some(1), ready(0))
    );
    assert_eq!(
        view.playlist_rows[2],
        expected("Renamed", true, Some(1), ready(3))
    );
}

#[test]
fn track_and_queue_rows_keep_their_unfiltered_number_and_count_listens() {
    let directory = tempfile::tempdir().unwrap();
    let now = Instant::now();
    let (mut desktop, _, _) = five_tracks(directory.path(), now);
    action(&mut desktop, UiAction::ToggleFavouriteTrack(3), now);
    // D opens the queue, then B.
    action(&mut desktop, UiAction::AddOpening(3), now);
    action(&mut desktop, UiAction::AddOpening(1), now);
    let attempt = fetching(&action(&mut desktop, UiAction::Shuffle, now), video('D'));
    let view = desktop.view();
    assert_eq!((view.track_row)(3), row(4, "Song D", 0));
    assert_eq!((view.track_row)(5), None);
    assert_eq!(view.queue.get(0).unwrap(), "▶ Song D");
    assert_eq!((view.queue_row)(0), row(1, "Song D", 0));
    assert_eq!((view.queue_row)(1), row(2, "Song B", 0));
    assert_eq!((view.queue_row)(5), None);
    assert_eq!(view.queue_total, 5);

    let generation = loading(&fetched(
        &mut desktop,
        attempt,
        video('D'),
        Ok(stream()),
        now,
    ))
    .unwrap();
    desktop.dispatch(
        DesktopEvent::Player(PlayerEvent::PlaybackRestarted { generation }),
        now,
    );
    action(&mut desktop, UiAction::Next, now + Duration::from_secs(6));
    // Rows are read when asked for, so the view made before the listen counts it too.
    assert_eq!((view.queue_row)(0), row(1, "Song D", 1));

    action(&mut desktop, UiAction::SearchTracks("song d".into()), now);
    action(&mut desktop, UiAction::SearchQueue("song b".into()), now);
    let view = desktop.view();
    assert_eq!((view.track_row)(0), row(4, "Song D", 1));
    assert_eq!((view.track_row)(1), None);
    assert_eq!((view.queue_row)(0), row(2, "Song B", 0));
    assert_eq!((view.queue_row)(1), None);
    assert_eq!(view.queue_total, 5);
}

#[test]
fn row_listens_are_unknown_when_the_store_cannot_be_read() {
    let directory = tempfile::tempdir().unwrap();
    let (desktop, _, _) = five_tracks(directory.path(), Instant::now());
    let view = desktop.view();
    rusqlite::Connection::open(directory.path().join("favourites.sqlite3"))
        .unwrap()
        .execute_batch("ALTER TABLE tracks RENAME COLUMN heard_count TO gone")
        .unwrap();
    assert_eq!(
        (view.track_row)(0),
        Some(TrackRow {
            number: 1,
            title: "Song A".into(),
            listens: None,
        })
    );
}

#[test]
fn subtitle_names_the_playlist_of_the_current_track_and_its_queue_position() {
    let directory = tempfile::tempdir().unwrap();
    let database = directory.path().join("subtitle.sqlite3");
    let open = || Desktop::new(Store::open(&database).unwrap(), Recordings::default()).unwrap();
    let now = Instant::now();
    let mut desktop = open();
    assert_eq!(desktop.view().subtitle, "");

    let one = import(action(&mut desktop, UiAction::Import("PLone".into()), now));
    let mut chill = listing(
        one.2.clone(),
        vec![track(youtube('A'), "A"), track(youtube('B'), "B")],
    );
    chill.title = "Chill evenings".into();
    finish(&mut desktop, one, Ok(chill), now);
    assert_eq!(desktop.view().subtitle, "", "nothing plays yet");
    action(&mut desktop, UiAction::Shuffle, now);
    assert_eq!(desktop.view().subtitle, "Chill evenings · 1 of 2");
    next(&mut desktop, now);
    assert_eq!(desktop.view().subtitle, "Chill evenings · 2 of 2");

    // B is in both playlists and keeps the first one's name; C is only in the second.
    let two = import(action(&mut desktop, UiAction::Import("PLtwo".into()), now));
    let mut road = listing(
        two.2.clone(),
        vec![track(youtube('B'), "B"), track(youtube('C'), "C")],
    );
    road.title = "Road trip".into();
    finish(&mut desktop, two, Ok(road), now);
    action(&mut desktop, UiAction::AddOpening(1), now);
    action(&mut desktop, UiAction::AddOpening(2), now);
    action(&mut desktop, UiAction::Shuffle, now);
    assert_eq!(desktop.view().subtitle, "Chill evenings · 1 of 3");
    next(&mut desktop, now);
    assert_eq!(desktop.view().subtitle, "Road trip · 2 of 3");
    // The position ignores the search.
    action(&mut desktop, UiAction::SearchQueue("c".into()), now);
    assert_eq!(desktop.view().subtitle, "Road trip · 2 of 3");
    drop(desktop);

    let mut desktop = open();
    assert_eq!(desktop.view().subtitle, "", "a saved queue is not playing");
    action(&mut desktop, UiAction::Resume, now);
    assert_eq!(desktop.view().subtitle, "Road trip · 2 of 3");
    // A new import of the playing playlist can rename it or drop the track.
    let two = import(action(&mut desktop, UiAction::Import("PLtwo".into()), now));
    let dropped = listing(two.2.clone(), vec![track(youtube('B'), "B")]);
    finish(&mut desktop, two, Ok(dropped), now);
    assert_eq!(desktop.view().subtitle, "2 of 3");
}

#[test]
fn subtitle_follows_the_heart_when_favourites_is_playing() {
    let directory = tempfile::tempdir().unwrap();
    let now = Instant::now();
    let (mut desktop, five, _) = five_tracks(directory.path(), now);
    action(&mut desktop, UiAction::ToggleFavouriteTrack(0), now);
    action(&mut desktop, UiAction::TogglePlaylist(five), now);
    action(&mut desktop, UiAction::TogglePlaylist(0), now);
    action(&mut desktop, UiAction::Shuffle, now);
    assert_eq!(desktop.view().subtitle, "Favourites · 1 of 1");
    action(&mut desktop, UiAction::ToggleFavourite, now);
    assert_eq!(desktop.view().subtitle, "1 of 1");
    action(&mut desktop, UiAction::ToggleFavourite, now);
    assert_eq!(desktop.view().subtitle, "Favourites · 1 of 1");
}
