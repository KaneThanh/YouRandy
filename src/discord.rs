use serde_json::{json, Value};
use std::io;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::windows::named_pipe::{ClientOptions, NamedPipeClient};
use tokio::sync::watch;
use tokio::time::{sleep, timeout};

const APP_ID: &str = "1584022720868385011";
const RELEASE_URL: &str = "https://github.com/KaneThanh/YouRandy/releases/latest";
const IO_LIMIT: Duration = Duration::from_secs(2);

#[derive(Clone, Debug)]
struct Song {
    generation: u64,
    title: String,
    artist: String,
    start: u64,
    duration: Option<u64>,
}

impl Song {
    fn activity(&self) -> Value {
        let title: String = self.title.trim().chars().take(128).collect();
        let mut activity = json!({
            "type": 2,
            "details": title,
            "assets": {
                "large_image": "https://raw.githubusercontent.com/KaneThanh/YouRandy/main/YouRandy_icon.png",
                "large_text": "YouRandy",
                "small_image": "https://github.githubassets.com/images/modules/logos_page/GitHub-Mark.png",
                "small_text": "YouRandy on GitHub",
                "small_url": RELEASE_URL
            },
            "buttons": [{
                "label": "GitHub ↗",
                "url": RELEASE_URL
            }],
            "timestamps": {"start": self.start / 1000}
        });
        if !self.artist.trim().is_empty() {
            activity["state"] = json!(self.artist.trim().chars().take(128).collect::<String>());
        }
        if let Some(duration) = self.duration.filter(|d| *d > 0) {
            activity["timestamps"]["end"] = json!(self.start.saturating_add(duration) / 1000);
        }
        activity
    }
}

type Updates = watch::Receiver<Option<Song>>;

pub(crate) struct Presence {
    sender: watch::Sender<Option<Song>>,
    accepted: Arc<AtomicBool>,
    worker: std::thread::JoinHandle<()>,
}

impl Presence {
    pub fn start(account: u64) -> io::Result<Self> {
        let (sender, receiver) = watch::channel(None);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let accepted = Arc::new(AtomicBool::new(false));
        let status = accepted.clone();
        let worker = std::thread::Builder::new()
            .name("discord".into())
            .spawn(move || runtime.block_on(run(receiver, account, &status)))?;
        Ok(Self {
            sender,
            worker,
            accepted,
        })
    }

    pub fn accepted(&self) -> bool {
        self.accepted.load(Ordering::Relaxed)
    }

    pub fn update(
        &self,
        generation: Option<u64>,
        title: &str,
        artist: &str,
        progress: (u64, Option<u64>),
    ) {
        self.sender.send_if_modified(|current| {
            let Some(generation) = generation.filter(|_| !title.trim().is_empty()) else {
                self.accepted.store(false, Ordering::Relaxed);
                return current.take().is_some();
            };
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as u64;
            let start = now.saturating_sub(progress.0);
            if current.as_ref().is_some_and(|old| {
                old.generation == generation
                    && old.title == title
                    && old.artist == artist
                    && old.duration == progress.1
                    && old.start.abs_diff(start) < 2000
            }) {
                return false;
            }
            self.accepted.store(false, Ordering::Relaxed);
            *current = Some(Song {
                generation,
                title: title.into(),
                artist: artist.into(),
                start,
                duration: progress.1,
            });
            true
        });
    }

    pub fn stop(self) {
        drop(self.sender);
        let _ = self.worker.join();
    }
}

async fn run(mut updates: Updates, account: u64, accepted: &AtomicBool) {
    while updates.has_changed().is_ok() {
        if updates.borrow_and_update().is_none() {
            if updates.changed().await.is_err() {
                return;
            }
            continue;
        }
        if let Ok(pipe) = connect() {
            let result = serve(pipe, &mut updates, account, accepted).await;
            accepted.store(false, Ordering::Relaxed);
            if result.is_ok() {
                continue;
            }
        }
        // No polling while paused. A new selection can interrupt the retry delay.
        tokio::select! {
            _ = sleep(Duration::from_secs(10)) => (),
            result = updates.changed() => if result.is_err() { return; },
        }
    }
}

fn connect() -> io::Result<NamedPipeClient> {
    (0..10)
        .find_map(|index| {
            ClientOptions::new()
                .open(format!(r"\\?\pipe\discord-ipc-{index}"))
                .ok()
        })
        .ok_or_else(|| io::ErrorKind::NotConnected.into())
}

async fn send(pipe: &mut (impl AsyncWrite + Unpin), op: u32, body: &[u8]) -> io::Result<()> {
    let mut frame = Vec::with_capacity(8 + body.len());
    frame.extend_from_slice(&op.to_le_bytes());
    frame.extend_from_slice(&(body.len() as u32).to_le_bytes());
    frame.extend_from_slice(body);
    timeout(IO_LIMIT, pipe.write_all(&frame)).await?
}

async fn read(pipe: &mut (impl AsyncRead + Unpin)) -> io::Result<(u32, Vec<u8>)> {
    let op = pipe.read_u32_le().await?;
    let size = pipe.read_u32_le().await?;
    if size > 65536 {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut body = vec![0; size as usize];
    pipe.read_exact(&mut body).await?;
    Ok((op, body))
}

async fn handshake(pipe: &mut (impl AsyncRead + AsyncWrite + Unpin)) -> io::Result<u64> {
    send(
        pipe,
        0,
        &serde_json::to_vec(&json!({"v":1,"client_id":APP_ID}))?,
    )
    .await?;
    let (op, data) = timeout(IO_LIMIT, read(pipe)).await??;
    let ready = serde_json::from_slice::<Value>(&data)?;
    if op != 1 || ready["evt"] != "READY" {
        return Err(io::ErrorKind::ConnectionRefused.into());
    }
    ready["data"]["user"]["id"]
        .as_str()
        .and_then(|id| id.parse().ok())
        .ok_or_else(|| io::ErrorKind::InvalidData.into())
}

async fn serve(
    mut pipe: impl AsyncRead + AsyncWrite + Unpin,
    updates: &mut Updates,
    account: u64,
    accepted: &AtomicBool,
) -> io::Result<()> {
    if handshake(&mut pipe).await? != account {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    let (mut reader, mut writer) = tokio::io::split(pipe);
    let mut nonce = 0u64;
    let mut changed = true;
    let mut clearing = false;
    let mut deadline = None;
    loop {
        // Keep a partial frame across song changes.
        let incoming = read(&mut reader);
        tokio::pin!(incoming);
        loop {
            if changed {
                accepted.store(false, Ordering::Relaxed);
                let activity = updates.borrow_and_update().as_ref().map(Song::activity);
                clearing = activity.is_none() || updates.has_changed().is_err();
                nonce += 1;
                let request = json!({"cmd":"SET_ACTIVITY","nonce":nonce.to_string(),
                    "args":{"pid":std::process::id(),"activity":if clearing {None} else {activity}}});
                send(&mut writer, 1, &serde_json::to_vec(&request)?).await?;
                // Even a clear gets a reply. Keep the pipe open until its own
                // acknowledgement arrives, without waiting indefinitely on exit.
                let limit = if clearing {
                    Duration::from_millis(500)
                } else {
                    IO_LIMIT
                };
                deadline = Some(tokio::time::Instant::now() + limit);
                changed = false;
            }
            tokio::select! {
                _ = updates.changed(), if !clearing => changed = true,
                _ = async { if let Some(at) = deadline { tokio::time::sleep_until(at).await } }, if deadline.is_some() => {
                    return Err(io::ErrorKind::TimedOut.into());
                }
                frame = &mut incoming => {
                    match frame? {
                        (3, body) => send(&mut writer, 4, &body).await?,
                        (1, body) => {
                            let reply = serde_json::from_slice::<Value>(&body)?;
                            if reply["nonce"] == nonce.to_string() {
                                if reply["evt"] == "ERROR" {
                                    return Err(io::ErrorKind::InvalidData.into());
                                }
                                if reply["cmd"] == "SET_ACTIVITY" {
                                    if clearing {
                                        return Ok(());
                                    }
                                    deadline = None;
                                    if matches!(updates.has_changed(), Ok(false)) {
                                        accepted.store(true, Ordering::Relaxed);
                                    }
                                }
                            }
                        }
                        (2, _) => return Err(io::ErrorKind::ConnectionReset.into()),
                        _ => (),
                    }
                    break;
                }
            }
        }
    }
}

const REDIRECT: &str = "http://127.0.0.1:43821/callback";

fn authorize_url(state: &str, verifier: &str) -> url::Url {
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
    use sha2::{Digest, Sha256};
    let mut url = url::Url::parse("https://discord.com/oauth2/authorize").unwrap();
    url.query_pairs_mut()
        .append_pair("client_id", APP_ID)
        .append_pair("response_type", "code")
        .append_pair("redirect_uri", REDIRECT)
        .append_pair("scope", "identify")
        .append_pair("state", state)
        .append_pair("code_challenge_method", "S256")
        .append_pair(
            "code_challenge",
            &URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes())),
        );
    url
}

pub(crate) type Login = Result<u64, &'static str>;

pub(crate) fn login(cancel: &std::sync::atomic::AtomicBool) -> Login {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| "Could not start Discord sign-in.")?;
    runtime.block_on(async {
        let cancelled = async {
            while !cancel.load(std::sync::atomic::Ordering::Acquire) {
                sleep(Duration::from_millis(100)).await;
            }
        };
        tokio::select! {
            biased;
            _ = cancelled => Err("Discord sign-in cancelled."),
            result = timeout(Duration::from_secs(180), sign_in()) =>
                result.unwrap_or(Err("Discord sign-in timed out. Try again.")),
        }
    })
}

async fn sign_in() -> Login {
    use crate::spotify::SpotifyError;
    use crate::spotify_auth::{open_system_browser, random_oauth_value, receive_callback};
    let redirect = url::Url::parse(REDIRECT).unwrap();
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", redirect.port().unwrap()))
        .await
        .map_err(|_| "Discord sign-in port 43821 is busy. Try again.")?;
    let state = random_oauth_value().map_err(|_| "Could not start Discord sign-in.")?;
    let verifier = random_oauth_value().map_err(|_| "Could not start Discord sign-in.")?;
    open_system_browser(&authorize_url(&state, &verifier))
        .map_err(|_| "Could not open the browser for Discord.")?;
    let code = receive_callback(&listener, &redirect, &state)
        .await
        .map_err(|error| match error {
            SpotifyError::AccessDenied => "Discord sign-in cancelled.",
            _ => "Invalid Discord sign-in response. Try again.",
        })?;
    drop(listener);
    let failure = "Could not verify your Discord account. Try signing in again.";
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(15))
        .build()
        .map_err(|_| failure)?;
    #[derive(serde::Deserialize)]
    struct Token {
        access_token: String,
    }
    #[derive(serde::Deserialize)]
    struct User {
        id: String,
    }
    let token = client
        .post("https://discord.com/api/oauth2/token")
        .form(&[
            ("grant_type", "authorization_code"),
            ("client_id", APP_ID),
            ("redirect_uri", REDIRECT),
            ("code", &code),
            ("code_verifier", &verifier),
        ])
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(|_| failure)?
        .json::<Token>()
        .await
        .map_err(|_| failure)?;
    let user = client
        .get("https://discord.com/api/v10/users/@me")
        .bearer_auth(token.access_token)
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(|_| failure)?
        .json::<User>()
        .await
        .map_err(|_| failure)?;
    let id = user.id.parse::<u64>().map_err(|_| failure)?;
    if let Ok(mut pipe) = connect() {
        if let Ok(desktop) = handshake(&mut pipe).await {
            if desktop != id {
                return Err("Sign in with the same account as Discord Desktop.");
            }
        }
    }
    Ok(id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn browser_requests_only_identity_with_a_loopback_redirect_and_pkce() {
        let url = authorize_url("random-state", "private-verifier");
        assert_eq!(url.origin().ascii_serialization(), "https://discord.com");
        let params: std::collections::HashMap<_, _> = url.query_pairs().collect();
        assert_eq!(params["client_id"], APP_ID);
        assert_eq!(params["response_type"], "code");
        assert_eq!(params["state"], "random-state");
        assert_eq!(params["scope"], "identify");
        assert_eq!(params["code_challenge_method"], "S256");
        assert_eq!(params["code_challenge"].len(), 43);
        assert_eq!(params["redirect_uri"], REDIRECT);
        assert!(!url.as_str().contains("private-verifier"));
    }

    #[tokio::test]
    async fn different_desktop_account_never_receives_a_song() {
        let (pipe, mut peer) = tokio::io::duplex(4096);
        let (_tx, mut rx) = watch::channel(Some(Song {
            generation: 1,
            title: "Private".into(),
            artist: String::new(),
            start: 0,
            duration: None,
        }));
        let task =
            tokio::spawn(async move { serve(pipe, &mut rx, 42, &AtomicBool::new(false)).await });
        assert_eq!(read(&mut peer).await.unwrap().0, 0);
        send(
            &mut peer,
            1,
            br#"{"evt":"READY","data":{"user":{"id":"43"}}}"#,
        )
        .await
        .unwrap();
        assert_eq!(
            task.await.unwrap().unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
        assert!(read(&mut peer).await.is_err());
    }

    #[tokio::test]
    #[ignore = "requires Discord Desktop; only connects, never sets activity"]
    async fn discord_desktop_handshake() {
        handshake(&mut connect().unwrap()).await.unwrap();
    }

    #[tokio::test]
    async fn listening_updates_artist_progress_and_clears() {
        let (pipe, mut peer) = tokio::io::duplex(4096);
        let song = Song {
            generation: 1,
            title: "Song".into(),
            artist: "Lead, Guest".into(),
            start: 1_800_000_000_000,
            duration: Some(210_000),
        };
        let (tx, mut rx) = watch::channel(Some(song.clone()));
        let accepted = Arc::new(AtomicBool::new(false));
        let status = accepted.clone();
        let task = tokio::spawn(async move { serve(pipe, &mut rx, 42, &status).await });
        let frame = |(op, body): (u32, Vec<u8>)| {
            assert_eq!(op, 1);
            serde_json::from_slice::<Value>(&body).unwrap()
        };
        let (op, body) = read(&mut peer).await.unwrap();
        assert_eq!(op, 0);
        assert_eq!(
            serde_json::from_slice::<Value>(&body).unwrap()["client_id"],
            APP_ID
        );
        send(
            &mut peer,
            1,
            br#"{"evt":"READY","data":{"user":{"id":"42"}}}"#,
        )
        .await
        .unwrap();
        let first = frame(read(&mut peer).await.unwrap());
        assert_eq!(first["cmd"], "SET_ACTIVITY");
        assert_eq!(
            first["args"]["activity"],
            json!({"details":"Song","state":"Lead, Guest","type":2,
            "assets":{
                "large_image":"https://raw.githubusercontent.com/KaneThanh/YouRandy/main/YouRandy_icon.png",
                "large_text":"YouRandy",
                "small_image":"https://github.githubassets.com/images/modules/logos_page/GitHub-Mark.png",
                "small_text":"YouRandy on GitHub",
                "small_url":"https://github.com/KaneThanh/YouRandy/releases/latest"
            },
            "buttons":[{"label":"GitHub ↗","url":"https://github.com/KaneThanh/YouRandy/releases/latest"}],
            "timestamps":{"start":1800000000,"end":1800000210}})
        );
        assert!(!accepted.load(Ordering::Relaxed));
        send(
            &mut peer,
            1,
            br#"{"cmd":"SET_ACTIVITY","nonce":"1","evt":null}"#,
        )
        .await
        .unwrap();
        send(&mut peer, 3, b"ping").await.unwrap();
        assert_eq!(read(&mut peer).await.unwrap(), (4, b"ping".to_vec()));
        assert!(accepted.load(Ordering::Relaxed));
        tx.send(Some(Song {
            artist: String::new(),
            title: "Next".into(),
            duration: None,
            ..song
        }))
        .unwrap();
        let next = frame(read(&mut peer).await.unwrap());
        assert!(!accepted.load(Ordering::Relaxed));
        assert_eq!(next["args"]["activity"]["details"], "Next");
        assert!(next["args"]["activity"].get("details_url").is_none());
        assert_eq!(next["args"]["activity"]["assets"]["small_url"], RELEASE_URL);
        assert_eq!(
            next["args"]["activity"]["buttons"],
            first["args"]["activity"]["buttons"]
        );
        assert!(next["args"]["activity"].get("state").is_none());
        assert!(next["args"]["activity"]["timestamps"].get("end").is_none());
        tx.send(None).unwrap();
        let clear = frame(read(&mut peer).await.unwrap());
        assert_eq!(clear["args"].get("activity"), Some(&Value::Null));
        // A delayed reply to the previous track must not close the pipe.
        send(
            &mut peer,
            1,
            &serde_json::to_vec(&json!({
                "cmd":"SET_ACTIVITY","nonce":next["nonce"]
            }))
            .unwrap(),
        )
        .await
        .unwrap();
        send(&mut peer, 3, b"waiting").await.unwrap();
        assert_eq!(read(&mut peer).await.unwrap(), (4, b"waiting".to_vec()));
        send(
            &mut peer,
            1,
            &serde_json::to_vec(&json!({
                "cmd":"SET_ACTIVITY","nonce":clear["nonce"]
            }))
            .unwrap(),
        )
        .await
        .unwrap();
        task.await.unwrap().unwrap();
    }

    #[test]
    fn ordinary_progress_is_quiet_but_seek_pause_and_resume_update() {
        let (sender, mut rx) = watch::channel(None);
        let presence = Presence {
            accepted: Arc::default(),
            sender,
            worker: std::thread::spawn(|| {}),
        };
        let update = |generation, position| {
            presence.update(generation, "Music", "", (position, Some(100000)))
        };
        update(Some(1), 0);
        let start = rx.borrow_and_update().as_ref().unwrap().start;
        update(Some(1), 250);
        assert!(!rx.has_changed().unwrap());
        update(Some(1), 30000);
        assert!(rx.borrow_and_update().as_ref().unwrap().start < start);
        update(None, 30000);
        assert!(rx.borrow_and_update().is_none());
        update(Some(1), 30000);
        assert!(rx.has_changed().unwrap());
        presence.stop();
    }
}
