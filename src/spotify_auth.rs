use std::future::Future;
use std::net::Ipv4Addr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use rand::{rngs::OsRng, RngCore};
use reqwest::{Client, StatusCode};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use url::Url;

use crate::spotify::{send_with_rate_limit, validate_origin, SpotifyError};

const ACCOUNTS_ORIGIN: &str = "https://accounts.spotify.com/";
const CALLBACK_PATH: &str = "/callback";
const SCOPES: &str = "playlist-read-private playlist-read-collaborative";

pub trait RefreshTokenStore: Send + Sync {
    fn load(&self) -> Result<Option<String>, SpotifyError>;
    fn save(&self, token: &str) -> Result<(), SpotifyError>;
    fn clear(&self) -> Result<(), SpotifyError>;
}

#[derive(Clone)]
pub struct SpotifyAuth {
    inner: Arc<Auth>,
}

struct Auth {
    client_id: String,
    callback_port: u16,
    accounts_origin: Url,
    credentials: Arc<dyn RefreshTokenStore>,
    authorization: tokio::sync::Mutex<()>,
    state: Mutex<State>,
}

struct State {
    generation: u64,
    access_token: Option<String>,
    use_saved_token: bool,
}

impl SpotifyAuth {
    /// Set callback_port to zero when the Spotify app registers
    /// http://127.0.0.1/callback without a port.
    pub fn new(client_id: impl Into<String>, callback_port: u16) -> Result<Self, SpotifyError> {
        let client_id = client_id.into();
        let credentials = Arc::new(WindowsCredentials::new(&client_id));
        Self::with_accounts_origin(
            client_id,
            callback_port,
            Url::parse(ACCOUNTS_ORIGIN).expect("Spotify accounts origin is valid"),
            credentials,
        )
    }

    /// Accepts Spotify Accounts or a loopback HTTP fixture.
    pub fn with_accounts_origin(
        client_id: String,
        callback_port: u16,
        accounts_origin: Url,
        credentials: Arc<dyn RefreshTokenStore>,
    ) -> Result<Self, SpotifyError> {
        validate_origin(&accounts_origin, ACCOUNTS_ORIGIN)?;
        if client_id.is_empty()
            || !client_id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
        {
            return Err(SpotifyError::InvalidConfiguration);
        }

        Ok(Self {
            inner: Arc::new(Auth {
                client_id,
                callback_port,
                accounts_origin,
                credentials,
                authorization: tokio::sync::Mutex::new(()),
                state: Mutex::new(State {
                    generation: 0,
                    access_token: None,
                    use_saved_token: true,
                }),
            }),
        })
    }

    pub fn connect(&self, cancel: &AtomicBool) -> Result<(), SpotifyError> {
        self.connect_with_browser(cancel, open_system_browser)
    }

    pub fn connect_with_browser(
        &self,
        cancel: &AtomicBool,
        open_browser: impl FnOnce(&Url) -> Result<(), SpotifyError>,
    ) -> Result<(), SpotifyError> {
        self.run(cancel, |client, generation| async move {
            let _authorization = self.inner.authorization.lock().await;
            self.check_active(generation, cancel)?;
            if self.state()?.access_token.is_some() {
                return Ok(());
            }

            let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, self.inner.callback_port))
                .await
                .map_err(|_| SpotifyError::AuthorizationFailed)?;
            let port = listener
                .local_addr()
                .map_err(|_| SpotifyError::AuthorizationFailed)?
                .port();
            let redirect = Url::parse(&format!("http://127.0.0.1:{port}{CALLBACK_PATH}"))
                .map_err(|_| SpotifyError::InvalidConfiguration)?;
            let verifier = random_oauth_value()?;
            let state = random_oauth_value()?;
            let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
            let mut authorization = self
                .inner
                .accounts_origin
                .join("authorize")
                .map_err(|_| SpotifyError::InvalidConfiguration)?;
            authorization
                .query_pairs_mut()
                .append_pair("client_id", &self.inner.client_id)
                .append_pair("response_type", "code")
                .append_pair("redirect_uri", redirect.as_str())
                .append_pair("scope", SCOPES)
                .append_pair("state", &state)
                .append_pair("code_challenge_method", "S256")
                .append_pair("code_challenge", &challenge);

            self.check_active(generation, cancel)?;
            open_browser(&authorization)?;
            let code = tokio::time::timeout(
                Duration::from_secs(120),
                receive_callback(&listener, &redirect, &state),
            )
            .await
            .map_err(|_| SpotifyError::AuthorizationFailed)??;
            self.check_active(generation, cancel)?;
            let response = self
                .request_token(
                    &client,
                    &[
                        ("grant_type", "authorization_code"),
                        ("code", &code),
                        ("redirect_uri", redirect.as_str()),
                        ("code_verifier", &verifier),
                        ("client_id", &self.inner.client_id),
                    ],
                )
                .await?;
            if !response.status().is_success() {
                return Err(SpotifyError::AuthorizationFailed);
            }
            let tokens = read_tokens(response).await?;
            if tokens.refresh_token.as_deref().is_none_or(str::is_empty) {
                return Err(SpotifyError::AuthorizationFailed);
            }
            self.check_active(generation, cancel)?;
            self.save_tokens(generation, tokens).map(|_| ())
        })
    }

    pub fn disconnect(&self) -> Result<(), SpotifyError> {
        let mut state = self.state()?;
        state.generation += 1;
        state.access_token = None;
        state.use_saved_token = false;
        self.inner.credentials.clear()
    }

    /// Disconnect a catalog-backed account. Both cleanup operations are
    /// idempotent so the owner can retry after a credential or database error.
    pub fn disconnect_account(
        &self,
        store: &mut crate::store::Store,
        account: &str,
    ) -> Result<(), SpotifyError> {
        let credentials = self.disconnect();
        let catalog = store
            .disconnect_account(account)
            .map_err(|error| SpotifyError::LocalData(error.to_string()));
        credentials.and(catalog)
    }

    /// Disconnect the saved local account without making an API request.
    pub fn disconnect_saved_account(
        &self,
        store: &mut crate::store::Store,
    ) -> Result<(), SpotifyError> {
        let credentials = self.disconnect();
        let catalog = store
            .disconnect_saved_spotify()
            .map_err(|error| SpotifyError::LocalData(error.to_string()));
        credentials.and(catalog)
    }

    pub(crate) fn run<T, Operation>(
        &self,
        cancel: &AtomicBool,
        operation: impl FnOnce(Client, u64) -> Operation,
    ) -> Result<T, SpotifyError>
    where
        Operation: Future<Output = Result<T, SpotifyError>>,
    {
        let generation = self.state()?.generation;
        self.check_active(generation, cancel)?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|_| SpotifyError::AuthorizationFailed)?;
        runtime.block_on(async {
            let client = Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(Duration::from_secs(30))
                .build()
                .map_err(|_| SpotifyError::AuthorizationFailed)?;
            let wait_for_cancel = async {
                loop {
                    self.check_active(generation, cancel)?;
                    tokio::time::sleep(Duration::from_millis(25)).await;
                }
            };
            let result = tokio::select! {
                biased;
                result = wait_for_cancel => result,
                result = operation(client, generation) => result,
            };
            self.check_active(generation, cancel)?;
            result
        })
    }

    pub(crate) fn check_active(
        &self,
        generation: u64,
        cancel: &AtomicBool,
    ) -> Result<(), SpotifyError> {
        if cancel.load(Ordering::Acquire) || self.state()?.generation != generation {
            return Err(SpotifyError::Cancelled);
        }
        Ok(())
    }

    pub(crate) async fn access_token(
        &self,
        client: &Client,
        generation: u64,
        rejected: Option<&str>,
    ) -> Result<String, SpotifyError> {
        let _authorization = self.inner.authorization.lock().await;
        let refresh_token = {
            let mut state = self.state_for(generation)?;
            if let Some(token) = &state.access_token {
                if Some(token.as_str()) != rejected {
                    return Ok(token.clone());
                }
                state.access_token = None;
            }
            if !state.use_saved_token {
                return Err(SpotifyError::ConsentRequired);
            }
            self.inner
                .credentials
                .load()?
                .ok_or(SpotifyError::ConsentRequired)?
        };

        let response = self
            .request_token(
                client,
                &[
                    ("grant_type", "refresh_token"),
                    ("refresh_token", &refresh_token),
                    ("client_id", &self.inner.client_id),
                ],
            )
            .await?;

        if response.status().is_success() {
            return self.save_tokens(generation, read_tokens(response).await?);
        }
        if response.status() == StatusCode::UNAUTHORIZED
            || (response.status() == StatusCode::BAD_REQUEST
                && response
                    .json::<TokenError>()
                    .await
                    .is_ok_and(|error| error.error == "invalid_grant"))
        {
            let mut state = self.state_for(generation)?;
            state.use_saved_token = false;
            self.inner.credentials.clear()?;
            return Err(SpotifyError::ConsentRequired);
        }
        Err(SpotifyError::AuthorizationFailed)
    }

    pub(crate) fn invalidate_access(
        &self,
        generation: u64,
        rejected: &str,
    ) -> Result<(), SpotifyError> {
        let mut state = self.state_for(generation)?;
        if state.access_token.as_deref() == Some(rejected) {
            state.access_token = None;
        }
        Ok(())
    }

    async fn request_token(
        &self,
        client: &Client,
        form: &[(&str, &str)],
    ) -> Result<reqwest::Response, SpotifyError> {
        let token_url = self
            .inner
            .accounts_origin
            .join("api/token")
            .map_err(|_| SpotifyError::InvalidConfiguration)?;
        send_with_rate_limit(
            || client.post(token_url.clone()).form(form),
            SpotifyError::AuthorizationFailed,
        )
        .await
    }

    fn save_tokens(&self, generation: u64, tokens: TokenResponse) -> Result<String, SpotifyError> {
        let mut state = self.state_for(generation)?;
        if let Some(token) = tokens
            .refresh_token
            .as_deref()
            .filter(|token| !token.is_empty())
        {
            self.inner.credentials.save(token)?;
        }
        state.access_token = Some(tokens.access_token.clone());
        state.use_saved_token = true;
        Ok(tokens.access_token)
    }

    fn state(&self) -> Result<MutexGuard<'_, State>, SpotifyError> {
        self.inner
            .state
            .lock()
            .map_err(|_| SpotifyError::AuthorizationFailed)
    }

    fn state_for(&self, generation: u64) -> Result<MutexGuard<'_, State>, SpotifyError> {
        let state = self.state()?;
        if state.generation != generation {
            return Err(SpotifyError::Cancelled);
        }
        Ok(state)
    }
}

#[derive(Deserialize)]
struct TokenResponse {
    access_token: String,
    refresh_token: Option<String>,
}

#[derive(Deserialize)]
struct TokenError {
    error: String,
}

async fn read_tokens(response: reqwest::Response) -> Result<TokenResponse, SpotifyError> {
    let tokens: TokenResponse = response
        .error_for_status()
        .map_err(|_| SpotifyError::AuthorizationFailed)?
        .json()
        .await
        .map_err(|_| SpotifyError::AuthorizationFailed)?;
    if tokens.access_token.is_empty() {
        return Err(SpotifyError::AuthorizationFailed);
    }
    Ok(tokens)
}

fn random_oauth_value() -> Result<String, SpotifyError> {
    let mut bytes = [0; 32];
    OsRng
        .try_fill_bytes(&mut bytes)
        .map_err(|_| SpotifyError::AuthorizationFailed)?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

async fn receive_callback(
    listener: &TcpListener,
    redirect: &Url,
    state: &str,
) -> Result<String, SpotifyError> {
    loop {
        let (mut socket, _) = listener
            .accept()
            .await
            .map_err(|_| SpotifyError::AuthorizationFailed)?;
        let callback =
            tokio::time::timeout(Duration::from_secs(3), read_callback(&mut socket, redirect))
                .await;
        let Ok(Some(callback)) = callback else {
            continue;
        };
        let code = validate_callback(&callback, state);
        let (status, text) = if code.is_ok() {
            ("200 OK", "Return to YouRandy to finish connecting Spotify.")
        } else {
            (
                "400 Bad Request",
                "Return to YouRandy to retry the Spotify connection.",
            )
        };
        let response = format!(
            "HTTP/1.1 {status}\r\nContent-Type: text/plain; charset=utf-8\r\nCache-Control: no-store\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{text}",
            text.len(),
        );
        let _ = tokio::time::timeout(
            Duration::from_secs(1),
            socket.write_all(response.as_bytes()),
        )
        .await;
        return code;
    }
}

async fn read_callback(socket: &mut TcpStream, redirect: &Url) -> Option<Url> {
    let mut request = BufReader::new(socket.take(8192));
    let mut line = String::new();
    request.read_line(&mut line).await.ok()?;
    let mut start = line.split_whitespace();
    if start.next()? != "GET" {
        return None;
    }
    let target = start.next()?;
    let callback = redirect.join(target).ok()?;
    if callback.origin() != redirect.origin()
        || callback.path() != redirect.path()
        || !callback.username().is_empty()
        || callback.password().is_some()
        || callback.fragment().is_some()
    {
        return None;
    }
    loop {
        line.clear();
        if request.read_line(&mut line).await.ok()? == 0 {
            return None;
        }
        if line == "\r\n" {
            return Some(callback);
        }
    }
}

fn validate_callback(callback: &Url, expected_state: &str) -> Result<String, SpotifyError> {
    let mut state = None;
    let mut code = None;
    let mut error = None;
    for (key, value) in callback.query_pairs() {
        let field = match key.as_ref() {
            "state" => &mut state,
            "code" => &mut code,
            "error" => &mut error,
            _ => continue,
        };
        if field.replace(value.into_owned()).is_some() {
            return Err(SpotifyError::InvalidAuthorization);
        }
    }
    if state.as_deref() != Some(expected_state) {
        return Err(SpotifyError::InvalidAuthorization);
    }
    match (code, error.as_deref()) {
        (Some(code), None) if !code.is_empty() => Ok(code),
        (None, Some("access_denied")) => Err(SpotifyError::AccessDenied),
        _ => Err(SpotifyError::InvalidAuthorization),
    }
}

#[cfg(windows)]
fn open_system_browser(authorization: &Url) -> Result<(), SpotifyError> {
    use std::ptr::null;
    use std::ptr::null_mut;
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    let url = wide(authorization.as_str());
    let verb = wide("open");
    // All strings are nul-terminated, and the shell consumes them during the call.
    let result = unsafe {
        ShellExecuteW(
            null_mut(),
            verb.as_ptr(),
            url.as_ptr(),
            null(),
            null(),
            SW_SHOWNORMAL,
        )
    };
    if result as isize <= 32 {
        return Err(SpotifyError::AuthorizationFailed);
    }
    Ok(())
}

#[cfg(not(windows))]
fn open_system_browser(_: &Url) -> Result<(), SpotifyError> {
    Err(SpotifyError::InvalidConfiguration)
}

#[cfg(windows)]
struct WindowsCredentials {
    target: Vec<u16>,
}

#[cfg(windows)]
impl WindowsCredentials {
    fn new(client_id: &str) -> Self {
        Self {
            target: wide(&format!("YouRandy/Spotify/{client_id}")),
        }
    }
}

#[cfg(windows)]
fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(windows)]
impl RefreshTokenStore for WindowsCredentials {
    fn load(&self) -> Result<Option<String>, SpotifyError> {
        use std::ptr::null_mut;
        use windows_sys::Win32::Foundation::{GetLastError, ERROR_NOT_FOUND};
        use windows_sys::Win32::Security::Credentials::{CredFree, CredReadW, CRED_TYPE_GENERIC};

        let mut stored = null_mut();
        // The target is a nul-terminated string and Win32 owns the returned buffer.
        if unsafe { CredReadW(self.target.as_ptr(), CRED_TYPE_GENERIC, 0, &mut stored) } == 0 {
            return if unsafe { GetLastError() } == ERROR_NOT_FOUND {
                Ok(None)
            } else {
                Err(SpotifyError::CredentialStore)
            };
        }
        // Copy the blob while it is valid, then free the Win32 allocation.
        unsafe {
            let credential = &*stored;
            let result =
                if credential.CredentialBlobSize == 0 || credential.CredentialBlob.is_null() {
                    Err(SpotifyError::CredentialStore)
                } else {
                    let bytes = std::slice::from_raw_parts(
                        credential.CredentialBlob,
                        credential.CredentialBlobSize as usize,
                    );
                    std::str::from_utf8(bytes)
                        .map(|text| Some(text.to_owned()))
                        .map_err(|_| SpotifyError::CredentialStore)
                };
            CredFree(stored.cast());
            result
        }
    }

    fn save(&self, token: &str) -> Result<(), SpotifyError> {
        use windows_sys::Win32::Security::Credentials::{
            CredWriteW, CREDENTIALW, CRED_MAX_CREDENTIAL_BLOB_SIZE, CRED_PERSIST_LOCAL_MACHINE,
            CRED_TYPE_GENERIC,
        };
        if token.is_empty() || token.len() > CRED_MAX_CREDENTIAL_BLOB_SIZE as usize {
            return Err(SpotifyError::CredentialStore);
        }
        let mut target = self.target.clone();
        let mut bytes = token.as_bytes().to_vec();
        // Zero initializes the optional fields and their lengths. Both buffers stay
        // alive until CredWriteW has copied the credential into the user's store.
        let mut credential: CREDENTIALW = unsafe { std::mem::zeroed() };
        credential.Type = CRED_TYPE_GENERIC;
        credential.TargetName = target.as_mut_ptr();
        credential.CredentialBlobSize = bytes.len() as u32;
        credential.CredentialBlob = bytes.as_mut_ptr();
        credential.Persist = CRED_PERSIST_LOCAL_MACHINE;
        if unsafe { CredWriteW(&credential, 0) } == 0 {
            return Err(SpotifyError::CredentialStore);
        }
        Ok(())
    }

    fn clear(&self) -> Result<(), SpotifyError> {
        use windows_sys::Win32::Foundation::{GetLastError, ERROR_NOT_FOUND};
        use windows_sys::Win32::Security::Credentials::{CredDeleteW, CRED_TYPE_GENERIC};

        // The target is a nul-terminated string.
        if unsafe { CredDeleteW(self.target.as_ptr(), CRED_TYPE_GENERIC, 0) } == 0
            && unsafe { GetLastError() } != ERROR_NOT_FOUND
        {
            return Err(SpotifyError::CredentialStore);
        }
        Ok(())
    }
}

#[cfg(not(windows))]
struct WindowsCredentials;

#[cfg(not(windows))]
impl WindowsCredentials {
    fn new(_: &str) -> Self {
        Self
    }
}

#[cfg(not(windows))]
impl RefreshTokenStore for WindowsCredentials {
    fn load(&self) -> Result<Option<String>, SpotifyError> {
        Err(SpotifyError::CredentialStore)
    }

    fn save(&self, _: &str) -> Result<(), SpotifyError> {
        Err(SpotifyError::CredentialStore)
    }

    fn clear(&self) -> Result<(), SpotifyError> {
        Err(SpotifyError::CredentialStore)
    }
}
