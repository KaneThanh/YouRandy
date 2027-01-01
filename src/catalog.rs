use std::collections::{HashMap, HashSet};
use url::Url;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum PlaylistId {
    YouTube(String),
    Spotify(String),
    /// Bare playlist ID or "album:<id>" in the same public track catalogue.
    SpotifyPublic(String),
    /// The local list of hearted tracks; it has no provider page.
    Favourites,
}
impl PlaylistId {
    pub fn provider_link(&self) -> String {
        match self {
            Self::YouTube(id) => format!("https://www.youtube.com/playlist?list={id}"),
            Self::SpotifyPublic(key) if key.starts_with("album:") => {
                format!("https://open.spotify.com/album/{}", &key["album:".len()..])
            }
            Self::Spotify(id) | Self::SpotifyPublic(id) => {
                format!("https://open.spotify.com/playlist/{id}")
            }
            Self::Favourites => String::new(),
        }
    }
}
#[derive(
    Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
pub struct VideoId(pub String);
impl VideoId {
    pub fn is_valid(&self) -> bool {
        self.0.len() == 11 && youtube_chars(&self.0)
    }
}
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum TrackId {
    YouTube(VideoId),
    Spotify(String),
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Track {
    pub id: TrackId,
    pub title: String,
    pub artists: Vec<String>,
    pub duration_ms: Option<u64>,
}
impl Track {
    pub fn provider_link(&self) -> String {
        match &self.id {
            TrackId::YouTube(VideoId(id)) => format!("https://www.youtube.com/watch?v={id}"),
            TrackId::Spotify(id) => format!("https://open.spotify.com/track/{id}"),
        }
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Listing {
    pub id: PlaylistId,
    pub title: String,
    pub tracks: Vec<Track>,
    pub unavailable: usize,
    /// Valid positions already represented by an earlier track.
    pub duplicates: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InputError(pub &'static str);
pub(crate) const PLAYLIST_LINK_HINT: &str = "Use a public/unlisted playlist.";
pub(crate) const VIDEO_LINK_HINT: &str = "Video link. Paste a playlist.";
pub(crate) const SPOTIFY_PLAYLIST_LINK_HINT: &str = "Choose a Spotify playlist or album link";
impl std::fmt::Display for InputError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}
impl std::error::Error for InputError {}
fn youtube_chars(s: &str) -> bool {
    s.bytes()
        .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
}
pub(crate) fn is_spotify_id(id: &str) -> bool {
    id.len() == 22 && id.bytes().all(|b| b.is_ascii_alphanumeric())
}
fn youtube_playlist(id: &str) -> Result<PlaylistId, InputError> {
    if id.starts_with("RD") && !id.starts_with("RDCLAK5uy") {
        return Err(InputError(
            "Choose a finite playlist instead of a YouTube Mix",
        ));
    }
    if matches!(id, "WL" | "LL") {
        return Err(InputError(PLAYLIST_LINK_HINT));
    }
    if !id.starts_with(|c: char| c.is_ascii_alphanumeric())
        || !(3..=128).contains(&id.len())
        || !youtube_chars(id)
    {
        return Err(InputError(
            "Paste a valid YouTube playlist link or playlist ID",
        ));
    }
    Ok(PlaylistId::YouTube(id.into()))
}
pub fn parse_playlist(input: &str) -> Result<PlaylistId, InputError> {
    let input = input.trim();
    if !input.contains(':') {
        return youtube_playlist(input);
    }
    let u = Url::parse(input).map_err(|_| InputError("Invalid playlist URL"))?;
    if !matches!(u.scheme(), "https" | "http")
        || u.port().is_some()
        || !u.username().is_empty()
        || u.password().is_some()
    {
        return Err(InputError("Invalid playlist URL"));
    }
    match u.host_str() {
        Some(
            "youtube.com" | "www.youtube.com" | "m.youtube.com" | "music.youtube.com" | "youtu.be",
        ) => {
            let short_host = u.host_str() == Some("youtu.be");
            if !short_host && !matches!(u.path(), "/playlist" | "/watch") {
                let video_path = ["/shorts/", "/live/", "/embed/"]
                    .iter()
                    .find_map(|prefix| u.path().strip_prefix(prefix));
                return Err(InputError(
                    if video_path.is_some_and(|id| VideoId(id.into()).is_valid()) {
                        VIDEO_LINK_HINT
                    } else {
                        PLAYLIST_LINK_HINT
                    },
                ));
            }
            let mut ids = u.query_pairs().filter(|(k, _)| k == "list");
            let Some((_, id)) = ids.next() else {
                let video = if short_host {
                    VideoId(u.path().trim_start_matches('/').into()).is_valid()
                } else {
                    u.path() == "/watch"
                        && u.query_pairs()
                            .any(|(key, id)| key == "v" && VideoId(id.into_owned()).is_valid())
                };
                return Err(InputError(if video {
                    VIDEO_LINK_HINT
                } else {
                    PLAYLIST_LINK_HINT
                }));
            };
            if ids.next().is_some() {
                return Err(InputError("The link contains multiple playlist IDs"));
            }
            youtube_playlist(&id)
        }
        Some("open.spotify.com") => {
            let mut path = u.path().trim_matches('/').split('/').peekable();
            if path.peek().is_some_and(|p| p.starts_with("intl-")) {
                path.next();
            }
            let kind = match path.next() {
                Some("playlist") => "",
                Some("album") => "album:",
                _ => return Err(InputError(SPOTIFY_PLAYLIST_LINK_HINT)),
            };
            let id = path.next().unwrap_or_default();
            if path.next().is_some() || !is_spotify_id(id) {
                return Err(InputError("Invalid Spotify playlist or album ID"));
            }
            Ok(PlaylistId::SpotifyPublic(format!("{kind}{id}")))
        }
        _ => Err(InputError(
            "Choose a YouTube playlist or Spotify playlist or album",
        )),
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ImportError {
    MissingListing(PlaylistId),
    DuplicateListing(PlaylistId),
    Empty,
}
pub fn merge_complete(
    selected: &[PlaylistId],
    completed: &[Listing],
) -> Result<Vec<Track>, ImportError> {
    let mut listings = HashMap::new();
    for listing in completed {
        if listings.insert(&listing.id, listing).is_some() {
            return Err(ImportError::DuplicateListing(listing.id.clone()));
        }
    }
    let mut seen_tracks = HashSet::new();
    let mut seen_playlists = HashSet::new();
    let mut tracks = vec![];
    for id in selected {
        if !seen_playlists.insert(id) {
            continue;
        }
        let listing = listings
            .get(id)
            .ok_or_else(|| ImportError::MissingListing(id.clone()))?;
        for track in &listing.tracks {
            if seen_tracks.insert(&track.id) {
                tracks.push(track.clone())
            }
        }
    }
    if tracks.is_empty() {
        return Err(ImportError::Empty);
    }
    Ok(tracks)
}
impl std::fmt::Display for ImportError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Empty => f.write_str("The selected playlists contain no playable tracks"),
            Self::MissingListing(id) => write!(f, "Playlist {id:?} has not finished importing"),
            Self::DuplicateListing(id) => {
                write!(f, "More than one catalog snapshot was supplied for {id:?}")
            }
        }
    }
}
impl std::error::Error for ImportError {}
