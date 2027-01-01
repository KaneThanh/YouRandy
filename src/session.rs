//! The application owner runs returned effects in order on one event loop. Before
//! replacing a persisted queue, dispatch PrepareReplacement and commit only on
//! ReplacementReady. A failed commit leaves the current playback intact.
use std::collections::VecDeque;
use std::time::{Duration, Instant};

use crate::catalog::{TrackId, VideoId};
use crate::formats::ResolvedStream;
use crate::player::PlayerEvent;
use crate::store::{Checkpoint, SessionSnapshot};

const PERIOD: Duration = Duration::from_secs(5);
const HEARD_MS: u64 = 5_000;

#[derive(Debug)]
pub enum Input {
    /// The store has explicitly removed the queue, for example on disconnect.
    Discard,
    PrepareReplacement,
    CancelReplacement,
    Committed(SessionSnapshot),
    Resume(SessionSnapshot),
    ResumeAt(SessionSnapshot, usize),
    PlayAt(usize),
    ReplayOrder,
    Play,
    Pause,
    Next,
    Back,
    Retry,
    Exit,
    Timer,
    SeekAccepted {
        generation: u64,
        position_ms: u64,
    },
    Resolved {
        generation: u64,
        result: Result<(VideoId, ResolvedStream), Failure>,
    },
    Player(PlayerEvent),
    /// Report a classified failure from the source or playback adapter instead
    /// of forwarding its generic player failure. libmpv's generic error alone
    /// cannot distinguish expiry, individual unavailability, or seek support.
    Failed {
        generation: u64,
        cause: Failure,
    },
    Saved {
        id: u64,
        result: Result<(), String>,
    },
}

#[derive(Debug)]
pub enum Failure {
    Network(String),
    Unavailable(String),
    NeedsRecording(String),
    /// The video is gone from YouTube; skip it without counting toward the consecutive-failure limit.
    Removed(String),
    Expired(String),
    SeekUnsupported(String),
}

#[derive(Debug)]
pub enum Effect {
    /// Cancel resolution and stop any player belonging to this generation.
    Cancel {
        generation: u64,
    },
    Resolve {
        generation: u64,
        track: TrackId,
    },
    Load {
        generation: u64,
        stream: ResolvedStream,
        offset_ms: u64,
        paused: bool,
    },
    SetPaused(bool),
    Checkpoint {
        id: u64,
        value: Checkpoint,
    },
    /// Arm a one-shot timer. A superseded timer firing is harmless.
    Schedule(Instant),
    Status(String),
    ReplacementReady,
    /// Commit a new session using this snapshot's saved order and pin count.
    /// Return Committed on success, keeping the finished snapshot on failure.
    Replay {
        session_id: i64,
    },
    Shutdown,
}

#[derive(Default, PartialEq, Eq)]
enum Phase {
    #[default]
    Idle,
    RetryStreamAt(Instant),
    Resolving,
    Loaded,
    Waiting,
}

#[derive(Clone, Copy)]
enum AfterSave {
    Replacement,
    Replay(i64),
    Exit,
}

#[derive(Default)]
struct TrackFailures {
    consecutive: usize,
    needs_recording: usize,
}

#[derive(Default)]
pub struct Session {
    snapshot: Option<SessionSnapshot>,
    phase: Phase,
    generation: u64,
    backwards: bool,
    failures: TrackFailures,
    stream_retries: u8,
    load_offset_ms: u64,
    want_pause: bool,
    observed_pause: bool,
    restarted: bool,
    buffering: bool,
    cache_percent: Option<u8>,
    seeking: bool,
    seek_pending: bool,
    audible_since: Option<Instant>,
    // Keep fractional milliseconds across player callbacks and revisits.
    fractional_ns: Vec<u32>,
    checkpoint_heard_ms: u64,
    timer: Option<Instant>,
    pending: VecDeque<Checkpoint>,
    saving: Option<u64>,
    save_serial: u64,
    retry_at: Option<Instant>,
    after_save: Option<AfterSave>,
    exiting: bool,
}

impl Session {
    pub fn snapshot(&self) -> Option<&SessionSnapshot> {
        self.snapshot.as_ref()
    }

    pub fn waiting_for_retry(&self) -> bool {
        self.phase == Phase::Waiting
    }

    pub fn playing(&self) -> bool {
        self.audible_since.is_some()
    }

    pub fn loaded_generation(&self) -> Option<u64> {
        (self.phase == Phase::Loaded).then_some(self.generation)
    }

    pub(crate) fn seek_pending(&self) -> bool {
        self.seek_pending
    }

    pub fn play_requested(&self) -> bool {
        matches!(
            self.phase,
            Phase::RetryStreamAt(_) | Phase::Resolving | Phase::Loaded
        ) && !self.want_pause
    }

    pub fn loading(&self) -> bool {
        self.play_requested() && !self.playing()
    }

    pub(crate) fn buffering_percent(&self) -> Option<u8> {
        if self.buffering {
            self.cache_percent
        } else {
            None
        }
    }

    pub fn deadline(&self) -> Option<Instant> {
        self.timer
    }

    pub fn dispatch(&mut self, input: Input, now: Instant) -> Vec<Effect> {
        let mut effects = Vec::new();
        self.account(now);
        let (input, start_at) = match input {
            Input::ResumeAt(saved, index) if saved.entries.get(index).is_some() => {
                (Input::Resume(saved), Some(index))
            }
            input => (input, None),
        };
        if matches!(input, Input::Timer) {
            self.timer = None;
            if self.retry_at.is_some_and(|at| now >= at) {
                self.retry_at = None;
            }
        }
        match input {
            Input::Saved { id, result } if self.saving == Some(id) => {
                self.saving = None;
                match result {
                    Ok(()) => {
                        self.pending.pop_front();
                    }
                    Err(reason) => {
                        let mut message = format!("Could not save playback: {reason}");
                        if self.exiting {
                            message.push_str(". Choose Retry to save, or Exit again to keep the last successful checkpoint.");
                        }
                        effects.push(Effect::Status(message));
                        self.retry_at = Some(now + PERIOD);
                    }
                }
            }
            Input::Retry if self.retry_at.is_some() => {
                self.retry_at = None;
            }
            Input::Exit if self.exiting && self.retry_at.is_some() => {
                self.pending.clear();
                self.retry_at = None;
            }
            _ if self.exiting => {}
            Input::Discard => {
                self.cancel(&mut effects);
                *self = Self {
                    generation: self.generation,
                    save_serial: self.save_serial,
                    ..Self::default()
                };
            }
            Input::CancelReplacement => {
                if matches!(self.after_save, Some(AfterSave::Replacement)) {
                    self.after_save = None;
                }
            }
            Input::PrepareReplacement | Input::ReplayOrder | Input::Exit => {
                let action = match input {
                    Input::Exit => {
                        self.exiting = true;
                        self.retry_at = None;
                        self.cancel(&mut effects);
                        Some(AfterSave::Exit)
                    }
                    Input::ReplayOrder => self
                        .snapshot
                        .as_ref()
                        .filter(|s| s.finished)
                        .map(|s| AfterSave::Replay(s.session_id)),
                    _ => Some(AfterSave::Replacement),
                };
                if let Some(action) = action {
                    self.after_save = Some(action);
                    self.checkpoint_current();
                }
            }
            Input::Resume(s)
                if self
                    .snapshot
                    .as_ref()
                    .is_some_and(|old| old.session_id == s.session_id) => {}
            Input::Committed(s) | Input::Resume(s) => {
                if s.entries.get(s.cursor).is_none() {
                    effects.push(Effect::Status("Invalid saved queue position".into()));
                } else {
                    self.cancel(&mut effects);
                    self.pending.clear();
                    self.saving = None;
                    self.after_save = None;
                    self.retry_at = None;
                    self.want_pause = false;
                    self.backwards = false;
                    self.failures = TrackFailures::default();
                    self.stream_retries = 0;
                    self.fractional_ns = vec![0; s.entries.len()];
                    let finished = s.finished;
                    self.snapshot = Some(s);
                    if let Some(index) = start_at {
                        self.play_at(index, &mut effects);
                    } else if finished {
                        effects.push(Effect::Status(
                            "Queue finished. Replay this order to start again.".into(),
                        ));
                    } else {
                        self.resolve(&mut effects);
                    }
                }
            }
            Input::PlayAt(index)
                if self
                    .snapshot
                    .as_ref()
                    .is_some_and(|s| index < s.entries.len()) =>
            {
                self.play_at(index, &mut effects);
            }
            Input::Next | Input::Back if self.snapshot.is_some() => {
                self.failures = TrackFailures::default();
                self.backwards = matches!(input, Input::Back);
                self.navigate(false, &mut effects);
            }
            Input::Pause | Input::Play if self.snapshot.is_some() => {
                let paused = matches!(input, Input::Pause);
                self.want_pause = paused;
                if self.phase == Phase::Loaded {
                    if paused {
                        self.observed_pause = true;
                    }
                    effects.push(Effect::SetPaused(paused));
                }
                if paused {
                    self.checkpoint_current();
                }
            }
            Input::Timer if matches!(self.phase, Phase::RetryStreamAt(at) if now >= at) => {
                self.resolve(&mut effects);
            }
            Input::Retry if self.phase == Phase::Waiting => {
                self.failures = TrackFailures::default();
                self.stream_retries = 0;
                self.resolve(&mut effects);
            }
            Input::SeekAccepted {
                generation,
                position_ms,
            } if self.loaded_generation() == Some(generation) => {
                self.seek_pending = true;
                self.restarted = false;
                self.snapshot.as_mut().unwrap().offset_ms = position_ms;
                self.checkpoint_current();
            }
            Input::Resolved { generation, result }
                if generation == self.generation && self.phase == Phase::Resolving =>
            {
                match result {
                    Ok((video, stream)) => {
                        let s = self.snapshot.as_mut().unwrap();
                        if s.video_id.as_ref() != Some(&video) {
                            s.offset_ms = 0;
                        }
                        s.video_id = Some(video);
                        self.phase = Phase::Loaded;
                        self.observed_pause = self.want_pause;
                        self.load_offset_ms = s.offset_ms;
                        effects.push(Effect::Load {
                            generation,
                            stream,
                            offset_ms: s.offset_ms,
                            paused: self.want_pause,
                        });
                    }
                    Err(cause) => self.fail(cause, now, &mut effects),
                }
            }
            Input::Failed { generation, cause }
                if generation == self.generation
                    && matches!(self.phase, Phase::Loaded | Phase::Resolving) =>
            {
                self.fail(cause, now, &mut effects)
            }
            Input::Player(e)
                if e.generation() == self.generation && self.phase == Phase::Loaded =>
            {
                match e {
                    PlayerEvent::PlaybackRestarted { .. } => {
                        self.restarted = true;
                        self.seek_pending = false;
                        self.failures = TrackFailures::default();
                    }
                    PlayerEvent::Progress { position_ms, .. } => {
                        if !self.seek_pending {
                            self.snapshot.as_mut().unwrap().offset_ms = position_ms;
                        }
                    }
                    PlayerEvent::Paused { paused, .. } => {
                        self.observed_pause = paused;
                        if paused {
                            self.checkpoint_current();
                        }
                    }
                    PlayerEvent::Buffering { buffering, .. } => self.buffering = buffering,
                    PlayerEvent::CachePercent { percent, .. } => self.cache_percent = Some(percent),
                    PlayerEvent::Seeking { seeking, .. } => {
                        self.seeking = seeking;
                        if seeking {
                            // libmpv restarts output after completing the seek.
                            self.restarted = false;
                        }
                    }
                    PlayerEvent::Eof { .. } => {
                        self.backwards = false;
                        self.failures = TrackFailures::default();
                        self.navigate(false, &mut effects);
                    }
                    PlayerEvent::Failed { error, .. } => {
                        effects.push(Effect::Status(error.to_string()));
                        self.wait(&mut effects);
                    }
                    PlayerEvent::Stopped { .. } => {
                        effects.push(Effect::Status("Playback stopped".into()));
                        self.wait(&mut effects);
                    }
                    PlayerEvent::Ready { .. }
                    | PlayerEvent::Duration { .. }
                    | PlayerEvent::Seekable { .. } => {}
                }
            }
            _ => {}
        }

        if let Some(s) = self.snapshot.as_mut() {
            let entry = &mut s.entries[s.cursor];
            if (!entry.counted && entry.heard_ms >= HEARD_MS)
                || entry.heard_ms.saturating_sub(self.checkpoint_heard_ms) >= HEARD_MS
            {
                self.checkpoint_current();
            }
        }
        if self.phase == Phase::Loaded
            && self.restarted
            && !self.want_pause
            && !self.observed_pause
            && !self.buffering
            && !self.seeking
        {
            self.audible_since = Some(now);
        }
        self.flush(&mut effects);
        self.schedule(now, &mut effects);
        effects
    }

    fn account(&mut self, now: Instant) {
        if let Some(start) = self.audible_since.take() {
            let s = self.snapshot.as_mut().unwrap();
            let fraction = &mut self.fractional_ns[s.cursor];
            let duration =
                now.saturating_duration_since(start) + Duration::from_nanos(u64::from(*fraction));
            *fraction = duration.subsec_nanos() % 1_000_000;
            let entry = &mut s.entries[s.cursor];
            entry.heard_ms = entry.heard_ms.saturating_add(duration.as_millis() as u64);
        }
    }

    fn schedule(&mut self, now: Instant, effects: &mut Vec<Effect>) {
        let playback = self.audible_since.map(|_| {
            let s = self.snapshot.as_ref().unwrap();
            let entry = &s.entries[s.cursor];
            let periodic = self.checkpoint_heard_ms.saturating_add(HEARD_MS);
            let target = if entry.counted {
                periodic
            } else {
                periodic.min(HEARD_MS)
            };
            let remaining = Duration::from_millis(target.saturating_sub(entry.heard_ms))
                .saturating_sub(Duration::from_nanos(u64::from(
                    self.fractional_ns[s.cursor],
                )));
            now + remaining
        });
        let stream_retry = match self.phase {
            Phase::RetryStreamAt(at) => Some(at),
            _ => None,
        };
        let next = playback
            .into_iter()
            .chain(self.retry_at)
            .chain(stream_retry)
            .min();
        if self.timer != next {
            self.timer = next;
            if let Some(deadline) = next {
                effects.push(Effect::Schedule(deadline));
            }
        }
    }

    fn checkpoint_current(&mut self) {
        if let Some(s) = &self.snapshot {
            self.checkpoint(s.cursor);
        }
    }

    fn checkpoint(&mut self, index: usize) {
        let s = self.snapshot.as_mut().unwrap();
        let entry = &mut s.entries[index];
        entry.counted |= entry.heard_ms >= HEARD_MS;
        let update = Checkpoint {
            session_id: s.session_id,
            entry_index: index,
            heard_ms: entry.heard_ms,
            cursor: s.cursor,
            offset_ms: s.offset_ms,
            video_id: s.video_id.clone(),
            finished: s.finished,
        };
        self.checkpoint_heard_ms = s.entries[s.cursor].heard_ms;
        // An issued write (including a failed attempt awaiting retry) stays at
        // the front. New absolute values supersede unissued writes for that entry.
        if let Some(last) = self
            .pending
            .iter()
            .enumerate()
            .skip(1)
            .find_map(|(i, pending)| (pending.entry_index == index).then_some(i))
        {
            self.pending.remove(last);
        }
        self.pending.push_back(update);
    }

    fn flush(&mut self, effects: &mut Vec<Effect>) {
        if self.saving.is_some() || self.retry_at.is_some() {
            return;
        }
        if let Some(value) = self.pending.front() {
            self.save_serial += 1;
            self.saving = Some(self.save_serial);
            effects.push(Effect::Checkpoint {
                id: self.save_serial,
                value: value.clone(),
            });
        } else if let Some(action) = self.after_save.take() {
            effects.push(match action {
                AfterSave::Replacement => Effect::ReplacementReady,
                AfterSave::Replay(session_id) => Effect::Replay { session_id },
                AfterSave::Exit => Effect::Shutdown,
            });
        }
    }

    fn cancel(&mut self, effects: &mut Vec<Effect>) {
        if matches!(self.phase, Phase::Resolving | Phase::Loaded) {
            effects.push(Effect::Cancel {
                generation: self.generation,
            });
        }
        self.phase = Phase::Idle;
        self.audible_since = None;
    }

    fn resolve(&mut self, effects: &mut Vec<Effect>) {
        self.cancel(effects);
        let s = self.snapshot.as_ref().unwrap();
        self.checkpoint_heard_ms = s.entries[s.cursor].heard_ms;
        self.generation += 1;
        self.phase = Phase::Resolving;
        self.restarted = false;
        self.buffering = false;
        self.cache_percent = None;
        self.seeking = false;
        self.seek_pending = false;
        effects.push(Effect::Resolve {
            generation: self.generation,
            track: s.entries[s.cursor].id.clone(),
        });
    }

    fn play_at(&mut self, index: usize, effects: &mut Vec<Effect>) {
        // A click can supersede a replay that was waiting for a checkpoint retry.
        if matches!(self.after_save, Some(AfterSave::Replay(_))) {
            self.after_save = None;
        }
        self.want_pause = false;
        self.backwards = false;
        self.failures = TrackFailures::default();
        self.snapshot.as_mut().unwrap().finished = false;
        self.move_to(index, effects);
    }

    fn move_to(&mut self, index: usize, effects: &mut Vec<Effect>) {
        let s = self.snapshot.as_mut().unwrap();
        let old = s.cursor;
        s.cursor = index;
        s.offset_ms = 0;
        s.video_id = None;
        self.checkpoint(old);
        self.stream_retries = 0;
        self.resolve(effects);
    }

    fn navigate(&mut self, skipping: bool, effects: &mut Vec<Effect>) {
        let s = self.snapshot.as_mut().unwrap();
        if s.finished {
            return;
        }
        let old = s.cursor;
        let next = if self.backwards {
            old.checked_sub(1)
        } else {
            (old + 1 < s.entries.len()).then_some(old + 1)
        };
        if let Some(next) = next {
            self.move_to(next, effects);
        } else if skipping {
            self.wait(effects);
        } else if !self.backwards {
            // Only EOF and explicit Next wrap. Failed tracks must not loop forever.
            self.move_to(0, effects);
        }
    }

    fn wait(&mut self, effects: &mut Vec<Effect>) {
        self.checkpoint_current();
        self.cancel(effects);
        self.phase = Phase::Waiting;
    }

    fn fail(&mut self, cause: Failure, now: Instant, effects: &mut Vec<Effect>) {
        let detail = match &cause {
            Failure::Network(s)
            | Failure::Unavailable(s)
            | Failure::NeedsRecording(s)
            | Failure::Removed(s)
            | Failure::Expired(s)
            | Failure::SeekUnsupported(s) => s,
        };
        effects.push(Effect::Status(detail.clone()));
        match cause {
            Failure::Expired(_) if self.stream_retries < 2 => {
                self.stream_retries += 1;
                self.checkpoint_current();
                if self.stream_retries == 1 {
                    effects.push(Effect::Status(
                        "The audio stream stopped unexpectedly. Requesting a fresh stream.".into(),
                    ));
                    self.resolve(effects);
                } else {
                    // A fresh URL can fail during the same brief outage.
                    self.cancel(effects);
                    self.phase = Phase::RetryStreamAt(now + Duration::from_secs(2));
                    effects.push(Effect::Status("Retrying playback in 2 seconds.".into()));
                }
            }
            Failure::SeekUnsupported(_)
                if self.phase == Phase::Loaded && self.load_offset_ms != 0 =>
            {
                self.snapshot.as_mut().unwrap().offset_ms = 0;
                effects.push(Effect::Status(
                    "Seeking unavailable. Restarting the same track from the beginning.".into(),
                ));
                self.checkpoint_current();
                self.resolve(effects);
            }
            // A confirmed removal says nothing about the source as a whole, so the skip is unlimited.
            Failure::Removed(_) => {
                self.failures.needs_recording = 0;
                self.navigate(true, effects);
            }
            Failure::Unavailable(_) | Failure::NeedsRecording(_) => {
                self.failures.consecutive += 1;
                if matches!(cause, Failure::NeedsRecording(_)) {
                    self.failures.needs_recording += 1;
                } else {
                    self.failures.needs_recording = 0;
                }
                if self.failures.consecutive < 3 {
                    self.navigate(true, effects);
                } else {
                    if self.failures.needs_recording == 3 {
                        let has_next = self
                            .snapshot
                            .as_ref()
                            .is_some_and(|saved| saved.cursor + 1 < saved.entries.len());
                        let guidance = if has_next {
                            "Press Next to continue, or choose a recording in Needs a recording and retry playback."
                        } else {
                            "Choose a recording in Needs a recording, then retry playback."
                        };
                        effects.push(Effect::Status(format!(
                            "Playback paused. 3 tracks in a row need a recording. {guidance}"
                        )));
                    }
                    self.wait(effects);
                }
            }
            _ => self.wait(effects),
        }
    }
}
