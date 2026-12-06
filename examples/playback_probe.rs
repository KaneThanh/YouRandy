//! Native Windows feasibility probe. Set YOURANDY_TEST_PLAYLIST to a permitted
//! signed-out YouTube playlist with at least two playable tracks.

#[cfg(not(windows))]
fn main() {
    eprintln!("The playback probe requires Windows");
}

#[cfg(windows)]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    windows_probe::run()
}

#[cfg(windows)]
mod windows_probe {
    use std::{
        error::Error,
        io::{self, BufRead},
        ops::ControlFlow,
        path::Path,
        sync::{
            atomic::{AtomicBool, Ordering},
            mpsc, Arc,
        },
        thread::{self, JoinHandle},
        time::{Duration, Instant},
    };
    use yourandy::{
        catalog::{merge_complete, parse_playlist, Track, TrackId},
        formats::ResolvedStream,
        player::{Player, PlayerEvent},
        source::{Source, SourceError},
        windows_host::{MediaCommand, WindowsHost},
    };

    type ProbeResult<T> = Result<T, Box<dyn Error>>;
    type SendMessage = Arc<dyn Fn(Message) + Send + Sync>;

    enum Message {
        Imported(Result<Vec<Track>, String>),
        Resolved(u64, Result<ResolvedStream, SourceError>),
        Media(MediaCommand),
        Show,
        Close,
        Exit,
    }

    pub fn run() -> ProbeResult<()> {
        let input = std::env::var("YOURANDY_TEST_PLAYLIST")
            .map_err(|_| "Set YOURANDY_TEST_PLAYLIST to a permitted YouTube playlist")?;
        let playlist = parse_playlist(&input)?;
        let executable = std::env::current_exe()?;
        let directory = executable.parent().ok_or("Missing executable directory")?;
        let source = staged_source(directory)?;

        let host = WindowsHost::new()?;
        let mut player = Player::open()?;
        let wakeup = host.wakeup();
        player.set_wakeup_callback(wakeup);
        let (sender, receiver) = mpsc::channel();
        let send: SendMessage = Arc::new(move |message| {
            if sender.send(message).is_ok() {
                wakeup();
            }
        });
        let media = send.clone();
        host.attach_transport(move |command| media(Message::Media(command)))?;
        host.show_probe_window()?;

        println!("Commands in this console: next, back, play, pause, close, show, quit");
        println!(
            "Close the probe window to test background playback. The console stays available."
        );
        read_console(send.clone())?;

        let import_source = source.clone();
        let import_send = send.clone();
        let mut probe = Probe {
            host: &host,
            player,
            source,
            send,
            tracks: Vec::new(),
            job: Some(Worker::start(move |cancel| {
                let started = Instant::now();
                let result = import_source
                    .list(&playlist, cancel, |_| {})
                    .map_err(|error| error.to_string())
                    .and_then(|listing| {
                        println!(
                            "Import complete in {} ms. {} listed, {} unavailable.",
                            started.elapsed().as_millis(),
                            listing.tracks.len(),
                            listing.unavailable,
                        );
                        merge_complete(&[playlist], &[listing]).map_err(|error| error.to_string())
                    });
                import_send(Message::Imported(result));
            })?),
            index: 0,
            generation: 0,
            paused: false,
            stream_loaded: false,
            started_at: Instant::now(),
            reported_restart: false,
        };

        let result = host.run(|| {
            for message in receiver.try_iter() {
                match probe.handle(message) {
                    Ok(true) => return ControlFlow::Break(Ok(())),
                    Ok(false) => {}
                    Err(error) => return ControlFlow::Break(Err(error)),
                }
            }
            while let Some(event) = probe.player.wait_event(Duration::ZERO) {
                if let Err(error) = probe.player_event(event) {
                    return ControlFlow::Break(Err(error));
                }
            }
            ControlFlow::Continue(())
        })?;
        drop(receiver);
        drop(probe);
        result.unwrap_or(Ok(()))
    }

    fn staged_source(directory: &Path) -> ProbeResult<Source> {
        let runtime = directory.join("deno.exe");
        let extractor = directory.join("yt-dlp.exe");
        if !runtime.is_file() || !extractor.is_file() {
            return Err("Stage the x64 yt-dlp.exe and deno.exe next to playback_probe.exe".into());
        }
        let runtime = runtime.to_str().ok_or("The Deno path must be Unicode")?;
        Ok(Source::with_prefix(
            extractor,
            vec!["--js-runtimes".into(), format!("deno:{runtime}")],
        ))
    }

    fn read_console(send: SendMessage) -> io::Result<()> {
        thread::Builder::new()
            .name("probe console".into())
            .spawn(move || {
                for line in io::stdin().lock().lines() {
                    let Ok(line) = line else { break };
                    let message = match line.trim().to_ascii_lowercase().as_str() {
                        "play" => Message::Media(MediaCommand::Play),
                        "pause" => Message::Media(MediaCommand::Pause),
                        "next" => Message::Media(MediaCommand::Next),
                        "back" => Message::Media(MediaCommand::Back),
                        "show" => Message::Show,
                        "close" => Message::Close,
                        "quit" => break,
                        _ => continue,
                    };
                    send(message);
                }
                send(Message::Exit);
            })?;
        Ok(())
    }

    struct Probe<'a> {
        host: &'a WindowsHost,
        player: Player,
        source: Source,
        send: SendMessage,
        tracks: Vec<Track>,
        job: Option<Worker>,
        index: usize,
        generation: u64,
        paused: bool,
        stream_loaded: bool,
        started_at: Instant,
        reported_restart: bool,
    }

    impl Probe<'_> {
        fn handle(&mut self, message: Message) -> ProbeResult<bool> {
            match message {
                Message::Imported(result) => {
                    let tracks = result.map_err(io::Error::other)?;
                    if tracks.len() < 2 {
                        return Err(
                            "Use a playlist with at least two distinct playable tracks".into()
                        );
                    }
                    self.tracks = tracks;
                    self.load(0)?;
                }
                Message::Resolved(generation, result) if generation == self.generation => {
                    drop(self.job.take());
                    match result {
                        Ok(stream) => {
                            println!(
                                "Track {} format {} resolved in {} ms",
                                self.index + 1,
                                stream.format_id,
                                self.started_at.elapsed().as_millis(),
                            );
                            self.player.load(generation, stream, 0, self.paused)?;
                            self.stream_loaded = true;
                        }
                        Err(error) => {
                            eprintln!("Track {} could not resolve. {error}", self.index + 1);
                            self.publish(false)?;
                        }
                    }
                }
                Message::Resolved(..) => {}
                Message::Media(command) => self.media_command(command)?,
                Message::Show => {
                    self.host.show_probe_window()?;
                }
                Message::Close => self.host.close_probe_window(),
                Message::Exit => return Ok(true),
            }
            Ok(false)
        }

        fn media_command(&mut self, command: MediaCommand) -> ProbeResult<()> {
            if self.tracks.is_empty() {
                return Ok(());
            }
            match command {
                MediaCommand::Play | MediaCommand::Pause => {
                    self.paused = command == MediaCommand::Pause;
                    if self.stream_loaded {
                        self.player.pause(self.paused)?;
                        self.publish(!self.paused)?;
                    } else if self.job.is_none() && !self.paused {
                        self.load(self.index)?;
                    }
                }
                MediaCommand::Next if self.index + 1 < self.tracks.len() => {
                    self.load(self.index + 1)?
                }
                MediaCommand::Back if self.index > 0 => self.load(self.index - 1)?,
                _ => {}
            }
            Ok(())
        }

        fn load(&mut self, index: usize) -> ProbeResult<()> {
            let started = Instant::now();
            drop(self.job.take());
            self.player.stop();
            self.index = index;
            self.generation += 1;
            self.stream_loaded = false;
            self.started_at = started;
            self.reported_restart = false;
            let TrackId::YouTube(video) = self.tracks[index].id.clone() else {
                return Err("The native probe accepts YouTube tracks".into());
            };
            self.publish(false)?;
            let source = self.source.clone();
            let send = self.send.clone();
            let generation = self.generation;
            self.job = Some(Worker::start(move |cancel| {
                send(Message::Resolved(
                    generation,
                    source.resolve(&video, cancel),
                ));
            })?);
            Ok(())
        }

        fn publish(&self, playing: bool) -> ProbeResult<()> {
            self.host.publish(
                &self.tracks[self.index].title,
                playing,
                self.index + 1 < self.tracks.len(),
                self.index > 0,
            )?;
            Ok(())
        }

        fn player_event(&mut self, event: PlayerEvent) -> ProbeResult<()> {
            if event.generation() != self.generation {
                return Ok(());
            }
            match event {
                PlayerEvent::PlaybackRestarted { .. } if !self.paused && !self.reported_restart => {
                    self.reported_restart = true;
                    println!(
                        "Track {} playback restarted at {} ms after navigation",
                        self.index + 1,
                        self.started_at.elapsed().as_millis(),
                    );
                    self.publish(true)?;
                }
                PlayerEvent::Ready { .. } => {
                    if self.player.has_selected_video()? {
                        return Err("The audio-only probe selected a video track".into());
                    }
                }
                PlayerEvent::Eof { .. } if self.index + 1 < self.tracks.len() => {
                    self.load(self.index + 1)?;
                }
                PlayerEvent::Eof { .. } => {
                    self.stream_loaded = false;
                    self.publish(false)?;
                }
                PlayerEvent::Failed { error, .. } => {
                    self.stream_loaded = false;
                    eprintln!("Track {} failed. {error}", self.index + 1);
                    self.publish(false)?;
                }
                _ => {}
            }
            Ok(())
        }
    }

    struct Worker {
        cancelled: Arc<AtomicBool>,
        thread: Option<JoinHandle<()>>,
    }

    impl Worker {
        fn start(work: impl FnOnce(&AtomicBool) + Send + 'static) -> io::Result<Self> {
            let cancelled = Arc::new(AtomicBool::new(false));
            let signal = cancelled.clone();
            let thread = thread::Builder::new()
                .name("probe source".into())
                .spawn(move || work(&signal))?;
            Ok(Self {
                cancelled,
                thread: Some(thread),
            })
        }
    }

    impl Drop for Worker {
        fn drop(&mut self) {
            self.cancelled.store(true, Ordering::Release);
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
        }
    }
}
