use rusqlite::Connection;
use tempfile::tempdir;
use yourandy::{
    catalog::{Listing, PlaylistId, Track, TrackId, VideoId},
    store::{Checkpoint, Store, StoredMatch},
};

fn listing() -> Listing {
    Listing {
        id: PlaylistId::YouTube("playlist".into()),
        title: "My playlist".into(),
        tracks: ["first______", "second_____"]
            .map(|id| Track {
                id: TrackId::YouTube(VideoId(id.into())),
                title: id.into(),
                artists: vec!["A, B".into(), "C".into()],
                duration_ms: Some(12_345),
            })
            .to_vec(),
        unavailable: 0,
    }
}

#[test]
fn saved_playlist_shows_the_last_imported_name_and_total_after_restart() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("history.sqlite");
    let mut list = listing();
    let mut db = Store::open(&path).unwrap();
    db.remember_playlists(std::slice::from_ref(&list.id))
        .unwrap();
    list.unavailable = 1;
    db.save_listing(&list).unwrap();
    assert_eq!(
        db.playlist_history().unwrap()[0].details,
        Some(("My playlist".into(), 3))
    );
    list.title = "Renamed".into();
    list.tracks.pop();
    db.save_listing(&list).unwrap();
    drop(db);
    let reopened = Store::open(&path).unwrap();
    assert_eq!(
        reopened.playlist_history().unwrap()[0].details,
        Some(("Renamed".into(), 2))
    );
}

#[test]
fn resume_retains_order_and_counts_each_entry_once_in_each_session() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("session.sqlite");
    let list = listing();
    let selected = [list.id.clone()];
    let order = [list.tracks[1].id.clone(), list.tracks[0].id.clone()];
    let mut db = Store::open(&path).unwrap();
    assert!(db.resume().unwrap().is_none());
    db.save_listing(&list).unwrap();
    let session = db.replace_session(&selected, &order, 1).unwrap();
    assert!(session.entries[0].pinned);
    assert!(!session.entries[1].pinned);
    let mut update = Checkpoint {
        session_id: session.session_id,
        entry_index: 0,
        heard_ms: 3000,
        cursor: 0,
        offset_ms: 9000,
        video_id: Some(VideoId("second_____".into())),
        finished: false,
    };
    db.checkpoint(&update).unwrap();
    drop(db);
    let mut db = Store::open(&path).unwrap();
    let restored = db.resume().unwrap().unwrap();
    assert_eq!(restored.offset_ms, 9000);
    assert_eq!(restored.video_id, update.video_id);
    assert_eq!(restored.entries[0].heard_ms, 3000);
    for (heard, count) in [(4999, 0), (5000, 1), (5000, 1), (8000, 1), (3000, 1)] {
        update.heard_ms = heard;
        db.checkpoint(&update).unwrap();
        assert_eq!(db.weighted_tracks(&selected).unwrap()[1].heard_count, count);
    }
    let saved = db.resume().unwrap().unwrap();
    assert_eq!(saved.entries[0].heard_ms, 8000);
    assert!(saved.entries[0].counted);
    let mut changed = list.clone();
    changed.tracks.pop();
    db.save_listing(&changed).unwrap();
    assert_eq!(db.resume().unwrap(), Some(saved));
    assert_eq!(db.track(&order[0]).unwrap().as_ref(), Some(&list.tracks[1]));
    db.save_listing(&list).unwrap();
    let next = db.replace_session(&selected, &order, 0).unwrap();
    assert!(db.checkpoint(&update).is_err());
    update.session_id = next.session_id;
    db.checkpoint(&update).unwrap();
    update.heard_ms = 5000;
    db.checkpoint(&update).unwrap();
    assert_eq!(db.weighted_tracks(&selected).unwrap()[1].heard_count, 2);
}

#[test]
fn write_failures_roll_back_whole_session_and_checkpoint() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("session.sqlite");
    let mut db = Store::open(&path).unwrap();
    let list = listing();
    db.save_listing(&list).unwrap();
    let ids = [list.id.clone()];
    let order: Vec<_> = list.tracks.iter().map(|t| t.id.clone()).collect();
    let session = db.replace_session(&ids, &order, 1).unwrap();
    let mut update = Checkpoint {
        session_id: session.session_id,
        entry_index: 0,
        heard_ms: 4999,
        cursor: 1,
        offset_ms: 25,
        video_id: Some(VideoId("second_____".into())),
        finished: false,
    };
    db.checkpoint(&update).unwrap();
    let saved = db.resume().unwrap();
    let fault = Connection::open(&path).unwrap();
    fault.execute_batch("CREATE TRIGGER fail_entry BEFORE INSERT ON entries WHEN NEW.ordinal=1 BEGIN SELECT RAISE(ABORT,'fixture'); END;").unwrap();
    assert!(db.replace_session(&ids, &order, 0).is_err());
    fault.execute_batch("CREATE TRIGGER fail_cursor BEFORE UPDATE ON sessions BEGIN SELECT RAISE(ABORT,'fixture'); END;").unwrap();
    update.heard_ms = 5000;
    update.finished = true;
    assert!(db.checkpoint(&update).is_err());
    drop(db);
    let db = Store::open(&path).unwrap();
    assert_eq!(db.resume().unwrap(), saved);
    assert_eq!(db.weighted_tracks(&ids).unwrap()[0].heard_count, 0);
}

#[test]
fn recording_choices_are_account_scoped_and_manual_overrides_survive_reopen() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("session.sqlite");
    let mut db = Store::open(&path).unwrap();
    let song = TrackId::Spotify("song".into());
    let manual = StoredMatch::Manual(VideoId("manual_____".into()));
    let auto = StoredMatch::Automatic(VideoId("auto_______".into()));
    db.save_recording_match("one", &song, &auto).unwrap();
    db.save_recording_match("one", &song, &manual).unwrap();
    db.save_recording_match("one", &song, &auto).unwrap();
    db.save_recording_match("two", &song, &StoredMatch::NeedsReview)
        .unwrap();
    drop(db);
    let mut db = Store::open(&path).unwrap();
    assert_eq!(db.recording_match("one", &song).unwrap(), Some(manual));
    db.disconnect_account("one").unwrap();
    assert_eq!(db.recording_match("one", &song).unwrap(), None);
    assert_eq!(
        db.recording_match("two", &song).unwrap(),
        Some(StoredMatch::NeedsReview)
    );
}

#[test]
fn catalog_merges_in_selection_order_and_rolls_back_an_incomplete_refresh() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("catalog.sqlite");
    let mut db = Store::open(&path).unwrap();
    let list = listing();
    let mut spotify = list.clone();
    spotify.id = PlaylistId::Spotify("playlist".into());
    spotify.tracks[0].id = TrackId::Spotify("first______".into());
    spotify.tracks[1].id = spotify.tracks[0].id.clone();
    db.save_listing(&list).unwrap();
    db.save_listing(&spotify).unwrap();
    let selected = [spotify.id.clone(), list.id.clone(), spotify.id.clone()];
    let ids = || {
        vec![
            spotify.tracks[0].id.clone(),
            list.tracks[0].id.clone(),
            list.tracks[1].id.clone(),
        ]
    };
    let weighted = |db: &Store| {
        db.weighted_tracks(&selected)
            .unwrap()
            .into_iter()
            .map(|t| t.id)
            .collect::<Vec<_>>()
    };
    assert_eq!(weighted(&db), ids());

    let mut faulty = list.clone();
    faulty.tracks[0].title = "uncommitted".into();
    faulty.tracks[1].duration_ms = Some(u64::MAX);
    assert!(db.save_listing(&faulty).is_err());
    assert_eq!(weighted(&db), ids());
    assert_eq!(
        db.track(&list.tracks[0].id).unwrap(),
        Some(list.tracks[0].clone())
    );
    let unknown = PlaylistId::YouTube("unknown".into());
    assert!(db
        .weighted_tracks(&[list.id.clone(), unknown.clone()])
        .is_err());
    let mut empty = list.clone();
    empty.id = unknown.clone();
    empty.tracks.clear();
    db.save_listing(&empty).unwrap();
    assert!(db.weighted_tracks(&[unknown]).unwrap().is_empty());

    let queue = db.replace_session(&selected, &ids(), 0).unwrap();
    assert_eq!(queue.playlists, vec![spotify.id.clone(), list.id.clone()]);
    db.checkpoint(&Checkpoint {
        session_id: queue.session_id,
        entry_index: 1,
        cursor: 1,
        heard_ms: 5000,
        offset_ms: 5000,
        video_id: Some(VideoId("first______".into())),
        finished: false,
    })
    .unwrap();
    db.disconnect_account("active").unwrap();
    assert!(db.resume().unwrap().is_none());
    assert!(db.track(&spotify.tracks[0].id).unwrap().is_none());
    assert!(db.weighted_tracks(&[spotify.id]).is_err());
    let remaining = db.weighted_tracks(&[list.id]).unwrap();
    assert_eq!(remaining.len(), 2);
    assert_eq!(remaining[0].heard_count, 1);
}

#[test]
fn opening_a_future_schema_leaves_the_version_untouched() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("future.sqlite");
    let connection = Connection::open(&path).unwrap();
    connection.pragma_update(None, "user_version", 6).unwrap();
    assert!(Store::open(&path).is_err());
    assert_eq!(
        connection
            .pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0))
            .unwrap(),
        6
    );
}

#[test]
fn unavailable_tracks_survive_reopen_and_clear_when_played_again() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("unavailable.sqlite");
    let gone = TrackId::YouTube(VideoId("gone_______".into()));
    let back = TrackId::YouTube(VideoId("back_______".into()));
    {
        let mut db = Store::open(&path).unwrap();
        db.save_listing(&Listing {
            id: PlaylistId::YouTube("PLunavailable".into()),
            title: "Mixed".into(),
            tracks: vec![
                Track {
                    id: gone.clone(),
                    title: "Gone song".into(),
                    artists: vec![],
                    duration_ms: None,
                },
                Track {
                    id: back.clone(),
                    title: "Back song".into(),
                    artists: vec![],
                    duration_ms: None,
                },
            ],
            unavailable: 0,
        })
        .unwrap();
        db.mark_unavailable(&gone).unwrap();
        db.mark_unavailable(&back).unwrap();
        db.mark_unavailable(&back).unwrap();
    }
    let mut db = Store::open(&path).unwrap();
    let mut listed = db.unavailable_tracks().unwrap();
    listed.sort_by(|a, b| a.1.cmp(&b.1));
    assert_eq!(
        listed,
        [
            (back.clone(), "Back song".to_string()),
            (gone.clone(), "Gone song".to_string())
        ]
    );
    db.clear_unavailable(&back).unwrap();
    assert_eq!(
        db.unavailable_tracks().unwrap(),
        [(gone, "Gone song".to_string())]
    );
}

#[test]
fn opens_version_one_with_its_recording_choices_and_legacy_catalog() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("version-one.sqlite");
    let old = Connection::open(&path).unwrap();
    old.execute_batch(include_str!("../src/schema.sql"))
        .unwrap();
    old.execute_batch(
        "INSERT INTO playlists VALUES(1, 'oldPlaylist', 'Old', 0);
         INSERT INTO recording_matches VALUES('owner', 'song', 'manual', 'abcdefghijk');",
    )
    .unwrap();
    drop(old);

    let mut db = Store::open(&path).unwrap();
    assert_eq!(db.spotify_account().unwrap(), None);
    assert_eq!(db.volume().unwrap(), 100);
    assert_eq!(
        db.playlist_history().unwrap(),
        [yourandy::store::SavedPlaylist {
            id: PlaylistId::Spotify("oldPlaylist".into()),
            details: Some(("Old".into(), 0))
        }]
    );
    assert_eq!(
        db.recording_match("owner", &TrackId::Spotify("song".into()))
            .unwrap(),
        Some(StoredMatch::Manual(VideoId("abcdefghijk".into())))
    );
    assert!(db
        .weighted_tracks(&[PlaylistId::Spotify("oldPlaylist".into())])
        .unwrap()
        .is_empty());
    db.disconnect_saved_spotify().unwrap();
    assert!(db.playlist_history().unwrap().is_empty());
    assert_eq!(
        db.recording_match("owner", &TrackId::Spotify("song".into()))
            .unwrap(),
        None
    );
}

#[test]
fn missing_recording_enters_review_only_if_it_is_still_the_selected_video() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("recordings.sqlite");
    let mut db = Store::open(&path).unwrap();
    let song = TrackId::Spotify("song".into());
    let old = VideoId("old________".into());
    let replacement = VideoId("new________".into());
    db.save_recording_match("one", &song, &StoredMatch::Manual(old.clone()))
        .unwrap();
    db.save_recording_match("one", &song, &StoredMatch::Manual(replacement.clone()))
        .unwrap();
    db.save_recording_match("two", &song, &StoredMatch::Automatic(replacement.clone()))
        .unwrap();

    assert!(!db.invalidate_recording_match("one", &song, &old).unwrap());
    assert_eq!(
        db.recording_match("one", &song).unwrap(),
        Some(StoredMatch::Manual(replacement.clone()))
    );
    assert!(db
        .invalidate_recording_match("one", &song, &replacement)
        .unwrap());
    assert!(!db
        .invalidate_recording_match("one", &song, &replacement)
        .unwrap());
    drop(db);
    let db = Store::open(&path).unwrap();
    assert_eq!(
        db.recording_match("one", &song).unwrap(),
        Some(StoredMatch::NeedsReview)
    );
    assert_eq!(
        db.recording_match("two", &song).unwrap(),
        Some(StoredMatch::Automatic(replacement))
    );
}

#[test]
fn schema_v4_upgrades_to_v5_with_empty_favourites() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("version-four.sqlite");
    let old = Connection::open(&path).unwrap();
    old.execute_batch(include_str!("../src/schema.sql"))
        .unwrap();
    // The version 2 to 4 migrations as they shipped.
    old.execute_batch(
        "CREATE TABLE spotify_account (
            singleton INTEGER PRIMARY KEY CHECK (singleton=1),
            account TEXT NOT NULL CHECK (length(account)>0)
         );
         ALTER TABLE recording_matches ADD COLUMN candidates TEXT;
         CREATE TABLE unavailable_tracks (
            provider INTEGER NOT NULL,
            id TEXT NOT NULL,
            detected_at INTEGER NOT NULL,
            PRIMARY KEY (provider,id),
            FOREIGN KEY (provider,id) REFERENCES tracks ON DELETE CASCADE
         ) WITHOUT ROWID;
         CREATE TABLE playlist_history (
            provider INTEGER NOT NULL CHECK (provider IN (0,1)),
            id TEXT NOT NULL,
            PRIMARY KEY (provider,id)
         ) WITHOUT ROWID;
         CREATE TABLE player_settings (
            singleton INTEGER PRIMARY KEY CHECK (singleton=1),
            volume INTEGER NOT NULL CHECK (volume BETWEEN 0 AND 100)
         );
         INSERT INTO player_settings VALUES (1,100);
         PRAGMA user_version = 4;
         INSERT INTO playlists VALUES (0,'playlist','My playlist',0);
         INSERT INTO tracks(provider,id,title,artists) VALUES (0,'first______','first','[]');
         INSERT INTO sessions DEFAULT VALUES;
         INSERT INTO session_playlists VALUES (1,0,0,'playlist');
         INSERT INTO entries(session_id,ordinal,provider,track_id,pinned)
            VALUES (1,0,0,'first______',0);",
    )
    .unwrap();
    drop(old);
    let list = listing();
    let ids: Vec<_> = list.tracks.iter().map(|t| t.id.clone()).collect();

    let mut db = Store::open(&path).unwrap();
    let version = Connection::open(&path)
        .unwrap()
        .pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0))
        .unwrap();
    assert_eq!(version, 5);
    assert!(db.favourites().unwrap().is_empty());
    let saved = db.resume().unwrap().unwrap();
    assert_eq!(saved.playlists, [list.id.clone()]);
    assert_eq!(saved.entries[0].id, ids[0]);
    db.save_listing(&list).unwrap();
    // A Favourites session round-trips through the saved snapshot.
    db.set_favourite(&ids[1], true).unwrap();
    assert_eq!(
        db.weighted_tracks(&[PlaylistId::Favourites])
            .unwrap()
            .iter()
            .map(|t| t.id.clone())
            .collect::<Vec<_>>(),
        [ids[1].clone()]
    );
    let playlists = [PlaylistId::Favourites, list.id.clone()];
    db.replace_session(&playlists, &ids, 0).unwrap();
    drop(db);
    assert_eq!(
        Store::open(&path)
            .unwrap()
            .resume()
            .unwrap()
            .unwrap()
            .playlists,
        playlists
    );
}

#[test]
fn favourite_toggle_persists_across_reopen() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("favourites.sqlite");
    let list = listing();
    let first = list.tracks[0].id.clone();
    let second = list.tracks[1].id.clone();
    {
        let mut db = Store::open(&path).unwrap();
        db.save_listing(&list).unwrap();
        db.set_favourite(&second, true).unwrap();
        db.set_favourite(&first, true).unwrap();
        db.set_favourite(&first, true).unwrap();
    }
    let db = Store::open(&path).unwrap();
    assert!(db.is_favourite(&first).unwrap() && db.is_favourite(&second).unwrap());
    assert_eq!(db.favourites().unwrap().len(), 2);
    db.set_favourite(&second, false).unwrap();
    drop(db);
    let db = Store::open(&path).unwrap();
    assert!(!db.is_favourite(&second).unwrap());
    assert_eq!(db.favourites().unwrap(), [first]);
}

#[test]
fn heard_count_matches_the_shuffle_weight_and_is_unknown_for_an_unsaved_track() {
    let dir = tempdir().unwrap();
    let mut db = Store::open(&dir.path().join("heard.sqlite")).unwrap();
    let list = listing();
    let [first, second] = [0, 1].map(|index| list.tracks[index].id.clone());
    assert_eq!(db.heard_count(&first).unwrap(), None);
    db.save_listing(&list).unwrap();
    let selected = [list.id];
    for session in 1..=2 {
        let saved = db
            .replace_session(&selected, &[first.clone(), second.clone()], 0)
            .unwrap();
        db.checkpoint(&Checkpoint {
            session_id: saved.session_id,
            entry_index: 0,
            heard_ms: 5000,
            cursor: 0,
            offset_ms: 5000,
            video_id: None,
            finished: false,
        })
        .unwrap();
        assert_eq!(db.heard_count(&first).unwrap(), Some(session));
        let weighted = db.weighted_tracks(&selected).unwrap();
        assert_eq!(weighted[0].heard_count, session);
    }
    assert_eq!(db.heard_count(&second).unwrap(), Some(0));
}

#[test]
fn playlist_name_is_the_first_given_playlist_that_contains_the_track() {
    let dir = tempdir().unwrap();
    let mut db = Store::open(&dir.path().join("names.sqlite")).unwrap();
    let both = listing();
    let [first, second] = [0, 1].map(|index| both.tracks[index].id.clone());
    let mut one = both.clone();
    one.id = PlaylistId::YouTube("one".into());
    one.title = "Only second".into();
    one.tracks.remove(0);
    db.save_listing(&both).unwrap();
    db.save_listing(&one).unwrap();
    let name = |db: &Store, playlists: &[&PlaylistId], track: &TrackId| {
        let playlists: Vec<_> = playlists.iter().map(|id| (*id).clone()).collect();
        db.playlist_name(&playlists, track).unwrap()
    };
    let favourites = PlaylistId::Favourites;

    assert_eq!(
        name(&db, &[&one.id, &both.id], &second).as_deref(),
        Some("Only second")
    );
    assert_eq!(
        name(&db, &[&both.id, &one.id], &second).as_deref(),
        Some("My playlist")
    );
    assert_eq!(
        name(&db, &[&one.id, &both.id], &first).as_deref(),
        Some("My playlist")
    );
    assert_eq!(name(&db, &[&one.id, &favourites], &first), None);
    db.set_favourite(&first, true).unwrap();
    assert_eq!(
        name(&db, &[&one.id, &favourites], &first).as_deref(),
        Some("Favourites")
    );

    one.title = " ".into();
    db.save_listing(&one).unwrap();
    assert_eq!(name(&db, &[&one.id, &both.id], &second), None);
}
