use rusqlite::Connection;
use tempfile::tempdir;
use yourandy::{
    catalog::{Listing, PlaylistId, Track, TrackId, VideoId},
    store::{Checkpoint, RecordingScope, Store, StoredMatch},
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
        duplicates: 0,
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
    db.disconnect_saved_spotify().unwrap();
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
    connection.pragma_update(None, "user_version", 8).unwrap();
    assert!(Store::open(&path).is_err());
    assert_eq!(
        connection
            .pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0))
            .unwrap(),
        8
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
            duplicates: 0,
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
        Some(StoredMatch::Manual(VideoId("abcdefghijk".into())))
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
fn schema_v4_upgrades_with_empty_favourites() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("version-four.sqlite");
    let old = Connection::open(&path).unwrap();
    old.execute_batch(include_str!("../src/schema.sql"))
        .unwrap();
    old.execute_batch(SCHEMA_2_TO_4).unwrap();
    old.execute_batch(
        "INSERT INTO playlists VALUES (0,'playlist','My playlist',0);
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
    assert_eq!(version, 7);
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
fn schema_five(path: &std::path::Path) -> Connection {
    let old = Connection::open(path).unwrap();
    old.execute_batch(include_str!("../src/schema.sql"))
        .unwrap();
    old.execute_batch(SCHEMA_2_TO_4).unwrap();
    old.execute_batch(
        "CREATE TABLE favourites (
            provider TEXT NOT NULL, id TEXT NOT NULL, added_at INTEGER NOT NULL,
            PRIMARY KEY (provider, id)
         ) WITHOUT ROWID;
         DROP TABLE session_playlists;
         CREATE TABLE session_playlists (
            session_id INTEGER NOT NULL REFERENCES sessions ON DELETE CASCADE,
            ordinal INTEGER NOT NULL, provider INTEGER NOT NULL CHECK (provider IN (0,1,2)),
            playlist_id TEXT NOT NULL,
            PRIMARY KEY (session_id,ordinal), UNIQUE (session_id,provider,playlist_id)
         );
         PRAGMA user_version = 5;",
    )
    .unwrap();
    old
}

#[test]
fn version_six_public_history_keeps_its_known_count() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("schema-six.sqlite");
    let old = schema_five(&path);
    old.execute_batch(include_str!("../src/schema-v6.sql"))
        .unwrap();
    old.execute_batch(
        "INSERT INTO playlists VALUES (3,'public','Public',2);
         INSERT INTO playlist_history VALUES (3,'public');
         INSERT INTO tracks(provider,id,title,artists) VALUES (1,'song','Song','[]');
         INSERT INTO membership VALUES (3,'public',0,1,'song');",
    )
    .unwrap();
    drop(old);

    let db = Store::open(&path).unwrap();
    assert_eq!(
        db.playlist_history().unwrap(),
        [yourandy::store::SavedPlaylist {
            id: PlaylistId::SpotifyPublic("public".into()),
            details: Some(("Public".into(), 3)),
        }]
    );
}

#[test]
fn disconnect_of_a_named_account_does_not_claim_an_ownerless_catalog() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("ownerless.sqlite");
    let old = schema_five(&path);
    old.execute_batch(
        "INSERT INTO playlists VALUES (1,'old','Unknown owner',0);
         INSERT INTO playlist_history VALUES (1,'old');
         INSERT INTO recording_matches VALUES
            ('one','song','review',NULL,NULL),('two','song','manual','abcdefghijk',NULL);",
    )
    .unwrap();
    drop(old);

    let mut db = Store::open(&path).unwrap();
    let song = TrackId::Spotify("song".into());
    db.disconnect_account("one").unwrap();
    assert_eq!(db.playlist_history().unwrap().len(), 1);
    assert_eq!(db.recording_match("one", &song).unwrap(), None);
    let other = Some(StoredMatch::Manual(VideoId("abcdefghijk".into())));
    assert_eq!(db.recording_match("two", &song).unwrap(), other);
    assert_eq!(
        db.recording_match(RecordingScope::Public, &song).unwrap(),
        None
    );

    db.disconnect_saved_spotify().unwrap();
    assert!(db.playlist_history().unwrap().is_empty());
    assert_eq!(db.recording_match("two", &song).unwrap(), other);
}

#[test]
fn public_spotify_and_account_catalogs_survive_migration_and_disconnect_independently() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("schema-five.sqlite");
    let old = schema_five(&path);
    old.execute_batch(
        "INSERT INTO spotify_account VALUES (1,'owner');
         INSERT INTO playlists VALUES (0,'playlist','YouTube',0),(1,'same','Account',0);
         INSERT INTO playlist_history VALUES (0,'playlist'),(1,'same');
         INSERT INTO tracks VALUES
            (0,'first______','YouTube song','[]',NULL,7),
            (1,'shared','Account song','[]',NULL,2),
            (1,'private','Private song','[]',NULL,1);
         INSERT INTO membership VALUES
            (0,'playlist',0,0,'first______'), (1,'same',0,1,'shared'), (1,'same',1,1,'private');
         INSERT INTO favourites VALUES ('youtube','first______',0),('spotify','shared',1),('spotify','private',2);
         INSERT INTO recording_matches VALUES
            ('owner','shared','manual','old________',NULL),
            ('other','shared','manual','other______',NULL);
         INSERT INTO sessions VALUES (1,1,8000,'old________',0);
         INSERT INTO session_playlists VALUES (1,0,0,'playlist'),(1,1,1,'same');
         INSERT INTO entries VALUES (1,0,0,'first______',0,7000,1),(1,1,1,'shared',1,5000,1);",
    ).unwrap();
    drop(old);

    let mut db = Store::open(&path).unwrap();
    let youtube = PlaylistId::YouTube("playlist".into());
    let account_playlist = PlaylistId::Spotify("same".into());
    let public_playlist = PlaylistId::SpotifyPublic("same".into());
    let shared = TrackId::Spotify("shared".into());
    let private = TrackId::Spotify("private".into());
    let new = TrackId::Spotify("new".into());
    let youtube_track = TrackId::YouTube(VideoId("first______".into()));
    let old_session = db.resume().unwrap().unwrap();
    assert_eq!(
        old_session.playlists,
        [youtube.clone(), account_playlist.clone()]
    );
    assert_eq!(old_session.offset_ms, 8000);
    assert!(!old_session.entries[1].spotify_public);
    assert_eq!(db.heard_count(&youtube_track).unwrap(), Some(7));
    assert!(db
        .weighted_tracks(std::slice::from_ref(&public_playlist))
        .is_err());
    assert!(!db.is_public_spotify_track(&shared).unwrap());
    assert_eq!(
        db.recording_match(RecordingScope::Public, &shared).unwrap(),
        None
    );

    let mut public = Listing {
        id: account_playlist.clone(),
        title: "Public".into(),
        tracks: [new.clone(), shared.clone()]
            .into_iter()
            .map(|id| Track {
                id,
                title: "Public song".into(),
                artists: vec![],
                duration_ms: None,
            })
            .collect(),
        unavailable: 2,
        duplicates: 1,
    };
    assert_eq!(
        db.save_public_spotify_listing(&public).unwrap(),
        public_playlist
    );
    assert_eq!(db.resume().unwrap().unwrap(), old_session);
    assert!(db.is_public_spotify_track(&shared).unwrap());
    assert!(!db.is_public_spotify_track(&private).unwrap());
    let ordered = |db: &Store, id: &PlaylistId| {
        db.weighted_tracks(std::slice::from_ref(id))
            .unwrap()
            .into_iter()
            .map(|track| track.id)
            .collect::<Vec<_>>()
    };
    assert_eq!(
        ordered(&db, &account_playlist),
        [shared.clone(), private.clone()]
    );
    assert_eq!(
        ordered(&db, &public_playlist),
        [new.clone(), shared.clone()]
    );
    let mut account_refresh = public.clone();
    account_refresh.tracks[1].title = "Account metadata".into();
    account_refresh.tracks.remove(0);
    account_refresh
        .tracks
        .push(db.track(&private).unwrap().unwrap());
    db.save_spotify_listing("owner", &account_refresh).unwrap();
    assert_eq!(db.track(&shared).unwrap().unwrap().title, "Public song");

    let verified = StoredMatch::Manual(VideoId("public_____".into()));
    db.save_recording_match(RecordingScope::Public, &shared, &verified)
        .unwrap();
    db.save_recording_match(
        RecordingScope::Public,
        &shared,
        &StoredMatch::Automatic(VideoId("auto_______".into())),
    )
    .unwrap();
    assert_eq!(
        db.recording_match("owner", &shared).unwrap(),
        Some(StoredMatch::Manual(VideoId("old________".into())))
    );
    db.disconnect_account("other").unwrap();
    assert_eq!(db.resume().unwrap().unwrap(), old_session);
    assert_eq!(db.recording_match("other", &shared).unwrap(), None);

    let session = db
        .replace_session(
            &[youtube.clone(), public_playlist.clone()],
            &[new.clone(), youtube_track.clone(), shared.clone()],
            1,
        )
        .unwrap();
    db.checkpoint(&Checkpoint {
        session_id: session.session_id,
        entry_index: 2,
        heard_ms: 3000,
        cursor: 2,
        offset_ms: 7200,
        video_id: Some(VideoId("public_____".into())),
        finished: false,
    })
    .unwrap();
    let saved = db.resume().unwrap().unwrap();
    assert_eq!(
        saved
            .entries
            .iter()
            .map(|entry| entry.spotify_public)
            .collect::<Vec<_>>(),
        [true, false, true]
    );
    let saved_links = db.playlist_history().unwrap();
    public.title = "Failed refresh".into();
    public.unavailable = 3;
    public.duplicates = 4;
    public.tracks.reverse();
    public.tracks[0].title = "Uncommitted".into();
    public.tracks[1].duration_ms = Some(u64::MAX);
    assert!(db.save_public_spotify_listing(&public).is_err());
    assert_eq!(db.playlist_history().unwrap(), saved_links);
    assert_eq!(db.track(&shared).unwrap().unwrap().title, "Public song");
    assert_eq!(
        ordered(&db, &public_playlist),
        [new.clone(), shared.clone()]
    );
    assert_eq!(db.resume().unwrap().unwrap(), saved);

    db.save_recording_match("other", &shared, &StoredMatch::NeedsReview)
        .unwrap();
    db.disconnect_saved_spotify().unwrap();
    db.disconnect_saved_spotify().unwrap();
    drop(db);

    let db = Store::open(&path).unwrap();
    assert_eq!(db.spotify_account().unwrap(), None);
    assert_eq!(db.resume().unwrap().unwrap(), saved);
    assert_eq!(db.heard_count(&youtube_track).unwrap(), Some(7));
    assert_eq!(db.heard_count(&shared).unwrap(), Some(2));
    assert!(db
        .weighted_tracks(std::slice::from_ref(&account_playlist))
        .is_err());
    assert_eq!(ordered(&db, &public_playlist), [new, shared.clone()]);
    assert_eq!(db.favourites().unwrap(), [youtube_track, shared.clone()]);
    assert!(db.track(&private).unwrap().is_none());
    assert_eq!(db.recording_match("owner", &shared).unwrap(), None);
    assert_eq!(
        db.recording_match("other", &shared).unwrap(),
        Some(StoredMatch::NeedsReview)
    );
    assert_eq!(
        db.recording_match(RecordingScope::Public, &shared).unwrap(),
        Some(verified)
    );
    assert_eq!(
        db.playlist_history()
            .unwrap()
            .into_iter()
            .map(|row| (row.id, row.details))
            .collect::<Vec<_>>(),
        [
            (public_playlist, Some(("Public".into(), 5))),
            (youtube, Some(("YouTube".into(), 1)))
        ]
    );
}

// The version 2 to 4 migrations as they shipped.
const SCHEMA_2_TO_4: &str = "CREATE TABLE spotify_account (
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
         PRAGMA user_version = 4;";
