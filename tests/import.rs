use std::{
    path::PathBuf,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};
use yourandy::{
    catalog::*,
    source::{Source, SourceError},
};

const P: &str = "PLcatalog_fixture";
fn p() -> PlaylistId {
    PlaylistId::YouTube(P.into())
}
fn track(n: usize) -> Track {
    Track {
        id: TrackId::YouTube(VideoId(format!("{n:011}"))),
        title: "Same title".into(),
        duration_ms: None,
        artists: vec![],
    }
}
#[test]
fn finite_links_and_provider_namespaces() {
    for input in [
        P,
        &format!("https://www.youtube.com/watch?v=123&list={P}"),
        &format!("https://music.youtube.com/playlist?list={P}"),
        &format!("https://youtu.be/aaaaaaaaaaa?list={P}"),
    ] {
        assert_eq!(parse_playlist(input).unwrap(), p());
    }
    for bad in [
        "",
        "https://example.com/playlist?list=PLabc",
        "https://youtube.com/watch?v=aaaaaaaaaaa",
        "https://youtube.com.evil.com/playlist?list=PLabc",
        "https://youtube.com/playlist?list=RDabc",
        "https://open.spotify.com/track/123",
        "PL/foo",
        "--exec",
    ] {
        assert!(parse_playlist(bad).is_err(), "{bad}");
    }
}
#[test]
fn spotify_share_links_use_the_public_playlist_identity() {
    let key = "01AAAAAAAAAAAAAAAAAAAA";
    let canonical = format!("https://open.spotify.com/playlist/{key}");
    for link in [
        canonical.clone(),
        format!("https://open.spotify.com/intl-th/playlist/{key}?si=shared"),
    ] {
        let id = parse_playlist(&link).unwrap();
        assert_eq!(id, PlaylistId::SpotifyPublic(key.into()));
        assert_eq!(id.provider_link(), canonical);
    }
    let album = parse_playlist(&format!(
        "https://open.spotify.com/intl-vn/album/{key}?si=abc"
    ))
    .unwrap();
    assert_eq!(
        album.provider_link(),
        format!("https://open.spotify.com/album/{key}")
    );
    assert_ne!(album, parse_playlist(&canonical).unwrap());
    assert_eq!(parse_playlist(&album.provider_link()).unwrap(), album);
    for kind in ["artist", "track"] {
        assert!(parse_playlist(&format!("https://open.spotify.com/{kind}/{key}")).is_err());
    }
    assert_eq!(
        parse_playlist(key).unwrap(),
        PlaylistId::YouTube(key.into())
    );
}

#[test]
fn every_selected_listing_must_finish_before_merge() {
    let q = PlaylistId::YouTube("PLq".into());
    let first = Listing {
        id: p(),
        title: "first".into(),
        tracks: (0..6000).map(track).collect(),
        unavailable: 1,
        duplicates: 0,
    };
    let mut last = Listing {
        id: q.clone(),
        title: "second".into(),
        tracks: (4000..10000).map(track).collect(),
        unavailable: 0,
        duplicates: 0,
    };
    let selection = [p(), q, p()];
    assert!(merge_complete(&selection, std::slice::from_ref(&first)).is_err());
    assert_eq!(
        merge_complete(&selection, &[last.clone(), first.clone()]).unwrap(),
        (0..10000).map(track).collect::<Vec<_>>()
    );
    last.tracks.clear();
    assert_eq!(
        merge_complete(&selection, &[last.clone(), first])
            .unwrap()
            .len(),
        6000
    );
    assert!(merge_complete(&[last.id.clone()], &[last]).is_err());
}
fn fixture(script: &str) -> (tempfile::TempDir, Source) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("worker.ps1");
    std::fs::write(&path, script).unwrap();
    let exe = PathBuf::from(std::env::var_os("SystemRoot").unwrap())
        .join("System32/WindowsPowerShell/v1.0/powershell.exe");
    (
        dir,
        Source::with_prefix(
            exe,
            vec![
                "-NoProfile".into(),
                "-ExecutionPolicy".into(),
                "Bypass".into(),
                "-File".into(),
                path.to_str().unwrap().into(),
            ],
        ),
    )
}
const ENTRY: &str = r#"'{"id":"aaaaaaaaaaa","title":"one","duration":5,"playlist_count":2}'
'{"id":"bbbbbbbbbbb","title":"[Private video]","availability":"private"}'"#;
const END: &str = r#"'{"end":{"id":"PLcatalog_fixture","title":"fixture","playlist_count":2}}'"#;
#[test]
fn staged_worker_output_requires_valid_completion_and_supports_retry() {
    for tail in [
        "exit 1",
        "[Console]::Error.WriteLine('WARNING: Incomplete data received')",
        "",
        r#"'{"end":{"id":"PLcatalog_fixture","title":"fixture","playlist_count":9}}'"#,
    ] {
        let (_dir, src) = fixture(&format!("{ENTRY}\n{tail}"));
        assert!(
            src.list(&p(), &AtomicBool::new(false), |_| {}).is_err(),
            "{tail}"
        );
    }
    let (_dir, src) = fixture(&format!("{ENTRY}\n{END}"));
    let mut seen = vec![];
    let got = src
        .list(&p(), &AtomicBool::new(false), |n| seen.push(n))
        .unwrap();
    assert_eq!(
        (got.title.as_str(), got.tracks.len(), got.unavailable),
        ("fixture", 1, 1)
    );
    assert_eq!(seen, [1, 2]);
    let (_dir, src) =
        fixture(r#"'{"end":{"id":"PLcatalog_fixture","title":"empty","playlist_count":0}}'"#);
    assert!(src
        .list(&p(), &AtomicBool::new(false), |_| {})
        .unwrap()
        .tracks
        .is_empty());
}
#[test]
fn an_untitled_row_counts_as_unavailable_but_a_bad_id_still_fails() {
    // YouTube lists some private videos with only an ID (seen in a real playlist, 2026-12-06).
    let untitled = r#"'{"id":"aaaaaaaaaaa","title":"one","duration":5,"playlist_count":2}'
'{"id":"ldQpXSarG68","playlist_count":2}'"#;
    let (_dir, src) = fixture(&format!("{untitled}\n{END}"));
    let got = src.list(&p(), &AtomicBool::new(false), |_| {}).unwrap();
    assert_eq!((got.tracks.len(), got.unavailable), (1, 1));

    let bad_id = r#"'{"id":"aaaaaaaaaaa","title":"one","duration":5,"playlist_count":2}'
'{"id":"short","playlist_count":2}'"#;
    let (_dir, src) = fixture(&format!("{bad_id}\n{END}"));
    assert!(src.list(&p(), &AtomicBool::new(false), |_| {}).is_err());
}

#[test]
fn cancellation_reaps_a_worker_with_live_descendants() {
    let (dir,src)=fixture("$child = Start-Process -FilePath powershell -WindowStyle Hidden -ArgumentList '-NoProfile','-Command','Start-Sleep 60' -PassThru\n[IO.File]::WriteAllText((Join-Path $PSScriptRoot 'pid'),[string]$child.Id)\nStart-Sleep 60");
    let cancel = AtomicBool::new(false);
    std::thread::scope(|s| {
        let worker = s.spawn(|| src.list(&p(), &cancel, |_| {}));
        let start = Instant::now();
        let pidfile = dir.path().join("pid");
        while !pidfile.exists() && start.elapsed() < Duration::from_secs(15) {
            std::thread::sleep(Duration::from_millis(20));
        }
        cancel.store(true, Ordering::Release);
        assert!(matches!(
            worker.join().unwrap(),
            Err(SourceError::Cancelled)
        ));
        let pid = std::fs::read_to_string(pidfile)
            .unwrap()
            .parse::<u32>()
            .unwrap();
        use windows_sys::Win32::{
            Foundation::{CloseHandle, WAIT_OBJECT_0},
            System::Threading::{OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE},
        };
        unsafe {
            let h = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
            if !h.is_null() {
                let state = WaitForSingleObject(h, 3000);
                CloseHandle(h);
                assert_eq!(state, WAIT_OBJECT_0);
            }
        }
    });
}

#[test]
fn playback_waits_for_import_and_cancelled_waiters_never_launch() {
    let (dir, source) = fixture(&format!(
        r#"
if ($args -contains '--dump-json') {{
    [IO.File]::AppendAllText((Join-Path $PSScriptRoot 'playback'), $args[-1])
    if (-not (Test-Path (Join-Path $PSScriptRoot 'import-ended'))) {{ exit 1 }}
    [Console]::Error.WriteLine('ERROR: Requested format is not available')
    exit 1
}}
{ENTRY}
{END}
"#
    ));
    let cancel = AtomicBool::new(false);
    let active = source.clone();
    let obsolete = source.clone();
    let (started, ready) = std::sync::mpsc::channel();
    let (release, released) = std::sync::mpsc::channel();
    let (stopped, stopped_rx) = std::sync::mpsc::channel();
    std::thread::scope(|scope| {
        let root = dir.path();
        let import = scope.spawn(move || {
            source.list(&p(), &AtomicBool::new(false), |read| {
                if read == 1 {
                    started.send(()).unwrap();
                    released.recv_timeout(Duration::from_secs(10)).unwrap();
                    std::fs::write(root.join("import-ended"), "").unwrap();
                }
            })
        });
        ready.recv_timeout(Duration::from_secs(10)).unwrap();
        scope.spawn(|| {
            stopped
                .send(obsolete.resolve(&VideoId("AAAAAAAAAAA".into()), &cancel))
                .unwrap()
        });
        let wanted =
            scope.spawn(|| active.resolve(&VideoId("BBBBBBBBBBB".into()), &AtomicBool::new(false)));
        // A competing process on the broken path writes its marker before the import ends.
        let deadline = Instant::now() + Duration::from_secs(2);
        while !root.join("playback").exists() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        cancel.store(true, Ordering::Release);
        let obsolete_result = stopped_rx.recv_timeout(Duration::from_secs(2));
        release.send(()).unwrap();
        assert!(import.join().unwrap().is_ok());
        assert!(matches!(obsolete_result, Ok(Err(SourceError::Cancelled))));
        assert!(matches!(
            wanted.join().unwrap(),
            Err(SourceError::Unsupported(_))
        ));
        assert_eq!(
            std::fs::read_to_string(root.join("playback")).unwrap(),
            "https://www.youtube.com/watch?v=BBBBBBBBBBB"
        );
    });
}

#[test]
fn waiting_playback_goes_before_the_next_import() {
    let (dir, source) = fixture(&format!(
        r#"
$kind = if ($args -contains '--dump-json') {{ 'playback ' }} else {{ 'import ' }}
[IO.File]::AppendAllText((Join-Path $PSScriptRoot 'order'), $kind)
if ($kind -eq 'playback ') {{
    [Console]::Error.WriteLine('ERROR: Requested format is not available')
    exit 1
}}
{ENTRY}
{END}
"#
    ));
    let never = AtomicBool::new(false);
    std::thread::scope(|scope| {
        let mut playback = None;
        source
            .list(&p(), &never, |read| {
                if read == 1 && playback.is_none() {
                    let video = VideoId("AAAAAAAAAAA".into());
                    let (source, never) = (&source, &never);
                    playback = Some(scope.spawn(move || source.resolve(&video, never)));
                    std::thread::sleep(Duration::from_millis(300));
                }
            })
            .unwrap();
        // The owner starts the next queued playlist at once.
        source.list(&p(), &never, |_| {}).unwrap();
        assert!(playback.unwrap().join().unwrap().is_err());
    });
    let order = std::fs::read_to_string(dir.path().join("order")).unwrap();
    assert_eq!(order, "import playback import ");
}

#[test]
fn fatal_network_and_oversized_output_end_the_job_promptly() {
    let (_dir, src) =
        fixture("[Console]::Error.WriteLine('ERROR: Unable to download API page: HTTP Error 429')");
    assert!(matches!(
        src.list(&p(), &AtomicBool::new(false), |_| {}),
        Err(SourceError::Network(_))
    ));
    let (_dir, src) = fixture("[Console]::Error.WriteLine('x' * 50000)\nStart-Sleep -Seconds 6");
    let start = Instant::now();
    assert!(src.list(&p(), &AtomicBool::new(false), |_| {}).is_err());
    assert!(
        start.elapsed() < Duration::from_secs(4),
        "worker remained alive after a reader failed"
    );
}

#[test]
#[ignore = "requires the official yt-dlp binary at YOURANDY_TEST_EXTRACTOR"]
fn real_extractor_prints_flat_rows_and_completion() {
    let exe = PathBuf::from(
        std::env::var_os("YOURANDY_TEST_EXTRACTOR").expect("Set the test extractor path"),
    );
    let dir = tempfile::tempdir().unwrap();
    let plugin = dir.path().join("fixture/yt_dlp_plugins/extractor");
    std::fs::create_dir_all(&plugin).unwrap();
    std::fs::write(plugin.join("fixture.py"),r#"
from yt_dlp.extractor.common import InfoExtractor
class LocalPlaylistIE(InfoExtractor):
    _VALID_URL = r'https://www\.youtube\.com/playlist\?list=(?P<id>PLcatalog_fixture)'
    def _real_extract(self, url):
        item = self.url_result('https://www.youtube.com/watch?v=aaaaaaaaaaa', ie='Youtube', video_id='aaaaaaaaaaa', video_title='Fixture')
        return self.playlist_result([item], self._match_id(url), 'Synthetic playlist')
"#).unwrap();
    let source = Source::with_prefix(
        exe,
        vec![
            "--plugin-dirs".into(),
            dir.path().to_string_lossy().into(),
            "--use-extractors".into(),
            "LocalPlaylist".into(),
        ],
    );
    let got = source.list(&p(), &AtomicBool::new(false), |_| {}).unwrap();
    assert_eq!(
        (got.title.as_str(), got.tracks.len()),
        ("Synthetic playlist", 1)
    );
    assert_eq!(got.tracks[0].title, "Fixture");
}

#[test]
fn successful_page_retry_preserves_the_completed_catalog() {
    let warning="[Console]::Error.WriteLine('WARNING: [youtube:tab] Incomplete data received. Retrying (1/3)...')";
    let (_dir, src) = fixture(&format!("{warning}\n{ENTRY}\n{END}"));
    let rows = src.list(&p(), &AtomicBool::new(false), |_| {}).unwrap();
    assert_eq!(rows.tracks.len() + rows.unavailable, 2);
    let exhausted="[Console]::Error.WriteLine('WARNING: Incomplete data received. Giving up after 3 retries')";
    let (_dir, src) = fixture(&format!("{warning}\n{ENTRY}\n{exhausted}\n{END}"));
    assert!(src.list(&p(), &AtomicBool::new(false), |_| {}).is_err());
}

#[test]
fn finite_music_editorial_lists_and_endless_radio_are_distinct() {
    let id = "RDCLAK5uy_example";
    assert_eq!(
        parse_playlist(&format!("https://music.youtube.com/playlist?list={id}")).unwrap(),
        PlaylistId::YouTube(id.into())
    );
    assert!(parse_playlist("RDAMVMaaaaaaaaaaa").is_err());
}
