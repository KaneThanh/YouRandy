#![cfg(windows)]

use std::{
    collections::BTreeMap,
    fs,
    io::{BufRead, BufReader, Write},
    net::TcpListener,
    path::PathBuf,
    thread,
    time::{Duration, Instant},
};
use windows::Win32::{
    Foundation::{LPARAM, WPARAM},
    UI::WindowsAndMessaging::{SendMessageW, WM_CLOSE},
};
use yourandy::{
    formats::ResolvedStream,
    player::{AudioOutput, Player, PlayerEvent},
    windows_host::WindowsHost,
};

#[test]
fn media_events_report_their_playback_generation() {
    let events = [
        PlayerEvent::Ready { generation: 11 },
        PlayerEvent::Progress {
            generation: 11,
            position_ms: 1_250,
        },
        PlayerEvent::Paused {
            generation: 11,
            paused: true,
        },
        PlayerEvent::Buffering {
            generation: 12,
            buffering: true,
        },
        PlayerEvent::Seeking {
            generation: 12,
            seeking: true,
        },
        PlayerEvent::Eof { generation: 11 },
    ];
    assert_eq!(
        events.map(|event| event.generation()),
        [11, 11, 11, 12, 12, 11]
    );
}

#[test]
#[ignore = "requires YOURANDY_LIBMPV_DIR with a compatible x64 libmpv-2.dll"]
fn local_audio_resumes_paused_and_keeps_the_original_generation_on_late_eof() {
    let directory = PathBuf::from(std::env::var_os("YOURANDY_LIBMPV_DIR").unwrap());
    let mut player = Player::open_from(&directory, AudioOutput::Null).unwrap();
    let sample = WaveFixture::create();

    player.load(1, sample.resolve(), 1_250, true).unwrap();
    wait_for(&mut player, |event| {
        matches!(event, PlayerEvent::Ready { generation: 1 })
    });
    wait_for(&mut player, |event| {
        matches!(
            event,
            PlayerEvent::Paused {
                generation: 1,
                paused: true
            }
        )
    });
    wait_for(&mut player, |event| {
        matches!(event, PlayerEvent::Progress { generation: 1, position_ms }
            if (1_240..=1_280).contains(position_ms))
    });
    assert!(!player.has_selected_video().unwrap());

    player.pause(false).unwrap();
    wait_for(&mut player, |event| {
        matches!(
            event,
            PlayerEvent::Paused {
                generation: 1,
                paused: false
            }
        )
    });
    thread::sleep(Duration::from_secs(2));
    player.load(2, sample.resolve(), 0, true).unwrap();

    let late_event = wait_for(&mut player, |event| {
        matches!(event, PlayerEvent::Eof { .. })
    });
    assert_eq!(late_event.generation(), 1);
    wait_for(&mut player, |event| {
        matches!(event, PlayerEvent::Ready { generation: 2 })
    });
    player.stop();
}

#[test]
#[ignore = "requires YOURANDY_LIBMPV_DIR with a compatible x64 libmpv-2.dll"]
fn each_http_stream_receives_only_its_own_headers() {
    let directory = PathBuf::from(std::env::var_os("YOURANDY_LIBMPV_DIR").unwrap());
    let mut player = Player::open_from(&directory, AudioOutput::Null).unwrap();
    let sample = WaveFixture::create();
    let audio = fs::read(&sample.path).unwrap();
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = listener.local_addr().unwrap();
    let server = thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(12);
        let mut requests = Vec::new();
        while requests.len() < 2 && Instant::now() < deadline {
            match listener.accept() {
                Ok((mut client, _)) => {
                    client.set_nonblocking(false).unwrap();
                    client
                        .set_read_timeout(Some(Duration::from_secs(2)))
                        .unwrap();
                    client
                        .set_write_timeout(Some(Duration::from_secs(2)))
                        .unwrap();
                    let mut reader = BufReader::new(&mut client);
                    let mut request = String::new();
                    loop {
                        let mut line = String::new();
                        if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                            break;
                        }
                        request.push_str(&line);
                    }
                    requests.push(request.to_ascii_lowercase());
                    write!(
                        client,
                        "HTTP/1.1 200 OK\r\nContent-Type: audio/wav\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        audio.len(),
                    ).unwrap();
                    client.write_all(&audio).unwrap();
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(5));
                }
                Err(error) => panic!("fixture listener: {error}"),
            }
        }
        requests
    });

    let first = ResolvedStream {
        artist: String::new(),
        format_id: "fixture".into(),
        url: format!("http://{address}/first.wav"),
        headers: BTreeMap::from([
            ("X-Fixture-One".into(), "one,two".into()),
            ("X-Fixture-Two".into(), r"second\".into()),
        ]),
    };
    let second = ResolvedStream {
        artist: String::new(),
        format_id: "fixture".into(),
        url: format!("http://{address}/second.wav"),
        headers: BTreeMap::new(),
    };
    player.load(1, first, 0, true).unwrap();
    wait_for(&mut player, |event| {
        matches!(event, PlayerEvent::Ready { generation: 1 })
    });
    player.load(2, second, 0, true).unwrap();
    wait_for(&mut player, |event| {
        matches!(event, PlayerEvent::Ready { generation: 2 })
    });

    let requests = server.join().unwrap();
    assert_eq!(requests.len(), 2);
    assert!(requests[0].starts_with("get /first.wav "));
    assert!(requests[0].contains("x-fixture-one: one,two\r\n"));
    assert!(requests[0].contains("x-fixture-two: second\\\r\n"));
    assert!(requests[1].starts_with("get /second.wav "));
    assert!(!requests[1].contains("x-fixture-"));
}

#[test]
#[ignore = "requires an interactive Windows desktop with System Media Transport Controls"]
fn closing_the_visible_window_leaves_the_transport_host_alive() {
    let host = WindowsHost::new().unwrap();
    host.attach_transport(|_| {}).unwrap();
    let window = host.show_probe_window().unwrap();
    assert!(host.visible_window_exists());
    unsafe { SendMessageW(window, WM_CLOSE, WPARAM(0), LPARAM(0)) };
    assert!(!host.visible_window_exists());
    host.attach_transport(|_| panic!("the initial subscription owns the callback"))
        .unwrap();
    host.publish("Fixture", true, true, false).unwrap();
    host.show_probe_window().unwrap();
    assert!(host.visible_window_exists());
}

fn wait_for(player: &mut Player, expected: impl Fn(&PlayerEvent) -> bool) -> PlayerEvent {
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut seen = Vec::new();
    while let Some(remaining) = deadline.checked_duration_since(Instant::now()) {
        if let Some(event) = player.wait_event(remaining) {
            if expected(&event) {
                return event;
            }
            seen.push(event);
        }
    }
    panic!("expected player event, observed {seen:?}");
}

struct WaveFixture {
    path: PathBuf,
    _directory: tempfile::TempDir,
}

impl WaveFixture {
    fn create() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("fixture.wav");
        let samples = 16_000;
        let sample_bytes = samples * 2;
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&(36_u32 + sample_bytes).to_le_bytes());
        bytes.extend_from_slice(b"WAVEfmt ");
        bytes.extend_from_slice(&16_u32.to_le_bytes());
        bytes.extend_from_slice(&1_u16.to_le_bytes());
        bytes.extend_from_slice(&1_u16.to_le_bytes());
        bytes.extend_from_slice(&8_000_u32.to_le_bytes());
        bytes.extend_from_slice(&16_000_u32.to_le_bytes());
        bytes.extend_from_slice(&2_u16.to_le_bytes());
        bytes.extend_from_slice(&16_u16.to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&sample_bytes.to_le_bytes());
        bytes.resize(bytes.len() + sample_bytes as usize, 0);
        fs::write(&path, bytes).unwrap();
        Self {
            path,
            _directory: directory,
        }
    }

    fn resolve(&self) -> ResolvedStream {
        ResolvedStream {
            artist: String::new(),
            format_id: "local-wav".into(),
            url: self.path.to_str().unwrap().into(),
            headers: BTreeMap::new(),
        }
    }
}

#[test]
#[ignore = "requires YOURANDY_LIBMPV_DIR with a compatible x64 libmpv-2.dll"]
fn duration_event_follows_load() {
    let directory = PathBuf::from(std::env::var_os("YOURANDY_LIBMPV_DIR").unwrap());
    let mut player = Player::open_from(&directory, AudioOutput::Null).unwrap();
    let sample = WaveFixture::create();
    player.load(1, sample.resolve(), 0, true).unwrap();
    // The fixture holds 16,000 samples at 8 kHz, which is 2 s.
    wait_for(&mut player, |event| {
        matches!(event, PlayerEvent::Duration { generation: 1, duration_ms: Some(ms) }
            if (1_000..=3_000).contains(ms))
    });
    player.stop();
}

#[test]
#[ignore = "requires YOURANDY_LIBMPV_DIR with a compatible x64 libmpv-2.dll"]
fn paused_audio_seeks_to_an_absolute_position_without_resuming() {
    let directory = PathBuf::from(std::env::var_os("YOURANDY_LIBMPV_DIR").unwrap());
    let mut player = Player::open_from(&directory, AudioOutput::Null).unwrap();
    let sample = WaveFixture::create();
    for generation in [1, 2] {
        player.load(generation, sample.resolve(), 0, true).unwrap();
        wait_for(
            &mut player,
            |event| matches!(event, PlayerEvent::Seekable { generation: active, seekable: true } if *active == generation),
        );
        player.seek(1_250).unwrap();
        wait_for(&mut player, |event| {
            matches!(event, PlayerEvent::Progress { generation: active, position_ms }
                if *active == generation && (1_240..=1_280).contains(position_ms))
        });
        while let Some(event) = player.wait_event(Duration::from_millis(300)) {
            assert!(
                !matches!(event, PlayerEvent::Paused { generation: active, paused: false } | PlayerEvent::Eof { generation: active } if active == generation)
            );
        }
    }
}
