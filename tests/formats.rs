use std::sync::atomic::AtomicBool;

use yourandy::catalog::VideoId;
use yourandy::formats::{choose_format, AudioTrack, MediaFormat};
use yourandy::source::{Source, SourceError};

fn aac(id: &str, audio_only: bool, abr: f64) -> MediaFormat {
    MediaFormat {
        id: id.to_owned(),
        playable: true,
        audio_track: AudioTrack::Original,
        audio_codec: Some("mp4a.40.2".to_owned()),
        audio_channels: Some(2),
        audio_bitrate: Some(abr),
        audio_only,
        ..MediaFormat::default()
    }
}

fn pick(formats: &[MediaFormat]) -> &str {
    &formats[choose_format(formats).unwrap()].id
}

#[test]
fn original_playable_audio_wins_over_dubs_and_descriptions() {
    let original = aac("original", true, 128.0);
    let dub = MediaFormat {
        audio_track: AudioTrack::Dubbed,
        ..aac("dub", true, 256.0)
    };
    let description = MediaFormat {
        audio_track: AudioTrack::Description,
        ..aac("description", true, 256.0)
    };
    let unavailable = MediaFormat {
        playable: false,
        ..aac("unavailable", true, 256.0)
    };
    assert_eq!(pick(&[dub, description, unavailable, original]), "original");
}

#[test]
fn equal_audio_prefers_the_audio_only_format() {
    assert_eq!(
        pick(&[aac("muxed", false, 128.0), aac("audio-only", true, 128.0)]),
        "audio-only"
    );
}

#[test]
fn equivalent_muxed_audio_prefers_lower_video_bitrate_before_resolution() {
    let higher_bitrate = MediaFormat {
        video_bitrate: Some(800.0),
        resolution: Some(360),
        ..aac("higher-bitrate", false, 128.0)
    };
    let lower_bitrate = MediaFormat {
        video_bitrate: Some(600.0),
        resolution: Some(480),
        ..aac("lighter-video", false, 128.0)
    };
    assert_eq!(pick(&[higher_bitrate, lower_bitrate]), "lighter-video");
}

#[test]
fn equivalent_muxed_audio_uses_resolution_when_video_bitrate_is_unknown() {
    let lower_resolution = MediaFormat {
        resolution: Some(144),
        ..aac("lower-resolution", false, 128.0)
    };
    let higher_resolution = MediaFormat {
        video_bitrate: Some(400.0),
        resolution: Some(360),
        ..aac("higher-resolution", false, 128.0)
    };
    assert_eq!(
        pick(&[higher_resolution, lower_resolution]),
        "lower-resolution"
    );
}

#[test]
fn better_audio_wins_over_a_low_video_resolution() {
    let lower_audio = MediaFormat {
        resolution: Some(144),
        ..aac("low-resolution", false, 90.0)
    };
    let higher_audio = MediaFormat {
        resolution: Some(720),
        ..aac("better-audio", false, 192.0)
    };
    assert_eq!(pick(&[lower_audio, higher_audio]), "better-audio");
}

#[test]
fn declared_audio_quality_takes_precedence_over_comparable_bitrate() {
    let lower_quality = MediaFormat {
        audio_quality: Some(1.0),
        ..aac("lower-quality", true, 192.0)
    };
    let higher_quality = MediaFormat {
        audio_quality: Some(2.0),
        ..aac("higher-quality", false, 128.0)
    };
    assert_eq!(pick(&[lower_quality, higher_quality]), "higher-quality");
}

#[test]
fn incomplete_bitrate_uses_audio_specific_preference() {
    let lower_rank = MediaFormat {
        audio_preference: Some(2.0),
        ..aac("lower-audio-rank", true, 128.0)
    };
    let higher_rank = MediaFormat {
        audio_preference: Some(3.0),
        audio_bitrate: None,
        ..aac("higher-audio-rank", false, 0.0)
    };
    assert_eq!(pick(&[lower_rank, higher_rank]), "higher-audio-rank");
}

#[test]
fn completely_tied_formats_use_format_id_in_any_input_order() {
    let a = aac("a", true, 128.0);
    let b = aac("b", true, 128.0);
    assert_eq!(pick(&[b.clone(), a.clone()]), "a");
    assert_eq!(pick(&[a, b]), "a");
}

#[test]
fn no_playable_formats_reports_unsupported() {
    let video_only = MediaFormat::default();
    assert!(matches!(
        choose_format(&[video_only]),
        Err(SourceError::Unsupported(_))
    ));
}

fn fixture(script: &str) -> (TestMedia, Source) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("extractor.ps1");
    let (url, stop, server) = media_server();
    std::fs::write(
        &path,
        script
            .replace("https://media.example", &url)
            .replace("https://example.org", &url),
    )
    .unwrap();
    let source = Source::with_prefix(
        std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap())
            .join("System32/WindowsPowerShell/v1.0/powershell.exe"),
        vec![
            "-NoProfile".into(),
            "-ExecutionPolicy".into(),
            "Bypass".into(),
            "-File".into(),
            path.to_str().unwrap().to_owned(),
        ],
    );
    (
        TestMedia {
            _directory: dir,
            stop,
            thread: Some(server),
        },
        source,
    )
}

#[test]
fn resolves_only_the_requested_video_with_ephemeral_format_headers() {
    let (_dir, source) = fixture(
        r#"
if ($args[-1] -ne 'https://www.youtube.com/watch?v=ABCDEFGHIJK' -or
    $args -notcontains '--no-playlist' -or $args -notcontains '--skip-download') { exit 2 }
@'
{"id":"ABCDEFGHIJK","http_headers":{"User-Agent":"fixture-agent","Referer":"https://common.example"},"formats":[{"format_id":"dub","language_preference":-1,"format_note":"English dubbed","url":"https://media.example/dub","acodec":"mp4a.40.2","vcodec":"none","abr":300,"audio_channels":2},{"format_id":"unsupported","language_preference":10,"has_drm":true,"url":"https://media.example/drm","acodec":"mp4a.40.2","vcodec":"none","abr":300,"audio_channels":2},{"format_id":"muxed","quality":10,"language_preference":10,"url":"https://media.example/muxed","acodec":"mp4a.40.2","vcodec":"avc1.42","abr":128,"audio_channels":2},{"format_id":"audio-only","quality":2,"language_preference":10,"url":"https://media.example/audio?sig=fixture-secret","acodec":"mp4a.40.2","vcodec":"none","abr":128,"audio_channels":2,"http_headers":{"referer":"https://specific.example","Authorization":"fixture-private-header"}}]}
'@
"#,
    );
    let stream = source
        .resolve(&VideoId("ABCDEFGHIJK".into()), &AtomicBool::new(false))
        .unwrap();

    assert_eq!(stream.format_id, "audio-only");
    assert!(stream.url.ends_with("/audio?sig=fixture-secret"));
    assert_eq!(stream.headers["user-agent"], "fixture-agent");
    assert_eq!(stream.headers["referer"], "https://specific.example");
    assert_eq!(stream.headers["authorization"], "fixture-private-header");
    let rendered = format!("{stream:?}");
    assert!(!rendered.contains("fixture-secret"));
    assert!(!rendered.contains("fixture-private-header"));
}

#[test]
fn resolver_failure_does_not_expose_temporary_credentials() {
    let (_dir, source) = fixture(
        r#"
'{"id":"ABCDEFGHIJK","formats":[{"url":"https://media.example/?sig=fixture-invalid","acodec":"none","http_headers":{"Authorization":"fixture-private-header"}}]}'
"#,
    );
    let err = source
        .resolve(&VideoId("ABCDEFGHIJK".into()), &AtomicBool::new(false))
        .unwrap_err();
    assert!(matches!(err, SourceError::Unsupported(_)));
    let rendered = format!("{err} {err:?}");
    assert!(!rendered.contains("fixture-invalid"));
    assert!(!rendered.contains("fixture-private-header"));
}

#[test]
fn a_missing_bitrate_does_not_hide_known_inferior_audio() {
    let low = MediaFormat {
        resolution: Some(144),
        ..aac("known-low-audio", false, 80.0)
    };
    let high = MediaFormat {
        resolution: Some(480),
        ..aac("known-high-audio", false, 160.0)
    };
    let unknown = MediaFormat {
        resolution: Some(720),
        audio_bitrate: None,
        ..aac("unknown-audio", false, 0.0)
    };
    assert_eq!(pick(&[low, high, unknown]), "known-high-audio");
}

#[test]
fn sign_in_requirement_is_unavailable_and_diagnostic_is_redacted() {
    let (_dir, source) = fixture(
        "[Console]::Error.WriteLine('ERROR: Sign in to watch https://media.example/?sig=fixture-private'); exit 1",
    );

    let err = source
        .resolve(&VideoId("ABCDEFGHIJK".into()), &AtomicBool::new(false))
        .unwrap_err();
    assert!(matches!(err, SourceError::Unavailable(_)));
    assert!(!format!("{err} {err:?}").contains("fixture-private"));
}

#[test]
fn ordinary_language_tags_keep_the_highest_quality_audio_eligible() {
    let (_dir, source) = fixture(
        r#"
'{"id":"ABCDEFGHIJK","formats":[{"format_id":"251","language":"en","language_preference":-1,"protocol":"https","url":"https://example.org/audio","acodec":"opus","vcodec":"none","abr":148},{"format_id":"dub","language":"fr","language_preference":-1,"format_note":"French dubbed","url":"https://example.org/dub","acodec":"opus","vcodec":"none","abr":192}]}'
"#,
    );
    let result = source
        .resolve(&VideoId("ABCDEFGHIJK".into()), &AtomicBool::new(false))
        .unwrap();
    assert_eq!(result.format_id, "251");
}

#[test]
fn intact_audio_wins_over_a_truncated_encoding() {
    let (_dir, source) = fixture(
        r#"
'{"id":"ABCDEFGHIJK","formats":[{"format_id":"broken","format_note":"high, DAMAGED","url":"https://example.org/broken","acodec":"opus","vcodec":"none","abr":220},{"format_id":"whole","url":"https://example.org/whole","acodec":"opus","vcodec":"none","abr":128}]}'
"#,
    );
    assert_eq!(
        source
            .resolve(&VideoId("ABCDEFGHIJK".into()), &AtomicBool::new(false))
            .unwrap()
            .format_id,
        "whole"
    );
}

fn ids(keys: &[&str]) -> Vec<VideoId> {
    keys.iter().map(|k| VideoId((*k).into())).collect()
}

#[test]
fn batch_reports_missing_ids_as_incomplete() {
    let (_dir, source) = fixture(
        r#"
$urls = 'https://www.youtube.com/watch?v=AAAAAAAAAAA','https://www.youtube.com/watch?v=BBBBBBBBBBB','https://www.youtube.com/watch?v=CCCCCCCCCCC'
if ($args -notcontains '--ignore-errors' -or (Compare-Object $args[-3..-1] $urls)) { exit 2 }
'{"id":"AAAAAAAAAAA","formats":[{"format_id":"251","url":"https://media.example/a","acodec":"opus","vcodec":"none","abr":128}]}'
[Console]::Error.WriteLine('ERROR: [youtube] BBBBBBBBBBB: Video unavailable')
exit 1
"#,
    );
    let mut seen = std::collections::BTreeMap::new();
    let result = source.resolve_batch(
        &ids(&["AAAAAAAAAAA", "BBBBBBBBBBB", "CCCCCCCCCCC"]),
        &AtomicBool::new(false),
        |id, r| assert!(seen.insert(id.0.clone(), r).is_none()),
    );
    assert_eq!(result, Ok(()));
    assert_eq!(seen.len(), 3);
    assert_eq!(seen["AAAAAAAAAAA"].as_ref().unwrap().format_id, "251");
    assert!(matches!(seen["BBBBBBBBBBB"], Err(SourceError::Removed(_))));
    assert!(matches!(
        seen["CCCCCCCCCCC"],
        Err(SourceError::Incomplete(_))
    ));
}

#[test]
fn batch_spreads_only_fatal_unattributed_issues() {
    let removed = "[Console]::Error.WriteLine('ERROR: Video unavailable')";
    let bot = "[Console]::Error.WriteLine('ERROR: [youtube] Sign in to confirm you are not a bot')";
    let age = "[Console]::Error.WriteLine('ERROR: Sign in to confirm your age')";
    let format = "[Console]::Error.WriteLine('ERROR: Requested format is not available')";
    let foreign = "[Console]::Error.WriteLine('ERROR: [youtube] XXXXXXXXXXX: Connection reset')";
    for (stderr, network) in [
        (removed.to_owned(), false),
        (format!("{bot}\n{removed}"), true),
        (age.to_owned(), false),
        (format.to_owned(), false),
        (foreign.to_owned(), false),
        ("[Console]::Error.WriteLine('WARNING: [youtube] XXXXXXXXXXX: Connection reset')".into(), false),
        (format!("{bot}\n{format}\n{age}"), true),
        ("[Console]::Error.WriteLine('ERROR: [youtube] BBBBBBBBBBB: Sign in to confirm your age')\n[Console]::Error.WriteLine('ERROR: [youtube] BBBBBBBBBBB: Connection reset')".into(), false),
    ] {
        let (_dir, source) = fixture(&format!(
            "'{{\"id\":\"AAAAAAAAAAA\",\"formats\":[{{\"format_id\":\"251\",\"url\":\"https://media.example/a\",\"acodec\":\"opus\",\"vcodec\":\"none\",\"abr\":128}}]}}'\n{stderr}\nexit 1\n"
        ));
        let mut seen = std::collections::BTreeMap::new();
        let result = source.resolve_batch(
            &ids(&["AAAAAAAAAAA", "BBBBBBBBBBB", "CCCCCCCCCCC"]),
            &AtomicBool::new(false),
            |id, r| assert!(seen.insert(id.0.clone(), r).is_none()),
        );
        assert_eq!(result, Ok(()));
        assert!(seen["AAAAAAAAAAA"].is_ok());
        for key in ["BBBBBBBBBBB", "CCCCCCCCCCC"] {
            if key == "BBBBBBBBBBB" && stderr.contains("BBBBBBBBBBB: Sign") {
                assert!(matches!(seen[key], Err(SourceError::Unavailable(_))));
            } else if network {
                assert!(matches!(seen[key], Err(SourceError::Network(_))), "{key}");
            } else {
                assert!(
                    matches!(seen[key], Err(SourceError::Incomplete(_))),
                    "{key}"
                );
            }
        }
    }
}

#[test]
fn unattributed_removal_for_a_single_distinct_requested_video() {
    let (_dir, source) = fixture("[Console]::Error.WriteLine('ERROR: Video unavailable')\nexit 1");
    for keys in [vec!["AAAAAAAAAAA"], vec!["AAAAAAAAAAA", "AAAAAAAAAAA"]] {
        let mut seen = Vec::new();
        source
            .resolve_batch(&ids(&keys), &AtomicBool::new(false), |_, result| {
                seen.push(result)
            })
            .unwrap();
        assert_eq!(seen.len(), keys.len());
        assert!(seen
            .iter()
            .all(|result| matches!(result, Err(SourceError::Removed(_)))));
    }
}

#[test]
fn batch_cancel_kills_process_tree() {
    let (media, source) = fixture(
        r#"
$child = Start-Process -PassThru -WindowStyle Hidden powershell.exe '-NoProfile -Command Start-Sleep 60'
Set-Content -Path (Join-Path $PSScriptRoot 'child.pid') -Value $child.Id
'{"id":"AAAAAAAAAAA","formats":[{"format_id":"251","url":"https://media.example/a","acodec":"opus","vcodec":"none","abr":128}]}'
Start-Sleep 60
"#,
    );
    let cancel = AtomicBool::new(false);
    let mut seen = vec![];
    let result = source.resolve_batch(&ids(&["AAAAAAAAAAA", "BBBBBBBBBBB"]), &cancel, |id, r| {
        seen.push((id.0.clone(), r.is_ok()));
        cancel.store(true, std::sync::atomic::Ordering::Release);
    });
    assert_eq!(result, Err(SourceError::Cancelled));
    assert_eq!(seen, [("AAAAAAAAAAA".to_owned(), true)]);
    let pid = std::fs::read_to_string(media._directory.path().join("child.pid")).unwrap();
    let alive = || {
        let out = std::process::Command::new("tasklist")
            .args(["/NH", "/FI", &format!("PID eq {}", pid.trim())])
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).contains(pid.trim())
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while alive() {
        assert!(std::time::Instant::now() < deadline, "grandchild survived");
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

struct TestMedia {
    _directory: tempfile::TempDir,
    stop: std::sync::Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}
impl Drop for TestMedia {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Release);
        self.thread.take().unwrap().join().unwrap();
    }
}
fn media_server() -> (
    String,
    std::sync::Arc<AtomicBool>,
    std::thread::JoinHandle<()>,
) {
    use std::io::{BufRead, BufReader, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    listener.set_nonblocking(true).unwrap();
    let stop = std::sync::Arc::new(AtomicBool::new(false));
    let flag = stop.clone();
    let server = std::thread::spawn(move || {
        while !flag.load(std::sync::atomic::Ordering::Acquire) {
            let (mut socket, _) = match listener.accept() {
                Ok(pair) => pair,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(std::time::Duration::from_millis(2));
                    continue;
                }
                Err(e) => panic!("{e}"),
            };
            socket.set_nonblocking(false).unwrap();
            socket
                .set_read_timeout(Some(std::time::Duration::from_secs(3)))
                .unwrap();
            let mut lines = BufReader::new(&socket).lines().map(Result::unwrap);
            let first = lines.next().unwrap();
            let headers: Vec<_> = lines
                .take_while(|line| !line.is_empty())
                .map(|s| s.to_lowercase())
                .collect();
            assert!(headers.iter().any(|s| s == "range: bytes=0-0"));
            let status = if first.contains("/forbidden") {
                "403 Forbidden"
            } else if first.contains("/throttled") {
                "429 Too Many Requests"
            } else {
                "206 Partial Content"
            };
            if first.contains("sig=fixture-secret") {
                assert!(headers
                    .iter()
                    .any(|s| s == "authorization: fixture-private-header"));
            }
            write!(
                socket,
                "HTTP/1.1 {status}\r\nContent-Length: 1\r\nConnection: close\r\n\r\nx"
            )
            .unwrap();
        }
    });
    (url, stop, server)
}
#[test]
fn signed_url_rejections_fall_back_in_quality_order_but_a_service_outage_does_not() {
    let script=r#"'
{"id":"ABCDEFGHIJK","formats":[{"format_id":"251","abr":160,"url":"https://media.example/STATUS","acodec":"opus","vcodec":"none"},{"format_id":"250","abr":80,"url":"https://media.example/accessible","acodec":"opus","vcodec":"none"},{"format_id":"249","abr":48,"url":"https://media.example/other","acodec":"opus","vcodec":"none"}]}'"#.replace("'\n","'");
    for path in ["forbidden", "throttled"] {
        let (_dir, source) = fixture(&script.replace("STATUS", path));
        let result = source.resolve(&VideoId("ABCDEFGHIJK".into()), &AtomicBool::new(false));
        if path == "forbidden" {
            assert_eq!(result.unwrap().format_id, "250");
        } else {
            assert!(matches!(result, Err(SourceError::Network(_))));
        }
    }
}
