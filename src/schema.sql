-- Original bootstrap schema. Store::open applies subsequent migrations in order.
CREATE TABLE playlists (
    provider INTEGER NOT NULL CHECK (provider IN (0,1)),
    id TEXT NOT NULL,
    title TEXT NOT NULL,
    unavailable INTEGER NOT NULL,
    PRIMARY KEY (provider,id)
) WITHOUT ROWID;
CREATE TABLE tracks (
    provider INTEGER NOT NULL CHECK (provider IN (0,1)),
    id TEXT NOT NULL,
    title TEXT NOT NULL,
    artists TEXT NOT NULL,
    duration_ms INTEGER,
    heard_count INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (provider,id)
) WITHOUT ROWID;
CREATE TABLE membership (
    playlist_provider INTEGER NOT NULL,
    playlist_id TEXT NOT NULL,
    ordinal INTEGER NOT NULL,
    provider INTEGER NOT NULL,
    track_id TEXT NOT NULL,
    PRIMARY KEY (playlist_provider,playlist_id,ordinal),
    FOREIGN KEY (playlist_provider,playlist_id) REFERENCES playlists ON DELETE CASCADE,
    FOREIGN KEY (provider,track_id) REFERENCES tracks
) WITHOUT ROWID;
CREATE TABLE sessions (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    cursor INTEGER NOT NULL DEFAULT 0,
    offset_ms INTEGER NOT NULL DEFAULT 0,
    video_id TEXT,
    finished INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE session_playlists (
    session_id INTEGER NOT NULL REFERENCES sessions ON DELETE CASCADE,
    ordinal INTEGER NOT NULL,
    provider INTEGER NOT NULL,
    playlist_id TEXT NOT NULL,
    PRIMARY KEY (session_id,ordinal),
    UNIQUE (session_id,provider,playlist_id),
    FOREIGN KEY (provider,playlist_id) REFERENCES playlists
);
CREATE TABLE entries (
    session_id INTEGER NOT NULL REFERENCES sessions ON DELETE CASCADE,
    ordinal INTEGER NOT NULL,
    provider INTEGER NOT NULL,
    track_id TEXT NOT NULL,
    pinned INTEGER NOT NULL,
    heard_ms INTEGER NOT NULL DEFAULT 0,
    counted INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (session_id,ordinal),
    UNIQUE (session_id,provider,track_id),
    FOREIGN KEY (provider,track_id) REFERENCES tracks
);
CREATE TABLE recording_matches (
    account TEXT NOT NULL,
    spotify_id TEXT NOT NULL,
    origin TEXT NOT NULL CHECK (origin IN ('automatic','manual','review')),
    video_id TEXT,
    CHECK ((origin='review')=(video_id IS NULL)),
    PRIMARY KEY (account,spotify_id)
) WITHOUT ROWID;
PRAGMA user_version = 1;
