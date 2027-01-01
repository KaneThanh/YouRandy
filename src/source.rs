use crate::catalog::{Listing, PlaylistId, Track, TrackId, VideoId};
use serde_json::Value;
use std::{
    collections::VecDeque,
    io::{self, BufRead, BufReader, Read},
    os::windows::{
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
        process::CommandExt,
    },
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc, Mutex, MutexGuard, PoisonError,
    },
    thread,
    time::Duration,
};
use windows_sys::Win32::{
    Foundation::{HANDLE, INVALID_HANDLE_VALUE},
    System::{
        Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, Thread32First, Thread32Next, TH32CS_SNAPTHREAD, THREADENTRY32,
        },
        JobObjects::*,
        Threading::{
            OpenThread, ResumeThread, CREATE_NO_WINDOW, CREATE_SUSPENDED, THREAD_SUSPEND_RESUME,
        },
    },
};
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SourceError {
    Cancelled,
    ExtractorStart,
    Network(String),
    Unavailable(String),
    PrivatePlaylist,
    /// YouTube reports the video itself is gone for everyone signed out: removed, private or blocked here.
    Removed(String),
    Unsupported(String),
    Incomplete(String),
    Tool(String),
}
impl std::fmt::Display for SourceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Cancelled => f.write_str("Request cancelled"),
            Self::ExtractorStart => {
                f.write_str("Cannot start yt-dlp.exe. Check the app installation.")
            }
            Self::PrivatePlaylist => f.write_str("Private. Use public/unlisted list."),
            Self::Network(s)
            | Self::Unavailable(s)
            | Self::Removed(s)
            | Self::Unsupported(s)
            | Self::Incomplete(s)
            | Self::Tool(s) => f.write_str(s),
        }
    }
}
impl std::error::Error for SourceError {}
impl From<io::Error> for SourceError {
    fn from(e: io::Error) -> Self {
        Self::Tool(e.to_string())
    }
}
#[derive(Clone, Debug)]
pub struct Source {
    exe: PathBuf,
    prefix: Vec<String>,
    /// Runs that use or wait for the one extractor; the first one has it.
    extractor: Arc<Mutex<VecDeque<Arc<()>>>>,
}

/// A place in `Source::extractor`, given up on drop.
struct Turn<'a> {
    queue: &'a Mutex<VecDeque<Arc<()>>>,
    ticket: Arc<()>,
}

impl<'a> Turn<'a> {
    fn new(queue: &'a Mutex<VecDeque<Arc<()>>>) -> Self {
        let turn = Self {
            queue,
            ticket: Arc::default(),
        };
        turn.queue().push_back(turn.ticket.clone());
        turn
    }

    fn queue(&self) -> MutexGuard<'a, VecDeque<Arc<()>>> {
        self.queue.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn has_come(&self) -> bool {
        let queue = self.queue();
        queue
            .front()
            .is_some_and(|first| Arc::ptr_eq(first, &self.ticket))
    }
}

impl Drop for Turn<'_> {
    fn drop(&mut self) {
        self.queue()
            .retain(|other| !Arc::ptr_eq(other, &self.ticket));
    }
}

impl Source {
    pub fn new(exe: PathBuf) -> Self {
        Self::with_prefix(exe, vec![])
    }
    pub fn with_prefix(exe: PathBuf, prefix: Vec<String>) -> Self {
        Self {
            exe,
            prefix,
            extractor: Arc::default(),
        }
    }
    pub(crate) fn run(
        &self,
        args: &[String],
        cancel: &AtomicBool,
        row: impl FnMut(&str) -> Result<(), SourceError>,
    ) -> Result<(), SourceError> {
        let mut failure = None;
        let status = self.run_with(args, cancel, row, |_, issue| failure = Some(issue))?;
        if let Some(cause) = failure {
            return Err(cause);
        }
        if !status.success() {
            return Err(SourceError::Tool(
                "Media worker exited unsuccessfully".into(),
            ));
        }
        Ok(())
    }
    /// Like `run`, but hands each classified stderr line to `on_issue` instead of failing the run.
    pub(crate) fn run_with(
        &self,
        args: &[String],
        cancel: &AtomicBool,
        mut row: impl FnMut(&str) -> Result<(), SourceError>,
        mut on_issue: impl FnMut(&str, SourceError),
    ) -> Result<std::process::ExitStatus, SourceError> {
        // In order of arrival, so that playback waits for one import and not for all queued ones.
        let turn = Turn::new(&self.extractor);
        // Cancel obsolete requests even while a long playlist import holds the slot.
        while !turn.has_come() {
            if cancel.load(Ordering::Acquire) {
                return Err(SourceError::Cancelled);
            }
            thread::sleep(Duration::from_millis(25));
        }
        if cancel.load(Ordering::Acquire) {
            return Err(SourceError::Cancelled);
        }
        let exe = self
            .exe
            .canonicalize()
            .map_err(|_| SourceError::ExtractorStart)?;
        let mut cmd = Command::new(&exe);
        cmd.current_dir(
            exe.parent()
                .ok_or_else(|| SourceError::Tool("Missing tool directory".into()))?,
        )
        .args(&self.prefix)
        .arg("--ignore-config")
        .arg("--no-color")
        .arg("--encoding")
        .arg("utf-8")
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
        let (mut child, job) = spawn_worker(&mut cmd)?;
        let stdout = child.stdout.take().unwrap();
        let stderr = child.stderr.take().unwrap();
        thread::scope(|scope| {
            // A row is a stdout line; an issue is a classified stderr line with its text.
            type Event = Result<(String, Option<SourceError>), SourceError>;
            let (tx, rx) = mpsc::sync_channel::<Event>(8);
            let diagnostics = tx.clone();
            let out = scope.spawn(move || {
                if let Err(e) = read_lines(stdout, 16 * 1024 * 1024, |line, _| {
                    tx.send(Ok((line.into(), None))).is_ok()
                }) {
                    let _ = tx.send(Err(e.into()));
                }
            });
            let err = scope.spawn(move || {
                let read = read_lines(stderr, 32 * 1024, |line, _| {
                    if let Some(issue) = classify(line) {
                        let _ = diagnostics.send(Ok((line.into(), Some(issue))));
                    }
                    true
                });
                if let Err(e) = read {
                    let _ = diagnostics.send(Err(e.into()));
                }
            });
            let mut ended = None;
            let mut job = Some(job);
            let result = (|| {
                loop {
                    if cancel.load(Ordering::Acquire) {
                        return Err(SourceError::Cancelled);
                    }
                    if ended.is_none() {
                        ended = child.try_wait()?;
                        if ended.is_some() {
                            drop(job.take());
                        }
                    }
                    match rx.recv_timeout(Duration::from_millis(25)) {
                        Ok(Ok((line, None))) => row(&line)?,
                        Ok(Ok((line, Some(issue)))) => on_issue(&line, issue),
                        Ok(Err(e)) => return Err(e),
                        Err(mpsc::RecvTimeoutError::Disconnected) => {
                            if ended.is_some() {
                                break;
                            }
                            thread::sleep(Duration::from_millis(10));
                        }
                        Err(mpsc::RecvTimeoutError::Timeout) => {}
                    }
                }
                Ok(())
            })();
            drop(rx);
            drop(job);
            let waited = child.wait();
            out.join()
                .map_err(|_| SourceError::Tool("Worker output reader stopped".into()))?;
            err.join()
                .map_err(|_| SourceError::Tool("Worker diagnostic reader stopped".into()))?;
            result?;
            Ok(waited?)
        })
    }

    pub fn list(
        &self,
        id: &PlaylistId,
        cancel: &AtomicBool,
        mut progress: impl FnMut(usize),
    ) -> Result<Listing, SourceError> {
        let PlaylistId::YouTube(key) = id else {
            return Err(SourceError::Unsupported(
                "Expected a YouTube playlist".into(),
            ));
        };
        if crate::catalog::parse_playlist(key).as_ref() != Ok(id) {
            return Err(SourceError::Unsupported(
                "Invalid finite playlist ID".into(),
            ));
        }
        let mut tracks = vec![];
        let mut unavailable = 0;
        let mut slots = 0;
        let mut end = None;
        let mut expected = None;
        let bad = || {
            SourceError::Incomplete(
                "The playlist did not finish listing consistently. Retry the import.".into(),
            )
        };
        let mut args = [
            "--flat-playlist",
            "--abort-on-error",
            "--skip-download",
            "--print",
            "%(.{id,title,availability,duration,playlist_count})j",
            "--print",
            "playlist:{\"end\":%(.{id,title,playlist_count})j}",
            "--",
        ]
        .map(String::from)
        .to_vec();
        args.push(format!("https://www.youtube.com/playlist?list={key}"));
        self.run(&args, cancel, |line| {
            let v: Value = serde_json::from_str(line).map_err(|_| bad())?;
            if end.is_some() {
                return Err(bad());
            }
            let fields = v.get("end").unwrap_or(&v);
            if let Some(total) = fields["playlist_count"].as_u64() {
                if expected.replace(total).is_some_and(|n| n != total) {
                    return Err(bad());
                }
            }
            if let Some(summary) = v.get("end") {
                if summary["id"].as_str() != Some(key) {
                    return Err(bad());
                }
                end = Some(summary["title"].as_str().ok_or_else(bad)?.to_owned());
                return Ok(());
            }
            let title = v["title"].as_str().unwrap_or("");
            if matches!(
                v["availability"].as_str(),
                Some("private" | "premium_only" | "subscriber_only" | "needs_auth")
            ) || matches!(title, "[Deleted video]" | "[Private video]")
            {
                unavailable += 1;
            } else if title.is_empty() {
                // YouTube lists some private videos with only their ID; a malformed row still fails.
                if !VideoId(v["id"].as_str().unwrap_or_default().to_owned()).is_valid() {
                    return Err(bad());
                }
                unavailable += 1;
            } else {
                let video = VideoId(v["id"].as_str().ok_or_else(bad)?.to_owned());
                if !video.is_valid() || title.is_empty() {
                    return Err(bad());
                }
                tracks.push(Track {
                    id: TrackId::YouTube(video),
                    title: title.into(),
                    artists: vec![],
                    duration_ms: v["duration"]
                        .as_f64()
                        .filter(|n| n.is_finite() && *n >= 0.0)
                        .map(|n| (n * 1000.0).round() as u64),
                });
            }
            slots += 1;
            progress(slots);
            Ok(())
        })?;
        if expected.is_some_and(|n| n != slots as u64) {
            return Err(bad());
        }
        Ok(Listing {
            id: id.clone(),
            title: end.ok_or_else(bad)?,
            tracks,
            unavailable,
            duplicates: 0,
        })
    }
}
/// The video ID in a diagnostic from the YouTube extractor.
pub(crate) fn error_video_id(line: &str) -> Option<&str> {
    line.strip_prefix("ERROR: [youtube] ")
        .or_else(|| line.strip_prefix("WARNING: [youtube] "))?
        .split_once(": ")
        .map(|(id, _)| id)
        .filter(|id| VideoId((*id).into()).is_valid())
}
fn classify(line: &str) -> Option<SourceError> {
    let line = line.to_ascii_lowercase();
    if line.contains("warning:") && line.contains("retrying (") && !line.contains("giving up") {
        return None;
    }
    let error = line.contains("error");
    // The bot check and "try again later" throttle every video, so they must not mark tracks as gone.
    if error && (line.contains("not a bot") || line.contains("try again later")) {
        return Some(SourceError::Network(
            "YouTube is limiting requests right now. Try again later.".into(),
        ));
    }
    if error && line.contains("playlist") {
        let unavailable = [
            "does not exist",
            "doesn't exist",
            "could not be found",
            "not found",
            "unavailable",
            "not available",
        ]
        .iter()
        .any(|phrase| line.contains(phrase));
        let privacy = line
            .split_once("playlist is private")
            .or_else(|| line.split_once("private playlist"));
        if let Some((before, after)) = privacy.filter(|_| !unavailable) {
            // An alternative ("private, or ...") reports uncertain availability.
            let after = after.trim_start_matches(|c: char| c.is_whitespace() || c == ',');
            if !after.starts_with("or ") && !before.ends_with("or the ") {
                return Some(SourceError::PrivatePlaylist);
            }
        }
        if unavailable || line.contains("private") {
            return Some(SourceError::Unavailable(
                crate::catalog::PLAYLIST_LINK_HINT.into(),
            ));
        }
    }
    if error
        && [
            "video unavailable",
            "this video is unavailable",
            "this video has been removed",
            "this video is no longer available",
            "this video is private",
            "private video",
            "account associated with this video has been terminated",
            "not made this video available in your country",
            "blocked it in your country",
            "copyright claim",
        ]
        .iter()
        .any(|s| line.contains(s))
    {
        return Some(SourceError::Removed(
            "YouTube no longer offers this video".into(),
        ));
    }
    if [
        "429",
        "too many requests",
        "timed out",
        "network is unreachable",
        "failed to resolve",
        "connection reset",
        "connection refused",
        "urlopen error",
        "http error 5",
    ]
    .iter()
    .any(|s| line.contains(s))
    {
        Some(SourceError::Network(
            "The media service is unreachable or rate-limited".into(),
        ))
    } else if line.contains("requested format is not available")
        || line.contains("no video formats found")
    {
        Some(SourceError::Unsupported(
            "No accessible media format".into(),
        ))
    } else if [
        "incomplete data",
        "incomplete playlist",
        "unable to download api page",
        "unable to download page",
        "giving up after",
        "unable to extract continuation",
    ]
    .iter()
    .any(|x| line.contains(x))
    {
        Some(SourceError::Incomplete(
            "The source did not return every page".into(),
        ))
    } else if [
        "sign in",
        "not available",
        "unavailable",
        "private video",
        "removed by",
        "this video is restricted",
    ]
    .iter()
    .any(|s| line.contains(s))
        && line.contains("error")
    {
        Some(SourceError::Unavailable(
            "This recording is unavailable while signed out".into(),
        ))
    } else {
        None
    }
}
// Limit one record while it is being read, including output without a newline.
pub(crate) fn read_lines(
    r: impl Read,
    limit: usize,
    mut consume: impl FnMut(&str, bool) -> bool,
) -> io::Result<()> {
    let mut r = BufReader::new(r);
    let mut line = Vec::new();
    loop {
        let bytes = r.fill_buf()?;
        let eof = bytes.is_empty();
        let newline = bytes.iter().position(|&c| c == b'\n');
        let len = newline.unwrap_or(bytes.len());
        if line.len() + len > limit {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Worker record exceeds size limit",
            ));
        }
        line.extend_from_slice(&bytes[..len]);
        r.consume(len + usize::from(newline.is_some()));
        if newline.is_some() || (eof && !line.is_empty()) {
            let s = std::str::from_utf8(&line).map_err(|_| {
                io::Error::new(io::ErrorKind::InvalidData, "Worker output was not UTF-8")
            })?;
            if !consume(s.trim_end_matches('\r'), newline.is_some()) {
                break;
            }
            line.clear();
        }
        if eof {
            break;
        }
    }
    Ok(())
}
pub(crate) fn spawn_worker(cmd: &mut Command) -> Result<(Child, OwnedHandle), SourceError> {
    let job = job()?;
    let mut child = cmd
        .creation_flags(CREATE_SUSPENDED | CREATE_NO_WINDOW)
        .spawn()
        .map_err(|_| SourceError::ExtractorStart)?;
    if let Err(err) = attach_and_resume(&job, &child) {
        let _ = child.kill();
        let _ = child.wait();
        return Err(err.into());
    }
    Ok((child, job))
}

fn handle(raw: HANDLE) -> io::Result<OwnedHandle> {
    if raw.is_null() || raw == INVALID_HANDLE_VALUE {
        Err(io::Error::last_os_error())
    } else {
        Ok(unsafe { OwnedHandle::from_raw_handle(raw) })
    }
}
fn job() -> io::Result<OwnedHandle> {
    unsafe {
        let job = handle(CreateJobObjectW(std::ptr::null(), std::ptr::null()))?;
        let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        if SetInformationJobObject(
            job.as_raw_handle(),
            JobObjectExtendedLimitInformation,
            &info as *const _ as _,
            std::mem::size_of_val(&info) as u32,
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(job)
    }
}
// Spawn suspended so a helper cannot create descendants before it belongs to our job.
fn attach_and_resume(job: &OwnedHandle, child: &Child) -> io::Result<()> {
    unsafe {
        if AssignProcessToJobObject(job.as_raw_handle(), child.as_raw_handle()) == 0 {
            return Err(io::Error::last_os_error());
        }
        let snap = handle(CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0))?;
        let mut entry: THREADENTRY32 = std::mem::zeroed();
        entry.dwSize = std::mem::size_of_val(&entry) as u32;
        let mut found = Thread32First(snap.as_raw_handle(), &mut entry);
        while found != 0 {
            if entry.th32OwnerProcessID == child.id() {
                let h = handle(OpenThread(THREAD_SUSPEND_RESUME, 0, entry.th32ThreadID))?;
                if ResumeThread(h.as_raw_handle()) == u32::MAX {
                    return Err(io::Error::last_os_error());
                }
                return Ok(());
            }
            found = Thread32Next(snap.as_raw_handle(), &mut entry);
        }
        Err(io::Error::new(
            io::ErrorKind::NotFound,
            "Suspended worker thread missing",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::{classify, error_video_id, SourceError};

    #[test]
    fn only_explicit_diagnostics_identify_private_playlists() {
        let error = |message| classify(&format!("ERROR: [youtube:tab] PLfixture: {message}"));
        for message in [
            "This playlist is private",
            "Private playlist. Sign in to view.",
        ] {
            assert_eq!(error(message), Some(SourceError::PrivatePlaylist));
        }
        for message in [
            "The playlist does not exist",
            "This playlist is unavailable or private",
            "This playlist is private, or it does not exist",
            "This playlist is inaccessible: it doesn't exist, or the playlist is private",
        ] {
            assert_eq!(
                error(message),
                Some(SourceError::Unavailable(
                    crate::catalog::PLAYLIST_LINK_HINT.into()
                ))
            );
        }
    }

    #[test]
    fn error_video_id_reads_id_from_youtube_error_line() {
        assert_eq!(
            error_video_id("ERROR: [youtube] dQw4w9WgXcQ: Video unavailable"),
            Some("dQw4w9WgXcQ")
        );
        assert_eq!(error_video_id("ERROR: Sign in to watch"), None);
        assert_eq!(
            error_video_id("WARNING: [youtube] dQw4w9WgXcQ: retrying"),
            Some("dQw4w9WgXcQ")
        );
    }

    #[test]
    fn only_video_specific_errors_mark_a_recording_as_removed() {
        for line in [
            "ERROR: [youtube] abcdefghijk: Video unavailable",
            // yt-dlp 2026.11.23 for a missing ID.
            "ERROR: [youtube] aaaaaaaaaab: This video is unavailable",
            "ERROR: [youtube] abcdefghijk: Video unavailable. This video has been removed by the uploader",
            "ERROR: [youtube] abcdefghijk: Private video. Sign in if you've been granted access to this video",
            "ERROR: [youtube] abcdefghijk: The uploader has not made this video available in your country",
            "ERROR: [youtube] abcdefghijk: Video unavailable. This video is no longer available due to a copyright claim by X",
        ] {
            assert!(matches!(classify(line), Some(SourceError::Removed(_))), "{line}");
        }
        for line in [
            "ERROR: [youtube] abcdefghijk: Sign in to confirm you\u{2019}re not a bot. Use --cookies-from-browser",
            "ERROR: [youtube] abcdefghijk: Video unavailable. This content isn\u{2019}t available, try again later.",
        ] {
            assert!(matches!(classify(line), Some(SourceError::Network(_))), "{line}");
        }
        assert!(matches!(
            classify("ERROR: [youtube] abcdefghijk: Sign in to confirm your age. This video may be inappropriate for some users."),
            Some(SourceError::Unavailable(_))
        ));
        assert_eq!(
            classify("WARNING: [youtube] Video unavailable in one client, retrying (1/3)"),
            None
        );
    }
}

pub(crate) fn metadata_artists(value: &Value) -> Vec<String> {
    let mut artists: Vec<String> = value["artists"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|artist| !artist.trim().is_empty())
        .map(str::to_owned)
        .collect();
    if artists.is_empty() {
        artists.extend(
            value["artist"]
                .as_str()
                .filter(|artist| !artist.trim().is_empty())
                .map(str::to_owned),
        );
    }
    artists
}
