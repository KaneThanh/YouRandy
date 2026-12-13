use crate::catalog::{Listing, PlaylistId, Track, TrackId, VideoId};
use crate::matching::Candidate;
use crate::shuffle::WeightedTrack;
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use std::{collections::HashSet, fmt, io, path::Path};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedPlaylist {
    pub id: PlaylistId,
    pub details: Option<(String, usize)>,
}

#[derive(Debug)]
pub enum StoreError {
    Database(rusqlite::Error),
    Io(io::Error),
    Metadata(serde_json::Error),
    Invalid(&'static str),
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Database(e) => e.fmt(f),
            Self::Io(e) => e.fmt(f),
            Self::Metadata(e) => e.fmt(f),
            Self::Invalid(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for StoreError {}
impl From<rusqlite::Error> for StoreError {
    fn from(value: rusqlite::Error) -> Self {
        Self::Database(value)
    }
}
impl From<serde_json::Error> for StoreError {
    fn from(value: serde_json::Error) -> Self {
        Self::Metadata(value)
    }
}

type Result<T> = std::result::Result<T, StoreError>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionSnapshot {
    pub session_id: i64,
    pub playlists: Vec<PlaylistId>,
    pub entries: Vec<SessionEntry>,
    pub cursor: usize,
    pub offset_ms: u64,
    pub video_id: Option<VideoId>,
    pub finished: bool,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionEntry {
    pub id: TrackId,
    pub pinned: bool,
    pub heard_ms: u64,
    pub counted: bool,
    pub spotify_public: bool,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Checkpoint {
    pub session_id: i64,
    pub entry_index: usize,
    pub heard_ms: u64,
    pub cursor: usize,
    pub offset_ms: u64,
    pub video_id: Option<VideoId>,
    pub finished: bool,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StoredMatch {
    Automatic(VideoId),
    Manual(VideoId),
    NeedsReview,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecordingScope<'a> {
    Account(&'a str),
    Public,
}

impl<'a> From<&'a str> for RecordingScope<'a> {
    fn from(account: &'a str) -> Self {
        Self::Account(account)
    }
}

impl<'a> From<&'a String> for RecordingScope<'a> {
    fn from(account: &'a String) -> Self {
        Self::Account(account)
    }
}

impl<'a> RecordingScope<'a> {
    fn account(self) -> Option<&'a str> {
        match self {
            Self::Account(account) => Some(account),
            Self::Public => None,
        }
    }
}

pub(crate) struct RecordingItem {
    pub id: TrackId,
    pub title: String,
    pub artists: Vec<String>,
    pub video: Option<VideoId>,
    pub candidates: Vec<Candidate>,
}

pub struct Store {
    db: Connection,
}

fn playlist_key(id: &PlaylistId) -> (i64, &str) {
    match id {
        PlaylistId::YouTube(id) => (0, id),
        PlaylistId::Spotify(id) => (1, id),
        // Only session_playlists accepts provider 2.
        PlaylistId::Favourites => (2, ""),
        PlaylistId::SpotifyPublic(id) => (3, id),
    }
}
fn playlist_id(row: &rusqlite::Row<'_>) -> rusqlite::Result<PlaylistId> {
    let id = row.get(1)?;
    Ok(match row.get::<_, i64>(0)? {
        0 => PlaylistId::YouTube(id),
        2 => PlaylistId::Favourites,
        3 => PlaylistId::SpotifyPublic(id),
        _ => PlaylistId::Spotify(id),
    })
}
fn track_key(id: &TrackId) -> (i64, &str) {
    match id {
        TrackId::YouTube(id) => (0, &id.0),
        TrackId::Spotify(id) => (1, id),
    }
}
fn favourite_key(id: &TrackId) -> (&'static str, &str) {
    match id {
        TrackId::YouTube(id) => ("youtube", &id.0),
        TrackId::Spotify(id) => ("spotify", id),
    }
}
fn track_id(provider: i64, id: String) -> TrackId {
    if provider == 0 {
        TrackId::YouTube(VideoId(id))
    } else {
        TrackId::Spotify(id)
    }
}

impl Store {
    pub fn open_default() -> Result<Self> {
        let base = std::env::var_os("LOCALAPPDATA").ok_or(StoreError::Invalid(
            "Windows local application data directory is unavailable",
        ))?;
        let directory = Path::new(&base).join("YouRandy");
        std::fs::create_dir_all(&directory).map_err(StoreError::Io)?;
        Self::open(&directory.join("yourandy.sqlite3"))
    }

    pub fn open(path: &Path) -> Result<Self> {
        let mut db = Connection::open(path)?;
        db.pragma_update(None, "foreign_keys", true)?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let version = tx.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))?;
        match version {
            0 => tx.execute_batch(include_str!("schema.sql"))?,
            1..=7 => (),
            _ => return Err(StoreError::Invalid("Unsupported YouRandy database version")),
        }
        if version < 2 {
            tx.execute_batch(
                "CREATE TABLE spotify_account (
                    singleton INTEGER PRIMARY KEY CHECK (singleton=1),
                    account TEXT NOT NULL CHECK (length(account)>0)
                 );
                 ALTER TABLE recording_matches ADD COLUMN candidates TEXT;
                 PRAGMA user_version = 2;",
            )?;
        }
        if version < 3 {
            tx.execute_batch(
                "CREATE TABLE unavailable_tracks (
                    provider INTEGER NOT NULL,
                    id TEXT NOT NULL,
                    detected_at INTEGER NOT NULL,
                    PRIMARY KEY (provider,id),
                    FOREIGN KEY (provider,id) REFERENCES tracks ON DELETE CASCADE
                 ) WITHOUT ROWID;
                 PRAGMA user_version = 3;",
            )?;
        }
        if version < 4 {
            tx.execute_batch(
                "CREATE TABLE playlist_history (
                    provider INTEGER NOT NULL CHECK (provider IN (0,1)),
                    id TEXT NOT NULL,
                    PRIMARY KEY (provider,id)
                 ) WITHOUT ROWID;
                 INSERT INTO playlist_history SELECT provider,id FROM playlists;
                 CREATE TABLE player_settings (
                    singleton INTEGER PRIMARY KEY CHECK (singleton=1),
                    volume INTEGER NOT NULL CHECK (volume BETWEEN 0 AND 100)
                 );
                 INSERT INTO player_settings VALUES (1,100);
                 PRAGMA user_version = 4;",
            )?;
        }
        if version < 5 {
            // Saved sessions may name the local Favourites list (provider 2), which has no playlists row.
            tx.execute_batch(
                "CREATE TABLE favourites (
                    provider TEXT NOT NULL,
                    id TEXT NOT NULL,
                    added_at INTEGER NOT NULL,
                    PRIMARY KEY (provider, id)
                 ) WITHOUT ROWID;
                 CREATE TABLE session_playlists_v5 (
                    session_id INTEGER NOT NULL REFERENCES sessions ON DELETE CASCADE,
                    ordinal INTEGER NOT NULL,
                    provider INTEGER NOT NULL CHECK (provider IN (0,1,2)),
                    playlist_id TEXT NOT NULL,
                    PRIMARY KEY (session_id,ordinal),
                    UNIQUE (session_id,provider,playlist_id)
                 );
                 INSERT INTO session_playlists_v5 SELECT * FROM session_playlists;
                 DROP TABLE session_playlists;
                 ALTER TABLE session_playlists_v5 RENAME TO session_playlists;
                 PRAGMA user_version = 5;",
            )?;
        }
        if version < 6 {
            tx.execute_batch(include_str!("schema-v6.sql"))?;
        }
        if version < 7 {
            tx.execute_batch(
                "ALTER TABLE playlists ADD COLUMN duplicates INTEGER NOT NULL DEFAULT 0
                    CHECK (duplicates >= 0);
                 PRAGMA user_version = 7;",
            )?;
        }
        tx.commit()?;
        Ok(Self { db })
    }

    pub fn volume(&self) -> Result<u8> {
        Ok(self.db.query_row(
            "SELECT volume FROM player_settings WHERE singleton=1",
            [],
            |row| row.get(0),
        )?)
    }

    pub fn set_volume(&self, percent: u8) -> Result<()> {
        self.db.execute(
            "UPDATE player_settings SET volume=?1 WHERE singleton=1",
            [percent],
        )?;
        Ok(())
    }

    pub fn set_favourite(&self, track: &TrackId, on: bool) -> Result<()> {
        let (provider, id) = favourite_key(track);
        let sql = if on {
            "INSERT INTO favourites(provider, id, added_at) VALUES (?1, ?2, unixepoch())
             ON CONFLICT(provider, id) DO NOTHING"
        } else {
            "DELETE FROM favourites WHERE provider=?1 AND id=?2"
        };
        self.db.execute(sql, (provider, id))?;
        Ok(())
    }

    pub fn is_favourite(&self, track: &TrackId) -> Result<bool> {
        Ok(self.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM favourites WHERE provider=?1 AND id=?2)",
            favourite_key(track),
            |row| row.get(0),
        )?)
    }

    /// Hearted tracks, oldest first.
    pub fn favourites(&self) -> Result<Vec<TrackId>> {
        let mut query = self
            .db
            .prepare("SELECT provider, id FROM favourites ORDER BY added_at, provider, id")?;
        let rows = query.query_map([], |row| {
            let id = row.get(1)?;
            Ok(match row.get::<_, String>(0)?.as_str() {
                "youtube" => TrackId::YouTube(VideoId(id)),
                _ => TrackId::Spotify(id),
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn remember_playlists(&mut self, ids: &[PlaylistId]) -> Result<()> {
        let tx = self.db.transaction()?;
        {
            let mut insert = tx.prepare(
                "INSERT INTO playlist_history(provider,id) VALUES (?1,?2)
                 ON CONFLICT(provider,id) DO NOTHING",
            )?;
            for id in ids {
                insert.execute(playlist_key(id))?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn forget_playlist_link(&self, id: &PlaylistId) -> Result<()> {
        self.db.execute(
            "DELETE FROM playlist_history WHERE provider=?1 AND id=?2",
            playlist_key(id),
        )?;
        Ok(())
    }

    pub fn playlist_history(&self) -> Result<Vec<SavedPlaylist>> {
        let mut query = self.db.prepare(
            "SELECT h.provider, h.id, p.title, p.unavailable + p.duplicates + (
                SELECT COUNT(*) FROM membership m
                WHERE m.playlist_provider=h.provider AND m.playlist_id=h.id)
             FROM playlist_history h LEFT JOIN playlists p USING(provider,id)
             ORDER BY p.title IS NULL, p.title COLLATE NOCASE, h.provider, h.id",
        )?;
        let ids = query.query_map([], |row| {
            Ok(SavedPlaylist {
                id: playlist_id(row)?,
                details: row.get::<_, Option<String>>(2)?.zip(row.get(3)?),
            })
        })?;
        Ok(ids.collect::<rusqlite::Result<_>>()?)
    }

    /// Remember a track that YouTube reported as removed, private or blocked.
    pub fn mark_unavailable(&mut self, id: &TrackId) -> Result<()> {
        let (provider, key) = track_key(id);
        self.db.execute(
            "INSERT INTO unavailable_tracks(provider, id, detected_at)
             VALUES (?1, ?2, unixepoch())
             ON CONFLICT(provider, id) DO UPDATE SET detected_at = excluded.detected_at",
            params![provider, key],
        )?;
        Ok(())
    }

    /// Forget a track that played again, for example after a region block was lifted.
    pub fn clear_unavailable(&mut self, id: &TrackId) -> Result<()> {
        self.db.execute(
            "DELETE FROM unavailable_tracks WHERE provider=?1 AND id=?2",
            track_key(id),
        )?;
        Ok(())
    }

    /// Unavailable tracks with their titles, most recently detected first.
    pub fn unavailable_tracks(&self) -> Result<Vec<(TrackId, String)>> {
        let mut query = self.db.prepare(
            "SELECT u.provider, u.id, t.title FROM unavailable_tracks u
             JOIN tracks t ON t.provider=u.provider AND t.id=u.id
             ORDER BY u.detected_at DESC, t.title",
        )?;
        let rows = query
            .query_map([], |r| Ok((track_id(r.get(0)?, r.get(1)?), r.get(2)?)))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(rows)
    }

    pub fn save_listing(&mut self, listing: &Listing) -> Result<()> {
        if matches!(listing.id, PlaylistId::SpotifyPublic(_)) {
            return Err(StoreError::Invalid(
                "Use the verified public Spotify listing",
            ));
        }
        let tx = self.db.transaction()?;
        Self::write_listing(&tx, &listing.id, listing)?;
        tx.commit()?;
        Ok(())
    }

    pub fn spotify_account(&self) -> Result<Option<String>> {
        spotify_account(&self.db)
    }

    pub fn save_spotify_listing(&mut self, account: &str, listing: &Listing) -> Result<()> {
        if account.trim().is_empty()
            || !matches!(listing.id, PlaylistId::Spotify(_))
            || listing
                .tracks
                .iter()
                .any(|track| !matches!(track.id, TrackId::Spotify(_)))
        {
            return Err(StoreError::Invalid(
                "A Spotify listing requires its Spotify account and tracks",
            ));
        }
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        match spotify_account(&tx)? {
            Some(owner) if owner != account => {
                return Err(StoreError::Invalid(
                    "Disconnect the saved Spotify account before importing with another account",
                ));
            }
            None => {
                let has_unowned_listings = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM playlists WHERE provider=1)",
                    [],
                    |row| row.get::<_, bool>(0),
                )?;
                if has_unowned_listings {
                    return Err(StoreError::Invalid(
                        "Disconnect to clear older Spotify data before importing playlists",
                    ));
                }
                tx.execute(
                    "INSERT INTO spotify_account(singleton, account) VALUES (1, ?1)",
                    [account],
                )?;
            }
            Some(_) => {}
        }
        Self::write_listing(&tx, &listing.id, listing)?;
        tx.commit()?;
        Ok(())
    }

    /// Save only a listing produced by the completed public import.
    pub fn save_public_spotify_listing(&mut self, listing: &Listing) -> Result<PlaylistId> {
        let (PlaylistId::Spotify(id) | PlaylistId::SpotifyPublic(id)) = &listing.id else {
            return Err(StoreError::Invalid("Expected a public Spotify playlist"));
        };
        if listing
            .tracks
            .iter()
            .any(|track| !matches!(track.id, TrackId::Spotify(_)))
        {
            return Err(StoreError::Invalid(
                "A public Spotify listing requires Spotify tracks",
            ));
        }
        let public = PlaylistId::SpotifyPublic(id.clone());
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        Self::write_listing(&tx, &public, listing)?;
        tx.execute(
            "INSERT INTO public_spotify_tracks(id)
             SELECT track_id FROM membership WHERE playlist_provider=3 AND playlist_id=?1
             ON CONFLICT(id) DO NOTHING",
            [id],
        )?;
        tx.execute(
            "INSERT INTO playlist_history VALUES (3,?1) ON CONFLICT(provider,id) DO NOTHING",
            [id],
        )?;
        tx.commit()?;
        Ok(public)
    }

    pub fn is_public_spotify_track(&self, track: &TrackId) -> Result<bool> {
        let TrackId::Spotify(id) = track else {
            return Ok(false);
        };
        Ok(self.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM public_spotify_tracks WHERE id=?1)",
            [id],
            |row| row.get(0),
        )?)
    }

    pub(crate) fn playlist_has_public_track(
        &self,
        playlist: &PlaylistId,
        track: &TrackId,
    ) -> Result<bool> {
        let TrackId::Spotify(track) = track else {
            return Ok(false);
        };
        match playlist {
            PlaylistId::SpotifyPublic(playlist) => Ok(self.db.query_row(
                "SELECT EXISTS(SELECT 1 FROM membership WHERE playlist_provider=3
                 AND playlist_id=?1 AND provider=1 AND track_id=?2)",
                params![playlist, track],
                |row| row.get(0),
            )?),
            PlaylistId::Favourites => {
                self.is_public_spotify_track(&TrackId::Spotify(track.clone()))
            }
            _ => Ok(false),
        }
    }

    fn write_listing(db: &Connection, key: &PlaylistId, listing: &Listing) -> Result<()> {
        let (provider, id) = playlist_key(key);
        db.execute(
            "INSERT INTO playlists(provider, id, title, unavailable, duplicates)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(provider, id) DO UPDATE SET
                 title = excluded.title, unavailable = excluded.unavailable,
                 duplicates = excluded.duplicates",
            params![
                provider,
                id,
                listing.title,
                listing.unavailable,
                listing.duplicates
            ],
        )?;
        db.execute(
            "DELETE FROM membership WHERE playlist_provider=?1 AND playlist_id=?2",
            (provider, id),
        )?;
        {
            let mut save = db.prepare(
                "INSERT INTO tracks(provider, id, title, artists, duration_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(provider, id) DO UPDATE SET
                     title = excluded.title, artists = excluded.artists,
                     duration_ms = excluded.duration_ms
                 WHERE ?6=3 OR tracks.provider=0 OR NOT EXISTS (
                     SELECT 1 FROM public_spotify_tracks WHERE id=excluded.id
                 )",
            )?;
            let mut member = db.prepare(
                "INSERT INTO membership(playlist_provider, playlist_id, ordinal, provider, track_id)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
            )?;
            for (ordinal, track) in listing.tracks.iter().enumerate() {
                let (source, key) = track_key(&track.id);
                save.execute(params![
                    source,
                    key,
                    track.title,
                    serde_json::to_string(&track.artists)?,
                    track.duration_ms,
                    provider
                ])?;
                member.execute(params![provider, id, ordinal, source, key])?;
            }
        }
        Ok(())
    }

    pub fn track(&self, id: &TrackId) -> Result<Option<Track>> {
        let row = self
            .db
            .query_row(
                "SELECT title,artists,duration_ms FROM tracks WHERE provider=?1 AND id=?2",
                track_key(id),
                |r| Ok((r.get(0)?, r.get::<_, String>(1)?, r.get(2)?)),
            )
            .optional()?;
        row.map(|(title, artists, duration_ms)| {
            Ok(Track {
                id: id.clone(),
                title,
                artists: serde_json::from_str(&artists)?,
                duration_ms,
            })
        })
        .transpose()
    }

    /// Counted listens across sessions, as used by the shuffle weight.
    pub fn heard_count(&self, id: &TrackId) -> Result<Option<u64>> {
        Ok(self
            .db
            .query_row(
                "SELECT heard_count FROM tracks WHERE provider=?1 AND id=?2",
                track_key(id),
                |row| row.get(0),
            )
            .optional()?)
    }

    /// Name of the first of `playlists` that contains `track`.
    /// This scans playlist members, so call it when the track or the lists change, not per render.
    pub fn playlist_name(
        &self,
        playlists: &[PlaylistId],
        track: &TrackId,
    ) -> Result<Option<String>> {
        let (track_provider, track_id) = track_key(track);
        let mut query = self.db.prepare(
            "SELECT title FROM playlists WHERE provider=?1 AND id=?2 AND EXISTS (
                SELECT 1 FROM membership WHERE playlist_provider=?1 AND playlist_id=?2
                AND provider=?3 AND track_id=?4)",
        )?;
        for playlist in playlists {
            let name = if *playlist == PlaylistId::Favourites {
                self.is_favourite(track)?.then(|| "Favourites".into())
            } else {
                let (provider, id) = playlist_key(playlist);
                query
                    .query_row(params![provider, id, track_provider, track_id], |row| {
                        row.get::<_, String>(0)
                    })
                    .optional()?
            };
            if let Some(name) = name {
                return Ok(Some(name).filter(|name| !name.trim().is_empty()));
            }
        }
        Ok(None)
    }

    pub fn weighted_tracks(&self, selected: &[PlaylistId]) -> Result<Vec<WeightedTrack>> {
        let tx = self.db.unchecked_transaction()?;
        let mut tracks = Vec::new();
        let mut visited = HashSet::new();
        let mut seen = HashSet::new();
        let mut query = tx.prepare(
            "SELECT t.provider,t.id,t.heard_count FROM playlists p
                LEFT JOIN membership m ON (p.provider,p.id)=(m.playlist_provider,m.playlist_id)
                LEFT JOIN tracks t ON (m.provider,m.track_id)=(t.provider,t.id)
                WHERE (p.provider,p.id)=(?1,?2) ORDER BY m.ordinal",
        )?;
        let mut favourites = tx.prepare(
            "SELECT t.provider,t.id,t.heard_count FROM favourites f
                JOIN tracks t ON t.provider=(CASE f.provider WHEN 'youtube' THEN 0 ELSE 1 END) AND t.id=f.id
                ORDER BY f.added_at, f.provider, f.id",
        )?;
        for playlist in selected.iter().filter(|id| visited.insert(*id)) {
            let mut rows = match playlist {
                // The local list is always complete, even when empty.
                PlaylistId::Favourites => favourites.query([])?,
                PlaylistId::YouTube(_) | PlaylistId::Spotify(_) | PlaylistId::SpotifyPublic(_) => {
                    query.query(playlist_key(playlist))?
                }
            };
            let mut found = false;
            while let Some(row) = rows.next()? {
                found = true;
                if let Some(provider) = row.get::<_, Option<i64>>(0)? {
                    let id = track_id(provider, row.get(1)?);
                    if seen.insert(id.clone()) {
                        tracks.push(WeightedTrack {
                            id,
                            heard_count: row.get(2)?,
                        });
                    }
                }
            }
            if !found && *playlist != PlaylistId::Favourites {
                return Err(StoreError::Invalid(
                    "A selected playlist has not finished importing",
                ));
            }
        }
        Ok(tracks)
    }

    pub fn replace_session(
        &mut self,
        playlists: &[PlaylistId],
        order: &[TrackId],
        opening_len: usize,
    ) -> Result<SessionSnapshot> {
        if playlists.is_empty() || order.is_empty() || opening_len > order.len() {
            return Err(StoreError::Invalid("Invalid queue or opening track count"));
        }
        let tx = self.db.transaction()?;
        tx.execute("DELETE FROM sessions", [])?;
        tx.execute("INSERT INTO sessions DEFAULT VALUES", [])?;
        let session_id = tx.last_insert_rowid();
        {
            let mut save = tx.prepare(
                "INSERT INTO session_playlists(session_id, ordinal, provider, playlist_id)
                 VALUES (?1, ?2, ?3, ?4)",
            )?;
            let mut seen = HashSet::new();
            for (index, playlist) in playlists.iter().filter(|id| seen.insert(*id)).enumerate() {
                let (provider, id) = playlist_key(playlist);
                save.execute(params![session_id, index, provider, id])?;
            }
            let mut entry = tx.prepare(
                "INSERT INTO entries(session_id, ordinal, provider, track_id, pinned, spotify_public)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?3=1 AND EXISTS (
                     SELECT 1 FROM session_playlists p WHERE p.session_id=?1 AND (
                         (p.provider=3 AND EXISTS (
                             SELECT 1 FROM membership m WHERE m.playlist_provider=3
                             AND m.playlist_id=p.playlist_id AND m.provider=1 AND m.track_id=?4
                         )) OR (p.provider=2 AND EXISTS (
                             SELECT 1 FROM public_spotify_tracks WHERE id=?4
                         ))
                     )
                 ))",
            )?;
            for (index, track) in order.iter().enumerate() {
                let (provider, id) = track_key(track);
                entry.execute(params![
                    session_id,
                    index,
                    provider,
                    id,
                    index < opening_len
                ])?;
            }
        }
        let snapshot = snapshot(&tx)?.ok_or(StoreError::Invalid("New session is missing"))?;
        tx.commit()?;
        Ok(snapshot)
    }

    pub fn resume(&self) -> Result<Option<SessionSnapshot>> {
        let tx = self.db.unchecked_transaction()?;
        snapshot(&tx)
    }

    pub fn checkpoint(&mut self, update: &Checkpoint) -> Result<()> {
        validate_video(update.video_id.as_ref())?;
        let tx = self.db.transaction()?;
        let crossed = tx.execute(
            "UPDATE entries SET counted = 1
             WHERE session_id = ?1 AND ordinal = ?2 AND counted = 0 AND ?3 >= 5000",
            params![update.session_id, update.entry_index, update.heard_ms],
        )?;
        if crossed == 1 {
            tx.execute(
                "UPDATE tracks SET heard_count = heard_count + 1
                 WHERE (provider, id) = (SELECT provider, track_id FROM entries
                                         WHERE session_id = ?1 AND ordinal = ?2)",
                (update.session_id, update.entry_index),
            )?;
        }
        let entry_saved = tx.execute(
            "UPDATE entries SET heard_ms = max(heard_ms, ?3)
             WHERE session_id = ?1 AND ordinal = ?2",
            params![update.session_id, update.entry_index, update.heard_ms],
        )?;
        if entry_saved != 1 {
            return Err(StoreError::Invalid(
                "Checkpoint refers to an inactive session or missing entry",
            ));
        }
        let cursor_saved = tx.execute(
            "UPDATE sessions SET cursor = ?2, offset_ms = ?3, video_id = ?4, finished = ?5
             WHERE id = ?1 AND EXISTS (
                 SELECT 1 FROM entries WHERE session_id = ?1 AND ordinal = ?2
             )",
            params![
                update.session_id,
                update.cursor,
                update.offset_ms,
                update.video_id.as_ref().map(|v| &v.0),
                update.finished
            ],
        )?;
        if cursor_saved != 1 {
            return Err(StoreError::Invalid(
                "Checkpoint cursor is outside the queue",
            ));
        }
        tx.commit()?;
        Ok(())
    }

    pub fn recording_match<'a>(
        &self,
        scope: impl Into<RecordingScope<'a>>,
        key: &TrackId,
    ) -> Result<Option<StoredMatch>> {
        let TrackId::Spotify(id) = key else {
            return Err(StoreError::Invalid(
                "Recording matches require a Spotify track",
            ));
        };
        Ok(self
            .db
            .query_row(
                "SELECT origin,video_id FROM recording_matches WHERE account IS ?1 AND spotify_id=?2",
                (scope.into().account(), id),
                |r| {
                    Ok(match r.get::<_, String>(0)?.as_str() {
                        "manual" => StoredMatch::Manual(VideoId(r.get(1)?)),
                        "automatic" => StoredMatch::Automatic(VideoId(r.get(1)?)),
                        _ => StoredMatch::NeedsReview,
                    })
                },
            )
            .optional()?)
    }

    /// One row per scoped song, including manual choices but excluding automatic matches.
    pub(crate) fn recording_items(&self, scope: RecordingScope<'_>) -> Result<Vec<RecordingItem>> {
        let mut query = self.db.prepare(
            "SELECT m.spotify_id,t.title,t.artists,m.video_id,m.candidates
             FROM recording_matches m JOIN tracks t ON t.provider=1 AND t.id=m.spotify_id
             WHERE m.account IS ?1 AND m.origin IN ('review','manual')
             ORDER BY m.spotify_id",
        )?;
        let mut rows = query.query([scope.account()])?;
        let mut items = Vec::new();
        while let Some(row) = rows.next()? {
            let mut candidates: Vec<Candidate> = match row.get::<_, Option<String>>(4)? {
                Some(json) => serde_json::from_str(&json)?,
                None => Vec::new(),
            };
            let mut seen = HashSet::new();
            candidates.retain(|candidate| seen.insert(candidate.video_id.clone()));
            items.push(RecordingItem {
                id: TrackId::Spotify(row.get(0)?),
                title: row.get(1)?,
                artists: serde_json::from_str(&row.get::<_, String>(2)?)?,
                video: row.get::<_, Option<String>>(3)?.map(VideoId),
                candidates,
            });
        }
        Ok(items)
    }

    pub(crate) fn dismiss_review(
        &mut self,
        scope: RecordingScope<'_>,
        key: &TrackId,
    ) -> Result<()> {
        if let TrackId::Spotify(id) = key {
            self.db.execute(
                "DELETE FROM recording_matches WHERE account IS ?1 AND spotify_id=?2 AND origin='review'",
                (scope.account(), id),
            )?;
        }
        Ok(())
    }

    pub(crate) fn forget_recording(
        &mut self,
        scope: RecordingScope<'_>,
        key: &TrackId,
        video: &VideoId,
    ) -> Result<bool> {
        let TrackId::Spotify(id) = key else {
            return Ok(false);
        };
        let removed = self.db.execute(
            "DELETE FROM recording_matches
             WHERE account IS ?1 AND spotify_id=?2 AND origin='manual' AND video_id=?3",
            (scope.account(), id, &video.0),
        )?;
        Ok(removed != 0)
    }

    pub(crate) fn recording_review_keys<'a>(
        &self,
        scope: impl Into<RecordingScope<'a>>,
    ) -> Result<Vec<TrackId>> {
        let mut query = self.db.prepare(
            "SELECT spotify_id FROM recording_matches WHERE account IS ?1 AND origin='review'
             ORDER BY spotify_id",
        )?;
        let rows = query.query_map([scope.into().account()], |row| {
            Ok(TrackId::Spotify(row.get(0)?))
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    pub(crate) fn recording_review<'a>(
        &self,
        scope: impl Into<RecordingScope<'a>>,
        key: &TrackId,
    ) -> Result<Option<Vec<Candidate>>> {
        let TrackId::Spotify(id) = key else {
            return Ok(None);
        };
        let row = self.db.query_row(
            "SELECT candidates FROM recording_matches WHERE account IS ?1 AND spotify_id=?2 AND origin='review'",
            (scope.into().account(), id),
            |row| row.get::<_, Option<String>>(0),
        ).optional()?;
        row.map(|json| match json {
            Some(json) => Ok(serde_json::from_str(&json)?),
            None => Ok(Vec::new()),
        })
        .transpose()
    }

    pub fn save_recording_match<'a>(
        &mut self,
        scope: impl Into<RecordingScope<'a>>,
        key: &TrackId,
        value: &StoredMatch,
    ) -> Result<()> {
        self.write_recording_match(scope.into(), key, value, None)
    }

    pub(crate) fn save_recording_review<'a>(
        &mut self,
        scope: impl Into<RecordingScope<'a>>,
        key: &TrackId,
        candidates: &[Candidate],
    ) -> Result<()> {
        let json = serde_json::to_string(candidates)?;
        self.write_recording_match(scope.into(), key, &StoredMatch::NeedsReview, Some(&json))
    }

    fn write_recording_match(
        &mut self,
        scope: RecordingScope<'_>,
        key: &TrackId,
        value: &StoredMatch,
        candidates: Option<&str>,
    ) -> Result<()> {
        let TrackId::Spotify(id) = key else {
            return Err(StoreError::Invalid(
                "Recording matches require a Spotify track",
            ));
        };
        if scope.account().is_some_and(str::is_empty) {
            return Err(StoreError::Invalid("Recording match needs an account"));
        }
        if scope == RecordingScope::Public && !self.is_public_spotify_track(key)? {
            return Err(StoreError::Invalid(
                "Recording match needs a verified public Spotify track",
            ));
        }
        let (origin, video) = match value {
            StoredMatch::Automatic(v) => ("automatic", Some(v)),
            StoredMatch::Manual(v) => ("manual", Some(v)),
            StoredMatch::NeedsReview => ("review", None),
        };
        validate_video(video)?;
        self.db.execute(
            "INSERT INTO recording_matches(account, spotify_id, origin, video_id, candidates)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT DO UPDATE SET
                 origin = excluded.origin, video_id = excluded.video_id, candidates = excluded.candidates
             WHERE excluded.origin = 'manual' OR recording_matches.origin != 'manual'",
            params![scope.account(), id, origin, video.map(|v| &v.0), candidates],
        )?;
        Ok(())
    }

    /// Mark a saved recording for review after the source confirms it disappeared.
    /// Pass the video ID from the failed load. A newer choice, a disconnected
    /// account, or a repeated report returns false without changing the store.
    /// Transient network and authorization errors should be retried separately.
    pub fn invalidate_recording_match<'a>(
        &mut self,
        scope: impl Into<RecordingScope<'a>>,
        key: &TrackId,
        expected_video: &VideoId,
    ) -> Result<bool> {
        let TrackId::Spotify(id) = key else {
            return Err(StoreError::Invalid(
                "Recording matches require a Spotify track",
            ));
        };
        validate_video(Some(expected_video))?;
        let changed = self.db.execute(
            "UPDATE recording_matches SET origin = 'review', video_id = NULL, candidates = NULL
             WHERE account IS ?1 AND spotify_id = ?2 AND video_id = ?3",
            (scope.into().account(), id, &expected_video.0),
        )?;
        Ok(changed == 1)
    }

    /// Clear the currently connected account's Spotify catalog and recording choices.
    /// A queue is removed when it still needs the account's catalog.
    pub fn disconnect_account(&mut self, account: &str) -> Result<()> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute("DELETE FROM recording_matches WHERE account=?1", [account])?;
        if spotify_account(&tx)?.as_deref() == Some(account) {
            clear_spotify_catalog(&tx)?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Remove the saved account's data even if its credential is missing.
    pub fn disconnect_saved_spotify(&mut self) -> Result<()> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(account) = spotify_account(&tx)? {
            tx.execute("DELETE FROM recording_matches WHERE account=?1", [&account])?;
        }
        clear_spotify_catalog(&tx)?;
        tx.commit()?;
        Ok(())
    }
}

fn spotify_account(db: &Connection) -> Result<Option<String>> {
    Ok(db
        .query_row(
            "SELECT account FROM spotify_account WHERE singleton=1",
            [],
            |row| row.get(0),
        )
        .optional()?)
}

fn clear_spotify_catalog(db: &Connection) -> Result<()> {
    // An account-dependent queue can contain private playlist or track IDs. Removing the whole snapshot
    // preserves the meaning of the saved ordinals and leaves YouTube history intact.
    db.execute_batch(
        "DELETE FROM sessions WHERE id IN (
             SELECT session_id FROM session_playlists WHERE provider = 1
             UNION SELECT session_id FROM entries WHERE provider = 1 AND spotify_public=0
         );
         DELETE FROM playlists WHERE provider = 1;
         DELETE FROM playlist_history WHERE provider = 1;
         DELETE FROM membership WHERE provider = 1 AND NOT EXISTS (
             SELECT 1 FROM public_spotify_tracks WHERE id=membership.track_id
         );
         DELETE FROM favourites WHERE provider = 'spotify' AND NOT EXISTS (
             SELECT 1 FROM public_spotify_tracks WHERE id=favourites.id
         );
         DELETE FROM tracks WHERE provider = 1 AND NOT EXISTS (
             SELECT 1 FROM public_spotify_tracks WHERE id=tracks.id
         );
         DELETE FROM spotify_account;",
    )?;
    Ok(())
}

fn validate_video(video: Option<&VideoId>) -> Result<()> {
    if video.is_some_and(|v| !v.is_valid()) {
        return Err(StoreError::Invalid("Invalid YouTube recording ID"));
    }
    Ok(())
}

fn snapshot(db: &Connection) -> Result<Option<SessionSnapshot>> {
    let session = db
        .query_row(
            "SELECT id,cursor,offset_ms,video_id,finished FROM sessions",
            [],
            |r| {
                Ok(SessionSnapshot {
                    session_id: r.get(0)?,
                    cursor: r.get(1)?,
                    offset_ms: r.get(2)?,
                    video_id: r.get::<_, Option<String>>(3)?.map(VideoId),
                    finished: r.get(4)?,
                    playlists: Vec::new(),
                    entries: Vec::new(),
                })
            },
        )
        .optional()?;
    let Some(mut session) = session else {
        return Ok(None);
    };
    let mut playlists = db.prepare(
        "SELECT provider, playlist_id FROM session_playlists
         WHERE session_id = ?1 ORDER BY ordinal",
    )?;
    session.playlists = playlists
        .query_map([session.session_id], playlist_id)?
        .collect::<rusqlite::Result<_>>()?;
    let mut entries = db.prepare(
        "SELECT provider, track_id, pinned, heard_ms, counted, spotify_public FROM entries
         WHERE session_id = ?1 ORDER BY ordinal",
    )?;
    session.entries = entries
        .query_map([session.session_id], |r| {
            Ok(SessionEntry {
                id: track_id(r.get(0)?, r.get(1)?),
                pinned: r.get(2)?,
                heard_ms: r.get(3)?,
                counted: r.get(4)?,
                spotify_public: r.get(5)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(Some(session))
}
