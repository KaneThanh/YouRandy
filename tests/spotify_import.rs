use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use url::Url;
use yourandy::catalog::{parse_playlist, PlaylistId, TrackId};
use yourandy::spotify::{SpotifyCatalog, SpotifyError};
use yourandy::spotify_auth::{RefreshTokenStore, SpotifyAuth};
use yourandy::spotify_public::SpotifyPublicReader;

const PLAYLIST: &str = "37i9dQZF1DXcBWIGoYBM5M";
const ITEMS: &str = "/v1/playlists/37i9dQZF1DXcBWIGoYBM5M/items";
const META: &str = "/v1/playlists/37i9dQZF1DXcBWIGoYBM5M?fields=name%2Csnapshot_id";

fn public_fixture(
    size: usize,
    fault: &str,
    timeout: Duration,
) -> (tempfile::TempDir, SpotifyPublicReader) {
    let dir = tempfile::tempdir().unwrap();
    let fixture = dir.path().join("fixture data.json");
    std::fs::write(&fixture, json!({"size": size, "fault": fault}).to_string()).unwrap();
    let python = std::env::var_os("YOURANDY_TEST_PYTHON")
        .map_or_else(|| PathBuf::from("python.exe"), PathBuf::from);
    let script =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("scripts/spotify_playlist_reader.py");
    (
        dir,
        SpotifyPublicReader::fixture(python, script, fixture, timeout),
    )
}

#[test]
fn public_reader_preserves_explicit_fixture_failures() {
    let id = PlaylistId::SpotifyPublic(PLAYLIST.into());
    for (fault, expected) in [
        ("private", SpotifyError::PrivatePlaylist),
        ("network", SpotifyError::Network),
        (
            "rate_limited",
            SpotifyError::RateLimited {
                retry_after: Some(10),
            },
        ),
    ] {
        let (_dir, reader) = public_fixture(0, fault, Duration::from_secs(5));
        assert_eq!(
            reader.list(&id, &AtomicBool::new(false), |_| panic!(
                "unexpected progress"
            )),
            Err(expected),
        );
    }
}

#[test]
fn public_reader_rejects_private_diagnostics_without_clean_completion() {
    let id = PlaylistId::SpotifyPublic(PLAYLIST.into());
    for fault in ["private_exit_error", "private_trailing"] {
        let (_dir, reader) = public_fixture(0, fault, Duration::from_secs(5));
        assert_eq!(
            reader.list(&id, &AtomicBool::new(false), |_| {}),
            Err(SpotifyError::IncompleteImport),
        );
    }
}

#[test]
fn public_reader_preserves_order_and_counts_every_position() {
    let id = PlaylistId::SpotifyPublic(PLAYLIST.into());
    for (size, unique, unavailable, duplicates) in [
        (0, 0, 0, 0),
        (1, 1, 0, 0),
        (99, 97, 2, 0),
        (100, 98, 2, 0),
        (101, 98, 2, 1),
        (1201, 1198, 2, 1),
    ] {
        let (_dir, reader) = public_fixture(size, "", Duration::from_secs(5));
        let mut progress = Vec::new();
        let listing = reader
            .list(&id, &AtomicBool::new(false), |n| progress.push(n))
            .unwrap();
        assert_eq!(progress, (1..=size).collect::<Vec<_>>());
        assert_eq!(listing.id, id);
        assert_eq!(listing.title, "Danh s\u{e1}ch th\u{1eed}");
        assert_eq!(listing.unavailable, unavailable);
        assert_eq!(listing.duplicates, duplicates);
        let ids: Vec<_> = listing
            .tracks
            .iter()
            .map(|track| track.id.clone())
            .collect();
        assert_eq!(
            ids,
            (1..=size)
                .filter(|i| !matches!(i, 49 | 50 | 101))
                .map(|i| TrackId::Spotify(format!("track{i:017}")))
                .collect::<Vec<_>>()
        );
        assert_eq!(listing.tracks.len(), unique);
        if let Some(track) = listing.tracks.first() {
            assert_eq!(track.title, "B\u{e0}i th\u{1eed} 1");
            assert_eq!(track.artists, ["Ngh\u{1ec7} s\u{129}, A", "B"]);
            assert_eq!(track.duration_ms, Some(12_345));
        }
    }
}

#[test]
fn public_reader_refuses_incomplete_or_inconsistent_output() {
    let id = PlaylistId::Spotify(PLAYLIST.into());
    for fault in [
        "short",
        "truncated",
        "bad_total",
        "bad_position",
        "wrong_id",
        "missing_end",
        "not_ended",
        "after_end",
        "page_error",
        "exit_error",
        "missing_revision",
        "overlong",
        "unterminated_end",
    ] {
        let (_dir, reader) = public_fixture(101, fault, Duration::from_secs(5));
        assert_eq!(
            reader.list(&id, &AtomicBool::new(false), |_| {}),
            Err(SpotifyError::IncompleteImport),
            "{fault}"
        );
    }
    let (_dir, reader) = public_fixture(101, "changed", Duration::from_secs(5));
    assert_eq!(
        reader.list(&id, &AtomicBool::new(false), |_| {}),
        Err(SpotifyError::ChangedSnapshot)
    );
}

#[test]
fn public_reader_timeout_interrupts_an_unresponsive_worker() {
    let (_dir, reader) = public_fixture(101, "hang", Duration::from_secs(2));
    let started = Instant::now();
    let mut rows = 0;
    assert_eq!(
        reader.list(
            &PlaylistId::Spotify(PLAYLIST.into()),
            &AtomicBool::new(false),
            |n| rows = n
        ),
        Err(SpotifyError::IncompleteImport)
    );
    assert_eq!(rows, 100);
    assert!(started.elapsed() < Duration::from_secs(5));
}

#[test]
fn public_reader_cancels_after_last_row_and_allows_retry() {
    let (_dir, reader) = public_fixture(1, "hang_after_end", Duration::from_secs(8));
    let id = PlaylistId::Spotify(PLAYLIST.into());
    let cancel = AtomicBool::new(false);
    let started = Instant::now();
    assert_eq!(
        reader.list(&id, &cancel, |_| cancel.store(true, Ordering::Release)),
        Err(SpotifyError::Cancelled)
    );
    assert!(started.elapsed() < Duration::from_secs(5));
    let (_dir, reader) = public_fixture(1, "", Duration::from_secs(5));
    assert_eq!(
        reader
            .list(&id, &AtomicBool::new(false), |_| {})
            .unwrap()
            .tracks
            .len(),
        1
    );
}

#[test]
fn public_reader_rejects_invalid_playlist_ids_before_startup() {
    let (_dir, reader) = public_fixture(1, "", Duration::ZERO);
    for id in [
        PlaylistId::Favourites,
        PlaylistId::Spotify("--option".into()),
        PlaylistId::Spotify("tooShort".into()),
    ] {
        assert_eq!(
            reader.list(&id, &AtomicBool::new(false), |_| {}),
            Err(SpotifyError::InvalidPlaylist)
        );
    }
}

fn public_live_worker(source: &str) -> (tempfile::TempDir, SpotifyPublicReader) {
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("public worker.py");
    std::fs::write(&script, source).unwrap();
    let python = std::env::var_os("YOURANDY_TEST_PYTHON")
        .map_or_else(|| PathBuf::from("python.exe"), PathBuf::from);
    (
        dir,
        SpotifyPublicReader::live(python, script, Duration::from_secs(5)),
    )
}

#[test]
fn public_reader_passes_explicit_live_mode_and_rejects_account_scope() {
    let (_dir, reader) = public_live_worker(
        r#"
import json, sys
assert sys.argv[1:] == ["37i9dQZF1DXcBWIGoYBM5M", "--live"]
print(json.dumps(dict(type="header", id=sys.argv[1], title="Live", revision="first", total=0)))
print(json.dumps(dict(type="end", id=sys.argv[1], revision="second", rows=0, ended=True)))
"#,
    );
    assert_eq!(
        reader.list(
            &PlaylistId::SpotifyPublic(PLAYLIST.into()),
            &AtomicBool::new(false),
            |_| {}
        ),
        Err(SpotifyError::ChangedSnapshot)
    );
    assert_eq!(
        reader.list(
            &PlaylistId::Spotify(PLAYLIST.into()),
            &AtomicBool::new(false),
            |_| {}
        ),
        Err(SpotifyError::InvalidPlaylist)
    );
}

#[test]
fn public_reader_only_reports_valid_terminal_errors_after_progress() {
    let (_dir, reader) = public_live_worker(
        r#"
import json, sys
playlist = sys.argv[1]
mode = playlist[0]
total = 100 if mode in "CF" else 151
print(json.dumps(dict(type="header", id=playlist, title="Live", revision="first", total=total)))
for position in range(1, 101):
    print(json.dumps(dict(type="item", position=position, kind="removed", artists=[])))
kind, retry_after = (
    ("network", None) if mode in "NT" else ("private", None) if mode == "P"
    else ("network", 17) if mode == "M" else ("changed_snapshot", None) if mode in "CE"
    else ("rate_limited", 17)
)
print(json.dumps(dict(type="error", kind=kind, retry_after=retry_after)))
if mode == "T":
    print("trailing junk")
if mode == "X":
    sys.exit(1)
"#,
    );
    for (mode, expected) in [
        (
            "R",
            SpotifyError::RateLimited {
                retry_after: Some(17),
            },
        ),
        (
            "F",
            SpotifyError::RateLimited {
                retry_after: Some(17),
            },
        ),
        ("N", SpotifyError::Network),
        ("C", SpotifyError::ChangedSnapshot),
        ("E", SpotifyError::IncompleteImport),
        ("M", SpotifyError::IncompleteImport),
        ("T", SpotifyError::IncompleteImport),
        ("X", SpotifyError::IncompleteImport),
        ("P", SpotifyError::IncompleteImport),
    ] {
        let mut progress = 0;
        let id = PlaylistId::SpotifyPublic(mode.repeat(22));
        assert_eq!(
            reader.list(&id, &AtomicBool::new(false), |position| progress = position),
            Err(expected),
            "{mode}"
        );
        if matches!(mode, "R" | "F") {
            assert_eq!(progress, 100);
        }
    }
}

#[test]
fn public_reader_reports_local_runtime_setup_failure() {
    let (dir, reader) =
        public_live_worker(r#"print('{"type":"error","kind":"unavailable","retry_after":null}')"#);
    let id = PlaylistId::SpotifyPublic(PLAYLIST.into());
    assert_eq!(
        reader.list(&id, &AtomicBool::new(false), |_| {}),
        Err(SpotifyError::PublicReaderUnavailable)
    );
    let reader = SpotifyPublicReader::live(
        dir.path().join("missing interpreter.exe"),
        dir.path().join("public worker.py"),
        Duration::from_secs(5),
    );
    assert_eq!(
        reader.list(&id, &AtomicBool::new(false), |_| {}),
        Err(SpotifyError::PublicReaderUnavailable)
    );
    let reader = SpotifyPublicReader::live(
        PathBuf::from("python.exe"),
        dir.path().join("missing worker.py"),
        Duration::from_secs(5),
    );
    assert_eq!(
        reader.list(&id, &AtomicBool::new(false), |_| {}),
        Err(SpotifyError::PublicReaderUnavailable)
    );
}

#[derive(Default)]
struct Credentials(Mutex<Option<String>>);

impl RefreshTokenStore for Credentials {
    fn load(&self) -> Result<Option<String>, SpotifyError> {
        Ok(self.0.lock().unwrap().clone())
    }

    fn save(&self, token: &str) -> Result<(), SpotifyError> {
        *self.0.lock().unwrap() = Some(token.to_owned());
        Ok(())
    }

    fn clear(&self) -> Result<(), SpotifyError> {
        self.0.lock().unwrap().take();
        Ok(())
    }
}

struct Reply {
    path: String,
    status: u16,
    body: Value,
    expected_header: Option<&'static str>,
    expected_body: Option<&'static str>,
    retry_after: Option<u64>,
    received: Option<mpsc::Sender<()>>,
    release: Option<mpsc::Receiver<()>>,
}

impl Reply {
    fn json(path: impl Into<String>, status: u16, body: Value) -> Self {
        Self {
            path: path.into(),
            status,
            body,
            expected_header: None,
            expected_body: None,
            retry_after: None,
            received: None,
            release: None,
        }
    }

    fn metadata(name: &str, snapshot_id: &str) -> Self {
        Self::json(META, 200, json!({"name": name, "snapshot_id": snapshot_id}))
    }

    fn first(items: Vec<Value>, total: usize, next: Option<Url>) -> Self {
        Self::page(0, items, total, next)
    }

    fn page(offset: usize, items: Vec<Value>, total: usize, next: Option<Url>) -> Self {
        Self::json(
            format!("{ITEMS}?limit=50&offset={offset}&additional_types=track%2Cepisode"),
            200,
            json!({"items": items, "offset": offset, "total": total, "next": next.map(|url| url.to_string())}),
        )
    }

    fn refresh(access_token: &str, refresh_token: &str) -> Self {
        let mut reply = Self::json(
            "/api/token",
            200,
            json!({
                "access_token": access_token,
                "refresh_token": refresh_token,
            }),
        );
        reply.expected_body = Some("grant_type=refresh_token");
        reply
    }
}

struct Fixture {
    origin: Url,
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl Fixture {
    fn start(script: impl FnOnce(&Url) -> Vec<Reply>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let origin = Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
        let mut replies = VecDeque::from(script(&origin));
        let stop = Arc::new(AtomicBool::new(false));
        let worker_stop = stop.clone();
        let worker = thread::spawn(move || {
            while !worker_stop.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((socket, _)) => {
                        respond(socket, replies.pop_front().expect("unexpected request"))
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(error) => panic!("could not accept fixture connection: {error}"),
                }
            }
            assert!(
                replies.is_empty(),
                "{} expected request(s) missing",
                replies.len()
            );
        });
        Self {
            origin,
            stop,
            worker: Some(worker),
        }
    }

    fn auth(&self, refresh_token: Option<&str>) -> (SpotifyAuth, Arc<Credentials>) {
        let credentials = Arc::new(Credentials(Mutex::new(refresh_token.map(str::to_owned))));
        let auth = SpotifyAuth::with_accounts_origin(
            "registered-public-client".to_owned(),
            0,
            self.origin.clone(),
            credentials.clone(),
        )
        .unwrap();
        (auth, credentials)
    }

    fn catalog(&self) -> SpotifyCatalog {
        SpotifyCatalog::with_api_origin(self.auth(Some("seed-refresh")).0, self.origin.clone())
            .unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let result = self.worker.take().unwrap().join();
        if !thread::panicking() {
            result.unwrap();
        }
    }
}

fn respond(mut socket: TcpStream, reply: Reply) {
    socket.set_nonblocking(false).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut request = BufReader::new(socket.try_clone().unwrap());
    let mut line = String::new();
    request.read_line(&mut line).unwrap();
    assert_eq!(line.split_whitespace().nth(1), Some(reply.path.as_str()));
    let mut headers = String::new();
    loop {
        line.clear();
        request.read_line(&mut line).unwrap();
        if line == "\r\n" || line.is_empty() {
            break;
        }
        headers.push_str(&line);
    }
    if let Some(header) = reply.expected_header {
        assert!(headers.lines().any(|line| line == header));
    }
    if let Some(expected_body) = reply.expected_body {
        let length: usize = headers
            .lines()
            .find_map(|line| line.strip_prefix("content-length: "))
            .unwrap()
            .parse()
            .unwrap();
        let mut body = vec![0; length];
        request.read_exact(&mut body).unwrap();
        assert!(String::from_utf8(body).unwrap().contains(expected_body));
    }
    if let Some(received) = reply.received {
        received.send(()).unwrap();
    }
    if let Some(release) = reply.release {
        release.recv_timeout(Duration::from_secs(5)).unwrap();
    }

    let body = reply.body.to_string();
    let retry_after = reply
        .retry_after
        .map(|seconds| format!("Retry-After: {seconds}\r\n"))
        .unwrap_or_default();
    let _ = write!(socket,
        "HTTP/1.1 {} Fixture\r\nContent-Type: application/json\r\nContent-Length: {}\r\n{retry_after}Connection: close\r\n\r\n{body}",
        reply.status, body.len(),
    );
}

fn playlist() -> PlaylistId {
    PlaylistId::Spotify(PLAYLIST.to_owned())
}

fn track(id: &str) -> Value {
    json!({"is_local": false, "item": {
        "id": id, "type": "track", "name": id,
        "duration_ms": 180000, "artists": [{"name": "Example artist"}]
    }})
}

fn next_page(origin: &Url, offset: usize) -> Url {
    origin
        .join(&format!(
            "{ITEMS}?limit=50&offset={offset}&additional_types=track%2Cepisode"
        ))
        .unwrap()
}

#[test]
fn account_bound_import_reads_all_three_thousand_tracks_under_the_stable_account_identifier() {
    const TRACKS: usize = 3_000;
    const PAGE: usize = 50;
    let fixture = Fixture::start(|origin| {
        let mut account = Reply::json(
            "/v1/me",
            200,
            json!({"account_id": "stable-id", "id": "changeable-id"}),
        );
        account.expected_header = Some("authorization: Bearer access");
        let mut replies = vec![
            Reply::refresh("access", "rotated"),
            account,
            Reply::metadata("Owned playlist", "original"),
        ];
        for offset in (0..TRACKS).step_by(PAGE) {
            let next = offset + PAGE;
            replies.push(Reply::page(
                offset,
                (offset..next)
                    .map(|index| track(&format!("song{index}")))
                    .collect(),
                TRACKS,
                (next < TRACKS).then(|| next_page(origin, next)),
            ));
        }
        replies.push(Reply::metadata("Owned playlist", "original"));
        replies
    });
    let (account, listing) = fixture
        .catalog()
        .list_for_account(
            &parse_playlist(&format!("https://open.spotify.com/playlist/{PLAYLIST}")).unwrap(),
            &AtomicBool::new(false),
            |_| {},
        )
        .unwrap();
    assert_eq!(account, "stable-id");
    assert_eq!(listing.id, playlist());
    assert_eq!(listing.tracks.len(), TRACKS);
    assert_eq!(
        listing.tracks.last().unwrap().id,
        TrackId::Spotify("song2999".into())
    );
}

#[test]
fn accepts_spotify_playlist_and_album_share_urls() {
    for path in [
        format!("playlist/{PLAYLIST}?si=example"),
        format!("intl-th/playlist/{PLAYLIST}?si=example"),
    ] {
        assert_eq!(
            parse_playlist(&format!("https://open.spotify.com/{path}")).unwrap(),
            PlaylistId::SpotifyPublic(PLAYLIST.into())
        );
    }
    assert!(parse_playlist(&format!("https://open.spotify.com/album/{PLAYLIST}")).is_ok());
    for kind in ["track", "artist"] {
        assert!(parse_playlist(&format!("https://open.spotify.com/{kind}/{PLAYLIST}")).is_err());
    }
}

#[test]
fn imports_all_raw_slots_and_keeps_only_unique_playable_tracks() {
    let fixture = Fixture::start(|origin| {
        vec![
            Reply::refresh("access", "rotated"),
            Reply::metadata("Owned playlist", "original"),
            Reply::first(
                vec![
                    track("a"),
                    track("b"),
                    json!(null),
                    json!({"is_local": true, "item": track("local")["item"]}),
                    json!({"item": {"id": "podcast", "type": "episode", "name": "Episode"}}),
                    json!({"item": {"type": "track", "name": "Missing ID"}}),
                    json!({"item": null}),
                ],
                9,
                Some(next_page(origin, 7)),
            ),
            Reply::page(7, vec![track("a"), track("last")], 9, None),
            Reply::metadata("Owned playlist", "original"),
        ]
    });
    let mut progress = Vec::new();
    let listing = fixture
        .catalog()
        .list(&playlist(), &AtomicBool::new(false), |raw| {
            progress.push(raw)
        })
        .unwrap();
    assert_eq!(listing.title, "Owned playlist");
    assert_eq!(listing.unavailable, 5);
    assert_eq!(progress, [7, 9]);
    assert_eq!(
        listing
            .tracks
            .iter()
            .map(|track| &track.id)
            .collect::<Vec<_>>(),
        [
            &TrackId::Spotify("a".into()),
            &TrackId::Spotify("b".into()),
            &TrackId::Spotify("last".into()),
        ]
    );
    let track = &listing.tracks[2];
    assert_eq!(track.artists, ["Example artist"]);
    assert_eq!(track.duration_ms, Some(180000));
}

#[test]
fn imports_an_empty_authorized_collaborative_playlist() {
    let fixture = Fixture::start(|_| {
        vec![
            Reply::refresh("access", "rotated"),
            Reply::metadata("Collaborative playlist", "original"),
            Reply::first(Vec::new(), 0, None),
            Reply::metadata("Collaborative playlist", "original"),
        ]
    });
    let listing = fixture
        .catalog()
        .list(&playlist(), &AtomicBool::new(false), |_| ())
        .unwrap();
    assert!(listing.tracks.is_empty());
    assert_eq!(listing.unavailable, 0);
}

#[test]
fn preserves_the_active_queue_when_access_is_denied() {
    let fixture = Fixture::start(|_| {
        vec![
            Reply::refresh("access", "rotated"),
            Reply::metadata("Unrelated public playlist", "original"),
            Reply::json(
                format!("{ITEMS}?limit=50&offset=0&additional_types=track%2Cepisode"),
                403,
                json!({}),
            ),
        ]
    });
    let mut active = vec![TrackId::Spotify("original".into())];
    let result = fixture
        .catalog()
        .list(&playlist(), &AtomicBool::new(false), |_| ());
    match result {
        Ok(listing) => active = listing.tracks.into_iter().map(|track| track.id).collect(),
        Err(error) => assert!(matches!(error, SpotifyError::AccessDenied)),
    }
    assert_eq!(active, [TrackId::Spotify("original".into())]);
}

#[test]
fn discards_valid_initial_pages_if_the_final_page_fails() {
    let fixture = Fixture::start(|origin| {
        vec![
            Reply::refresh("access", "rotated"),
            Reply::metadata("Playlist", "original"),
            Reply::first(vec![track("a")], 2, Some(next_page(origin, 1))),
            Reply::json(
                format!("{ITEMS}?limit=50&offset=1&additional_types=track%2Cepisode"),
                500,
                json!({}),
            ),
        ]
    });
    let result = fixture
        .catalog()
        .list(&playlist(), &AtomicBool::new(false), |_| ());
    assert!(matches!(result, Err(SpotifyError::IncompleteImport)));
}

#[test]
fn requires_the_advertised_total_and_contiguous_offsets() {
    let wrong_offset = Fixture::start(|origin| {
        let mut page = Reply::page(1, vec![track("b")], 2, None);
        page.body["offset"] = json!(0);
        vec![
            Reply::refresh("access", "rotated"),
            Reply::metadata("Playlist", "original"),
            Reply::first(vec![track("a")], 2, Some(next_page(origin, 1))),
            page,
        ]
    });
    let missing_slots = Fixture::start(|_| {
        vec![
            Reply::refresh("access", "rotated"),
            Reply::metadata("Playlist", "original"),
            Reply::first(vec![track("a")], 2, None),
        ]
    });
    for fixture in [&wrong_offset, &missing_slots] {
        let result = fixture
            .catalog()
            .list(&playlist(), &AtomicBool::new(false), |_| ());
        assert!(matches!(result, Err(SpotifyError::IncompleteImport)));
    }
}

#[test]
fn rejects_repeated_and_foreign_continuations() {
    let repeated = Fixture::start(|origin| {
        vec![
            Reply::refresh("access", "rotated"),
            Reply::metadata("Playlist", "original"),
            Reply::first(vec![track("a")], 2, Some(next_page(origin, 0))),
        ]
    });
    let foreign = Fixture::start(|_| {
        vec![
            Reply::refresh("access", "rotated"),
            Reply::metadata("Playlist", "original"),
            Reply::first(
                vec![track("a")],
                2,
                Some(Url::parse("http://127.0.0.1:1/other").unwrap()),
            ),
        ]
    });
    for fixture in [&repeated, &foreign] {
        let result = fixture
            .catalog()
            .list(&playlist(), &AtomicBool::new(false), |_| ());
        assert!(matches!(result, Err(SpotifyError::IncompleteImport)));
    }
}

#[test]
fn rejects_a_playlist_that_changed_between_snapshot_checks() {
    let fixture = Fixture::start(|_| {
        vec![
            Reply::refresh("access", "rotated"),
            Reply::metadata("Playlist", "original"),
            Reply::first(vec![track("a")], 1, None),
            Reply::metadata("Playlist", "changed"),
        ]
    });
    let result = fixture
        .catalog()
        .list(&playlist(), &AtomicBool::new(false), |_| ());
    assert!(matches!(result, Err(SpotifyError::ChangedSnapshot)));
}

#[test]
fn refreshes_expired_authorization_and_retries_the_request_once() {
    let fixture = Fixture::start(|_| {
        let mut expired = Reply::json(META, 401, json!({}));
        expired.expected_header = Some("authorization: Bearer expired");
        let mut valid = Reply::metadata("Playlist", "snapshot");
        valid.expected_header = Some("authorization: Bearer fresh");
        vec![
            Reply::refresh("expired", "rotated-once"),
            expired,
            Reply::refresh("fresh", "rotated-again"),
            valid,
            Reply::first(vec![track("a")], 1, None),
            Reply::metadata("Playlist", "snapshot"),
        ]
    });
    assert!(fixture
        .catalog()
        .list(&playlist(), &AtomicBool::new(false), |_| ())
        .is_ok());
}

#[test]
fn cancels_during_retry_after_wait() {
    let (received_tx, received_rx) = mpsc::channel();
    let fixture = Fixture::start(|_| {
        let mut rate_limit = Reply::json(META, 429, json!({}));
        rate_limit.retry_after = Some(120);
        rate_limit.received = Some(received_tx);
        vec![Reply::refresh("access", "rotated"), rate_limit]
    });
    let catalog = fixture.catalog();
    let cancel = AtomicBool::new(false);
    thread::scope(|scope| {
        let worker = scope.spawn(|| catalog.list(&playlist(), &cancel, |_| ()));
        received_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        thread::sleep(Duration::from_millis(100));
        let start = Instant::now();
        cancel.store(true, Ordering::Release);
        assert!(matches!(
            worker.join().unwrap(),
            Err(SpotifyError::Cancelled)
        ));
        assert!(start.elapsed() < Duration::from_secs(2));
    });
}

#[test]
fn retries_a_rate_limit_after_the_advertised_wait() {
    let fixture = Fixture::start(|_| {
        let mut rate_limit = Reply::json(META, 429, json!({}));
        rate_limit.retry_after = Some(0);
        vec![
            Reply::refresh("access", "rotated"),
            rate_limit,
            Reply::metadata("Playlist", "snapshot"),
            Reply::first(vec![track("a")], 1, None),
            Reply::metadata("Playlist", "snapshot"),
        ]
    });
    assert!(fixture
        .catalog()
        .list(&playlist(), &AtomicBool::new(false), |_| ())
        .is_ok());
}

#[test]
fn disconnect_aborts_a_pending_refresh_and_rejects_its_late_credentials() {
    let (received_tx, received_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let fixture = Fixture::start(|_| {
        let mut pending = Reply::refresh("late-access", "late-refresh");
        pending.received = Some(received_tx);
        pending.release = Some(release_rx);
        vec![pending]
    });
    let (auth, credentials) = fixture.auth(Some("seed-refresh"));
    let catalog = SpotifyCatalog::with_api_origin(auth.clone(), fixture.origin.clone()).unwrap();
    thread::scope(|scope| {
        let (finished_tx, finished_rx) = mpsc::channel();
        let catalog = &catalog;
        scope.spawn(move || {
            let result = catalog.list(&playlist(), &AtomicBool::new(false), |_| ());
            finished_tx.send(result).unwrap();
        });
        received_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        auth.disconnect().unwrap();
        let result = finished_rx.recv_timeout(Duration::from_secs(2));
        release_tx.send(()).unwrap();
        assert!(matches!(result.unwrap(), Err(SpotifyError::Cancelled)));
    });
    assert!(credentials.load().unwrap().is_none());
    let result = catalog.list(&playlist(), &AtomicBool::new(false), |_| ());
    assert!(matches!(result, Err(SpotifyError::ConsentRequired)));
}

#[test]
fn disconnect_clears_credentials_and_the_saved_recording() {
    use yourandy::catalog::{Listing, Track, VideoId};
    use yourandy::store::{Store, StoredMatch};

    let fixture = Fixture::start(|_| vec![]);
    let (auth, credentials) = fixture.auth(Some("refresh"));
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("session.sqlite");
    let mut store = Store::open(&path).unwrap();
    let id = TrackId::Spotify("track".into());
    store
        .save_listing(&Listing {
            id: playlist(),
            title: "Playlist".into(),
            tracks: vec![Track {
                id: id.clone(),
                title: "Title".into(),
                artists: vec![],
                duration_ms: None,
            }],
            unavailable: 0,
            duplicates: 0,
        })
        .unwrap();
    store
        .save_recording_match(
            "account",
            &id,
            &StoredMatch::Manual(VideoId("abcdefghijk".into())),
        )
        .unwrap();
    auth.disconnect_account(&mut store, "account").unwrap();
    drop(store);
    assert!(credentials.load().unwrap().is_none());
    assert!(Store::open(&path)
        .unwrap()
        .recording_match("account", &id)
        .unwrap()
        .is_none());
}

#[test]
fn verifies_loopback_state_before_exchanging_an_authorization_code() {
    let fixture = Fixture::start(|_| vec![]);
    let (auth, credentials) = fixture.auth(None);
    let result = auth.connect_with_browser(&AtomicBool::new(false), |authorization| {
        let fields: std::collections::HashMap<_, _> = authorization.query_pairs().collect();
        assert_eq!(fields["response_type"], "code");
        assert_eq!(fields["code_challenge_method"], "S256");
        assert_eq!(fields["code_challenge"].len(), 43);
        assert!(fields["state"].len() >= 32);
        let callback = Url::parse(&fields["redirect_uri"]).unwrap();
        assert_eq!(callback.host_str(), Some("127.0.0.1"));
        send_callback(callback, "wrong-state");
        Ok(())
    });
    assert!(matches!(result, Err(SpotifyError::InvalidAuthorization)));
    assert!(credentials.load().unwrap().is_none());
}

#[test]
fn exchanges_the_authorization_code_and_uses_the_access_token_in_memory() {
    let fixture = Fixture::start(|_| {
        let mut exchange = Reply::json(
            "/api/token",
            200,
            json!({
                "access_token": "access", "refresh_token": "refresh"
            }),
        );
        exchange.expected_body = Some("code=callback-code");
        let mut metadata = Reply::metadata("Playlist", "snapshot");
        metadata.expected_header = Some("authorization: Bearer access");
        vec![
            exchange,
            metadata,
            Reply::first(vec![], 0, None),
            Reply::metadata("Playlist", "snapshot"),
        ]
    });
    let (auth, credentials) = fixture.auth(None);
    auth.connect_with_browser(&AtomicBool::new(false), |authorization| {
        let fields: std::collections::HashMap<_, _> = authorization.query_pairs().collect();
        assert_eq!(
            fields["scope"],
            "playlist-read-private playlist-read-collaborative"
        );
        let callback = Url::parse(&fields["redirect_uri"]).unwrap();
        send_callback(callback, &fields["state"]);
        Ok(())
    })
    .unwrap();
    let catalog = SpotifyCatalog::with_api_origin(auth, fixture.origin.clone()).unwrap();
    assert!(catalog
        .list(&playlist(), &AtomicBool::new(false), |_| ())
        .is_ok());
    assert_eq!(credentials.load().unwrap().as_deref(), Some("refresh"));
}

fn send_callback(callback: Url, state: &str) {
    let mut stream = TcpStream::connect(("127.0.0.1", callback.port().unwrap())).unwrap();
    write!(
        stream,
        "GET {}?code=callback-code&state={state} HTTP/1.1\r\nHost: {}\r\n\r\n",
        callback.path(),
        &callback[url::Position::BeforeHost..url::Position::AfterPort]
    )
    .unwrap();
}
