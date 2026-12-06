use std::collections::{HashMap, HashSet};
use url::Url;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum PlaylistId {
    YouTube(String),
    Spotify(String),
    /// The local list of hearted tracks; it has no provider page.
    Favourites,
}
impl PlaylistId {
    pub fn provider_link(&self) -> String {
        match self {
            Self::YouTube(id) => format!("https://www.youtube.com/playlist?list={id}"),
            Self::Spotify(id) => format!("https://open.spotify.com/playlist/{id}"),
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
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InputError(pub &'static str);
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
fn youtube_playlist(id: &str) -> Result<PlaylistId, InputError> {
    if id.starts_with("RD") && !id.starts_with("RDCLAK5uy") {
        return Err(InputError(
            "Choose a finite playlist instead of a YouTube Mix",
        ));
    }
    if matches!(id, "WL" | "LL") {
        return Err(InputError("Choose a playlist accessible while signed out"));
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
    parse_playlist_with_spotify(input, true)
}

pub(crate) fn parse_playlist_with_spotify(
    input: &str,
    spotify: bool,
) -> Result<PlaylistId, InputError> {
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
            if u.host_str() != Some("youtu.be") && !matches!(u.path(), "/playlist" | "/watch") {
                return Err(InputError(
                    "Choose a YouTube playlist or watch link with a list parameter",
                ));
            }
            let mut ids = u.query_pairs().filter(|(k, _)| k == "list");
            let (_, id) = ids.next().ok_or(InputError(
                "This video link has no playlist. Paste the playlist link.",
            ))?;
            if ids.next().is_some() {
                return Err(InputError("The link contains multiple playlist IDs"));
            }
            youtube_playlist(&id)
        }
        Some("open.spotify.com") if spotify => {
            let mut path = u.path().trim_matches('/').split('/').peekable();
            if path.peek().is_some_and(|p| p.starts_with("intl-")) {
                path.next();
            }
            if path.next() != Some("playlist") {
                return Err(InputError("Choose a Spotify playlist link"));
            }
            let id = path.next().unwrap_or_default();
            if path.next().is_some()
                || id.len() != 22
                || !id.bytes().all(|b| b.is_ascii_alphanumeric())
            {
                return Err(InputError("Invalid Spotify playlist ID"));
            }
            Ok(PlaylistId::Spotify(id.into()))
        }
        _ if spotify => Err(InputError("Choose a YouTube or Spotify playlist link")),
        _ => Err(InputError("Enter a YouTube playlist link or ID.")),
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
