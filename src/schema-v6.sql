-- Playlist provider 3 is a verified public Spotify import. Track provider 1
-- still identifies the Spotify track, independently of how it was acquired.
CREATE TABLE playlists_v6 (
    provider INTEGER NOT NULL CHECK (provider IN (0,1,3)),
    id TEXT NOT NULL,
    title TEXT NOT NULL,
    unavailable INTEGER NOT NULL,
    PRIMARY KEY (provider,id)
) WITHOUT ROWID;
INSERT INTO playlists_v6 SELECT * FROM playlists;
CREATE TABLE membership_v6 (
    playlist_provider INTEGER NOT NULL,
    playlist_id TEXT NOT NULL,
    ordinal INTEGER NOT NULL,
    provider INTEGER NOT NULL,
    track_id TEXT NOT NULL,
    PRIMARY KEY (playlist_provider,playlist_id,ordinal),
    FOREIGN KEY (playlist_provider,playlist_id) REFERENCES playlists_v6 ON DELETE CASCADE,
    FOREIGN KEY (provider,track_id) REFERENCES tracks
) WITHOUT ROWID;
INSERT INTO membership_v6 SELECT * FROM membership;
DROP TABLE membership;
DROP TABLE playlists;
ALTER TABLE playlists_v6 RENAME TO playlists;
ALTER TABLE membership_v6 RENAME TO membership;
CREATE TABLE playlist_history_v6 (
    provider INTEGER NOT NULL CHECK (provider IN (0,1,3)),
    id TEXT NOT NULL,
    PRIMARY KEY (provider,id)
) WITHOUT ROWID;
INSERT INTO playlist_history_v6 SELECT * FROM playlist_history;
DROP TABLE playlist_history;
ALTER TABLE playlist_history_v6 RENAME TO playlist_history;
CREATE TABLE session_playlists_v6 (
    session_id INTEGER NOT NULL REFERENCES sessions ON DELETE CASCADE,
    ordinal INTEGER NOT NULL,
    provider INTEGER NOT NULL CHECK (provider IN (0,1,2,3)),
    playlist_id TEXT NOT NULL,
    PRIMARY KEY (session_id,ordinal),
    UNIQUE (session_id,provider,playlist_id)
);
INSERT INTO session_playlists_v6 SELECT * FROM session_playlists;
DROP TABLE session_playlists;
ALTER TABLE session_playlists_v6 RENAME TO session_playlists;
ALTER TABLE entries ADD COLUMN spotify_public INTEGER NOT NULL DEFAULT 0
    CHECK (spotify_public IN (0,1) AND (spotify_public=0 OR provider=1));

-- Verified track provenance outlives one playlist's membership, since a
-- previous import can still be referenced by Favourites or a saved session.
CREATE TABLE public_spotify_tracks (
    provider INTEGER NOT NULL DEFAULT 1 CHECK (provider=1),
    id TEXT NOT NULL PRIMARY KEY,
    FOREIGN KEY (provider,id) REFERENCES tracks ON DELETE CASCADE
) WITHOUT ROWID;

-- NULL denotes the local public scope. Existing named accounts stay distinct.
CREATE TABLE recording_matches_v6 (
    account TEXT,
    spotify_id TEXT NOT NULL,
    origin TEXT NOT NULL CHECK (origin IN ('automatic','manual','review')),
    video_id TEXT,
    candidates TEXT,
    CHECK ((origin='review')=(video_id IS NULL)),
    UNIQUE (account,spotify_id)
);
INSERT INTO recording_matches_v6 SELECT * FROM recording_matches;
DROP TABLE recording_matches;
ALTER TABLE recording_matches_v6 RENAME TO recording_matches;
CREATE UNIQUE INDEX public_recording_matches ON recording_matches(spotify_id)
    WHERE account IS NULL;
PRAGMA user_version = 6;
