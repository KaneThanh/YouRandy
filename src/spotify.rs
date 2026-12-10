use std::collections::HashSet;
use std::fmt;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use reqwest::{Client, RequestBuilder, Response, StatusCode};
use serde::{de::DeserializeOwned, Deserialize};
use serde_json::Value;
use url::{Host, Url};

use crate::catalog::{Listing, PlaylistId, Track, TrackId};
use crate::spotify_auth::SpotifyAuth;

const API_ORIGIN: &str = "https://api.spotify.com/";
const PAGE_SIZE: usize = 50;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpotifyError {
    ConsentRequired,
    AccessDenied,
    PrivatePlaylist,
    PublicReaderUnavailable,
    Network,
    RateLimited { retry_after: Option<u64> },
    ChangedSnapshot,
    IncompleteImport,
    Cancelled,
    InvalidPlaylist,
    InvalidConfiguration,
    MissingAccount,
    InvalidAuthorization,
    AuthorizationFailed,
    CredentialStore,
    LocalData(String),
}

impl fmt::Display for SpotifyError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ConsentRequired => formatter.write_str("Connect your Spotify account to import this playlist."),
            Self::AccessDenied => formatter.write_str("Spotify denied access. Use a playlist this account owns or collaborates on and check the app's Spotify access."),
            Self::PrivatePlaylist => formatter.write_str("Use a public Spotify playlist."),
            Self::PublicReaderUnavailable => formatter.write_str("The public Spotify playlist reader is unavailable. Check the installed reader runtime."),
            Self::Network => formatter.write_str("Could not connect to Spotify."),
            Self::RateLimited { retry_after: Some(seconds) } => write!(formatter, "Spotify limited requests. Try again in {seconds} seconds."),
            Self::RateLimited { retry_after: None } => formatter.write_str("Spotify limited requests. Try again shortly."),
            Self::ChangedSnapshot => formatter.write_str("The Spotify playlist changed during import. Try importing it again."),
            Self::IncompleteImport => formatter.write_str("The complete Spotify playlist could not be read."),
            Self::Cancelled => formatter.write_str("The Spotify operation was cancelled."),
            Self::InvalidPlaylist => formatter.write_str("Use a Spotify playlist ID from a supported Spotify link."),
            Self::InvalidConfiguration => formatter.write_str("Spotify requires a valid public client ID and a registered loopback redirect."),
            Self::MissingAccount => formatter.write_str("Spotify did not return an account ID. Reconnect Spotify and try again."),
            Self::InvalidAuthorization => formatter.write_str("The Spotify authorization response was invalid."),
            Self::AuthorizationFailed => formatter.write_str("Could not complete Spotify authorization."),
            Self::CredentialStore => formatter.write_str("Windows Credential Manager could not access the Spotify credentials."),
            Self::LocalData(reason) => write!(formatter, "Could not clear the saved Spotify data. {reason}"),
        }
    }
}

impl std::error::Error for SpotifyError {}

#[derive(Clone)]
pub struct SpotifyCatalog {
    auth: SpotifyAuth,
    api_origin: Url,
}

impl SpotifyCatalog {
    pub fn new(auth: SpotifyAuth) -> Self {
        Self {
            auth,
            api_origin: Url::parse(API_ORIGIN).expect("Spotify API origin is valid"),
        }
    }

    /// Accepts the Spotify API or a loopback HTTP fixture.
    pub fn with_api_origin(auth: SpotifyAuth, api_origin: Url) -> Result<Self, SpotifyError> {
        validate_origin(&api_origin, API_ORIGIN)?;
        Ok(Self { auth, api_origin })
    }

    pub fn list(
        &self,
        id: &PlaylistId,
        cancel: &AtomicBool,
        progress: impl FnMut(usize),
    ) -> Result<Listing, SpotifyError> {
        self.list_impl(id, cancel, false, progress)
            .map(|(_, listing)| listing)
    }

    /// Read the stable Spotify account and playlist under a single login.
    pub fn list_for_account(
        &self,
        id: &PlaylistId,
        cancel: &AtomicBool,
        progress: impl FnMut(usize),
    ) -> Result<(String, Listing), SpotifyError> {
        let (account, listing) = self.list_impl(id, cancel, true, progress)?;
        Ok((account.ok_or(SpotifyError::MissingAccount)?, listing))
    }

    fn list_impl(
        &self,
        id: &PlaylistId,
        cancel: &AtomicBool,
        identify_account: bool,
        mut progress: impl FnMut(usize),
    ) -> Result<(Option<String>, Listing), SpotifyError> {
        let (PlaylistId::Spotify(playlist_id) | PlaylistId::SpotifyPublic(playlist_id)) = id else {
            return Err(SpotifyError::InvalidPlaylist);
        };
        if !is_spotify_id(playlist_id) {
            return Err(SpotifyError::InvalidPlaylist);
        }

        self.auth.run(cancel, |client, generation| async move {
            let mut import = ImportRequest::new(&self.auth, client, generation).await?;
            let account = if identify_account {
                let url = self
                    .api_origin
                    .join("v1/me")
                    .map_err(|_| SpotifyError::InvalidConfiguration)?;
                let profile: AccountProfile = import.get(&url).await?;
                Some(
                    profile
                        .account_id
                        .filter(|account| !account.trim().is_empty())
                        .ok_or(SpotifyError::MissingAccount)?,
                )
            } else {
                None
            };
            let playlist_url = self
                .api_origin
                .join(&format!("v1/playlists/{playlist_id}"))
                .map_err(|_| SpotifyError::InvalidPlaylist)?;
            let mut metadata_url = playlist_url.clone();
            metadata_url
                .query_pairs_mut()
                .append_pair("fields", "name,snapshot_id");

            let before: PlaylistMetadata = import.get(&metadata_url).await?;
            if before.snapshot_id.is_empty() {
                return Err(SpotifyError::IncompleteImport);
            }
            let items_path = format!("{}/items", playlist_url.path());
            let mut page_url = self
                .api_origin
                .join(&items_path)
                .map_err(|_| SpotifyError::InvalidPlaylist)?;
            page_url
                .query_pairs_mut()
                .append_pair("limit", &PAGE_SIZE.to_string())
                .append_pair("offset", "0")
                .append_pair("additional_types", "track,episode");

            let mut visited = HashSet::new();
            let mut track_ids = HashSet::new();
            let mut tracks = Vec::new();
            let mut unavailable = 0;
            let mut raw_slots = 0;
            let mut expected_total = None;
            loop {
                self.auth.check_active(generation, cancel)?;
                visited.insert(page_url.clone());
                let page: PlaylistPage = import.get(&page_url).await?;
                let total = *expected_total.get_or_insert(page.total);
                if total != page.total || page.offset != raw_slots || page.items.len() > PAGE_SIZE {
                    return Err(SpotifyError::IncompleteImport);
                }

                raw_slots += page.items.len();
                if raw_slots > total {
                    return Err(SpotifyError::IncompleteImport);
                }
                let page_is_empty = page.items.is_empty();
                for item in page.items {
                    match into_track(&item) {
                        Some(track) if track_ids.insert(track.id.clone()) => tracks.push(track),
                        Some(_) => {}
                        None => unavailable += 1,
                    }
                }
                progress(raw_slots);
                self.auth.check_active(generation, cancel)?;

                match page.next {
                    Value::Null if raw_slots == total => break,
                    Value::String(next) if !page_is_empty && raw_slots < total => {
                        let next = Url::parse(&next).map_err(|_| SpotifyError::IncompleteImport)?;
                        if next.origin() != self.api_origin.origin()
                            || next.path() != items_path
                            || !next.username().is_empty()
                            || next.password().is_some()
                            || next.fragment().is_some()
                            || visited.contains(&next)
                            || next
                                .query_pairs()
                                .find(|(key, _)| key == "offset")
                                .and_then(|(_, value)| value.parse::<usize>().ok())
                                != Some(raw_slots)
                        {
                            return Err(SpotifyError::IncompleteImport);
                        }
                        page_url = next;
                    }
                    _ => return Err(SpotifyError::IncompleteImport),
                }
            }

            let after: PlaylistMetadata = import.get(&metadata_url).await?;
            if before.snapshot_id != after.snapshot_id {
                return Err(SpotifyError::ChangedSnapshot);
            }

            Ok((
                account,
                Listing {
                    id: PlaylistId::Spotify(playlist_id.clone()),
                    title: after.name,
                    tracks,
                    unavailable,
                    duplicates: 0,
                },
            ))
        })
    }
}

#[derive(Deserialize)]
struct AccountProfile {
    account_id: Option<String>,
}

#[derive(Deserialize)]
struct PlaylistMetadata {
    name: String,
    snapshot_id: String,
}

#[derive(Deserialize)]
struct PlaylistPage {
    items: Vec<Value>,
    next: Value,
    offset: usize,
    total: usize,
}

fn is_spotify_id(id: &str) -> bool {
    !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_alphanumeric())
}

fn into_track(slot: &Value) -> Option<Track> {
    let item = slot.get("item").or_else(|| slot.get("track"))?;
    if slot.get("is_local").and_then(Value::as_bool) == Some(true)
        || item.get("is_local").and_then(Value::as_bool) == Some(true)
        || item.get("type").and_then(Value::as_str) != Some("track")
    {
        return None;
    }
    let id = item.get("id")?.as_str().filter(|id| is_spotify_id(id))?;
    let title = item
        .get("name")?
        .as_str()
        .filter(|title| !title.trim().is_empty())?;
    let artists = item
        .get("artists")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|artist| artist.get("name")?.as_str().map(str::to_owned))
        .collect();
    Some(Track {
        id: TrackId::Spotify(id.to_owned()),
        title: title.to_owned(),
        artists,
        duration_ms: item.get("duration_ms").and_then(Value::as_u64),
    })
}

struct ImportRequest<'a> {
    auth: &'a SpotifyAuth,
    client: Client,
    generation: u64,
    token: String,
    refreshed: bool,
}

impl<'a> ImportRequest<'a> {
    async fn new(
        auth: &'a SpotifyAuth,
        client: Client,
        generation: u64,
    ) -> Result<Self, SpotifyError> {
        let token = auth.access_token(&client, generation, None).await?;
        Ok(Self {
            auth,
            client,
            generation,
            token,
            refreshed: false,
        })
    }

    async fn get<T: DeserializeOwned>(&mut self, url: &Url) -> Result<T, SpotifyError> {
        loop {
            let response = send_with_rate_limit(
                || self.client.get(url.clone()).bearer_auth(&self.token),
                SpotifyError::IncompleteImport,
            )
            .await?;
            match response.status() {
                StatusCode::OK => {
                    return response
                        .json()
                        .await
                        .map_err(|_| SpotifyError::IncompleteImport)
                }
                StatusCode::UNAUTHORIZED if !self.refreshed => {
                    self.token = self
                        .auth
                        .access_token(&self.client, self.generation, Some(&self.token))
                        .await?;
                    self.refreshed = true;
                }
                StatusCode::UNAUTHORIZED => {
                    self.auth.invalidate_access(self.generation, &self.token)?;
                    return Err(SpotifyError::ConsentRequired);
                }
                StatusCode::FORBIDDEN => return Err(SpotifyError::AccessDenied),
                _ => return Err(SpotifyError::IncompleteImport),
            }
        }
    }
}

pub(crate) async fn send_with_rate_limit(
    request: impl Fn() -> RequestBuilder,
    request_error: SpotifyError,
) -> Result<Response, SpotifyError> {
    for attempt in 0..=1 {
        let response = request().send().await.map_err(|_| request_error.clone())?;
        if response.status() != StatusCode::TOO_MANY_REQUESTS {
            return Ok(response);
        }
        let retry_after = response
            .headers()
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.parse::<u64>().ok());
        let retry_at = retry_after.and_then(|seconds| {
            tokio::time::Instant::now().checked_add(Duration::from_secs(seconds))
        });
        match retry_at {
            Some(deadline) if attempt == 0 => {
                drop(response);
                tokio::time::sleep_until(deadline).await;
            }
            _ => return Err(SpotifyError::RateLimited { retry_after }),
        }
    }
    unreachable!("the second response always returns")
}

pub(crate) fn validate_origin(url: &Url, spotify_origin: &str) -> Result<(), SpotifyError> {
    let spotify_origin = Url::parse(spotify_origin).expect("Spotify origin is valid");
    let loopback = url.scheme() == "http"
        && match url.host() {
            Some(Host::Ipv4(address)) => address.is_loopback(),
            Some(Host::Ipv6(address)) => address.is_loopback(),
            _ => false,
        };
    if !url.username().is_empty()
        || url.password().is_some()
        || url.path() != "/"
        || url.query().is_some()
        || url.fragment().is_some()
        || (url.origin() != spotify_origin.origin() && !loopback)
    {
        return Err(SpotifyError::InvalidConfiguration);
    }
    Ok(())
}
