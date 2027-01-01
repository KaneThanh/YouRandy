use std::{
    collections::BTreeMap,
    ffi::{c_char, c_int, c_ulong, c_void, CStr, CString},
    fmt,
    path::Path,
    ptr::{null, null_mut, NonNull},
    time::{Duration, Instant},
};

use libloading::os::windows::{
    Library, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32,
};

use crate::formats::ResolvedStream;

const LIBRARY_NAME: &str = "libmpv-2.dll";
const MINIMUM_API: u32 = (2 << 16) | 5;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AudioOutput {
    Default,
    Null,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PlayerError(String, bool);

impl PlayerError {
    fn message(message: String) -> Self {
        Self(message, false)
    }

    fn stream(message: String, status: c_int) -> Self {
        // libmpv cannot tell whether these errors were caused by an expired
        // URL. The session can request fresh links before pausing.
        Self(
            message,
            matches!(status, ERROR_LOADING_FAILED | ERROR_GENERIC),
        )
    }

    pub(crate) fn may_refresh_stream(&self) -> bool {
        self.1
    }
}

impl fmt::Display for PlayerError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for PlayerError {}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PlayerEvent {
    Ready {
        generation: u64,
    },
    PlaybackRestarted {
        generation: u64,
    },
    Progress {
        generation: u64,
        position_ms: u64,
    },
    Duration {
        generation: u64,
        duration_ms: Option<u64>,
    },
    Paused {
        generation: u64,
        paused: bool,
    },
    CachePercent {
        generation: u64,
        percent: u8,
    },
    Buffering {
        generation: u64,
        buffering: bool,
    },
    Seeking {
        generation: u64,
        seeking: bool,
    },
    Seekable {
        generation: u64,
        seekable: bool,
    },
    Eof {
        generation: u64,
    },
    Stopped {
        generation: u64,
    },
    Failed {
        generation: u64,
        error: PlayerError,
    },
}

impl PlayerEvent {
    pub fn generation(&self) -> u64 {
        match *self {
            Self::Ready { generation }
            | Self::PlaybackRestarted { generation }
            | Self::Progress { generation, .. }
            | Self::Duration { generation, .. }
            | Self::Paused { generation, .. }
            | Self::CachePercent { generation, .. }
            | Self::Buffering { generation, .. }
            | Self::Seeking { generation, .. }
            | Self::Seekable { generation, .. }
            | Self::Eof { generation }
            | Self::Stopped { generation }
            | Self::Failed { generation, .. } => generation,
        }
    }
}

type Wakeup = Box<dyn Fn() + Send + Sync>;
type Handle = *mut c_void;

pub struct Player {
    api: Api,
    handle: NonNull<c_void>,
    wakeup: Option<Box<Wakeup>>,
    entries: EntryGenerations,
    pending_event: Option<PlayerEvent>,
}

impl Player {
    pub fn open() -> Result<Self, PlayerError> {
        let executable =
            std::env::current_exe().map_err(|error| PlayerError::message(error.to_string()))?;
        let directory = executable.parent().ok_or_else(|| {
            PlayerError::message("The executable directory is unavailable".into())
        })?;
        Self::open_from(directory, AudioOutput::Default)
    }

    pub fn open_from(directory: &Path, output: AudioOutput) -> Result<Self, PlayerError> {
        let path = std::path::absolute(directory)
            .map_err(|error| PlayerError::message(error.to_string()))?
            .join(LIBRARY_NAME);
        let api = Api::load(&path)?;
        let version = unsafe { (api.client_api_version)() } as u32;
        if version >> 16 != 2 || version < MINIMUM_API {
            return Err(PlayerError::message(format!(
                "libmpv client API {}.{} is unsupported. Use libmpv 0.40 or later with API 2.x",
                version >> 16,
                version & 0xffff
            )));
        }

        let handle = NonNull::new(unsafe { (api.create)() })
            .ok_or_else(|| PlayerError::message("libmpv could not create a player".into()))?;
        let player = Self {
            api,
            handle,
            wakeup: None,
            entries: EntryGenerations::default(),
            pending_event: None,
        };
        for (name, value) in [
            (c"config", c"no"),
            (c"terminal", c"no"),
            (c"idle", c"yes"),
            (c"vid", c"no"),
            (c"sid", c"no"),
            (c"force-window", c"no"),
            (c"ytdl", c"no"),
            (c"load-scripts", c"no"),
            (c"autoload-files", c"no"),
            (c"input-media-keys", c"no"),
            (c"prefetch-playlist", c"no"),
            (c"demuxer-max-bytes", c"8MiB"),
            (c"demuxer-max-back-bytes", c"4MiB"),
            (c"cache-on-disk", c"no"),
            (c"network-timeout", c"20"),
            (c"tls-verify", c"yes"),
        ] {
            player.option(name, value)?;
        }
        if output == AudioOutput::Null {
            player.option(c"ao", c"null")?;
        }
        let status = unsafe { (player.api.initialize)(handle.as_ptr()) };
        player.api.check("initialize playback", status)?;
        for (id, name, format) in [
            (POSITION, c"time-pos", FORMAT_DOUBLE),
            (DURATION, c"duration", FORMAT_DOUBLE),
            (PAUSE, c"pause", FORMAT_FLAG),
            (BUFFERING, c"paused-for-cache", FORMAT_FLAG),
            (CACHE_PERCENT, c"cache-buffering-state", FORMAT_INT64),
            (SEEKING, c"seeking", FORMAT_FLAG),
            (SEEKABLE, c"seekable", FORMAT_FLAG),
        ] {
            let status = unsafe {
                (player.api.observe_property)(handle.as_ptr(), id, name.as_ptr(), format)
            };
            player.api.check("observe playback state", status)?;
        }
        Ok(player)
    }

    pub fn set_wakeup_callback(&mut self, callback: impl Fn() + Send + Sync + 'static) {
        // A second box gives the trait object a stable, thin pointer for C.
        let mut callback: Box<Wakeup> = Box::new(Box::new(callback));
        unsafe {
            (self.api.set_wakeup_callback)(
                self.handle.as_ptr(),
                Some(wakeup_callback),
                (&mut *callback as *mut Wakeup).cast(),
            )
        };
        self.wakeup = Some(callback);
    }

    pub fn load(
        &mut self,
        generation: u64,
        stream: ResolvedStream,
        offset_ms: u64,
        paused: bool,
    ) -> Result<(), PlayerError> {
        let url = player_string(stream.url)?;
        let offset = player_string(format!("{}.{:03}", offset_ms / 1000, offset_ms % 1000))?;
        let mut keys = vec![c"start".as_ptr(), c"http-header-fields-clr".as_ptr()];
        let mut values = vec![Node::string(&offset), Node::string(c"")];

        let headers = stream
            .headers
            .into_iter()
            .map(|(name, value)| request_header(&name, &value))
            .collect::<Result<Vec<_>, _>>()?;
        for header in &headers {
            // One append per value preserves commas and other header punctuation.
            keys.push(c"http-header-fields-append".as_ptr());
            values.push(Node::string(header));
        }
        let mut options = NodeList {
            count: values.len() as c_int,
            values: values.as_mut_ptr(),
            keys: keys.as_mut_ptr(),
        };
        let mut arguments = [
            Node::string(c"loadfile"),
            Node::string(&url),
            Node::string(c"replace"),
            Node::string(c"-1"),
            Node::list(FORMAT_NODE_MAP, &mut options),
        ];
        let mut argument_list = NodeList {
            count: arguments.len() as c_int,
            values: arguments.as_mut_ptr(),
            keys: null_mut(),
        };
        let mut command = Node::list(FORMAT_NODE_ARRAY, &mut argument_list);
        let mut result = Node::empty();

        self.set_pause(paused)?;
        let status =
            unsafe { (self.api.command_node)(self.handle.as_ptr(), &mut command, &mut result) };
        self.api.check("load stream", status)?;
        // libmpv attaches the ID to the command result atomically, including for a
        // file that reaches EOF before the next event is read.
        let entry = result.get_int(c"playlist_entry_id");
        unsafe { (self.api.free_node_contents)(&mut result) };
        let Some(entry) = entry else {
            self.stop();
            return Err(PlayerError::message(
                "libmpv did not return a playlist entry ID".into(),
            ));
        };
        self.entries
            .requested(entry, PlaybackEntry { generation, paused });
        Ok(())
    }

    pub fn pause(&mut self, paused: bool) -> Result<(), PlayerError> {
        self.set_pause(paused)?;
        if let Some(entry) = self.entries.latest_mut() {
            entry.paused = paused;
        }
        Ok(())
    }

    fn set_pause(&self, paused: bool) -> Result<(), PlayerError> {
        let mut flag = c_int::from(paused);
        let status = unsafe {
            (self.api.set_property)(
                self.handle.as_ptr(),
                c"pause".as_ptr(),
                FORMAT_FLAG,
                (&mut flag as *mut c_int).cast(),
            )
        };
        self.api.check("set pause state", status)
    }

    pub fn set_volume(&self, percent: u8) -> Result<(), PlayerError> {
        let mut volume = f64::from(percent.min(100));
        let status = unsafe {
            (self.api.set_property)(
                self.handle.as_ptr(),
                c"volume".as_ptr(),
                FORMAT_DOUBLE,
                (&mut volume as *mut f64).cast(),
            )
        };
        self.api.check("set playback volume", status)
    }

    pub fn stop(&mut self) {
        let args = [c"stop".as_ptr(), null()];
        unsafe { (self.api.command)(self.handle.as_ptr(), args.as_ptr()) };
    }

    pub fn seek(&self, position_ms: u64) -> Result<(), PlayerError> {
        let target = player_string(format!(
            "{}.{:03}",
            position_ms / 1_000,
            position_ms % 1_000
        ))?;
        let args = [
            c"seek".as_ptr(),
            target.as_ptr(),
            c"absolute+exact".as_ptr(),
            null(),
        ];
        let status = unsafe { (self.api.command)(self.handle.as_ptr(), args.as_ptr()) };
        self.api.check("seek to playback position", status)
    }

    pub fn has_selected_video(&self) -> Result<bool, PlayerError> {
        let mut selected: c_int = 0;
        let status = unsafe {
            (self.api.get_property)(
                self.handle.as_ptr(),
                c"current-tracks/video/selected".as_ptr(),
                FORMAT_FLAG,
                (&mut selected as *mut c_int).cast(),
            )
        };
        // An absent video track has no selected field.
        if status == -10 {
            return Ok(false);
        }
        self.api.check("read video track", status)?;
        Ok(selected != 0)
    }

    pub(crate) fn seekable(&self) -> Result<bool, PlayerError> {
        let mut seekable: c_int = 0;
        let status = unsafe {
            (self.api.get_property)(
                self.handle.as_ptr(),
                c"seekable".as_ptr(),
                FORMAT_FLAG,
                (&mut seekable as *mut c_int).cast(),
            )
        };
        self.api.check("read seek support", status)?;
        Ok(seekable != 0)
    }

    pub fn wait_event(&mut self, timeout: Duration) -> Option<PlayerEvent> {
        if let Some(event) = self.pending_event.take() {
            return Some(event);
        }
        let start = Instant::now();
        loop {
            let remaining = timeout.saturating_sub(start.elapsed());
            let native =
                unsafe { &*(self.api.wait_event)(self.handle.as_ptr(), remaining.as_secs_f64()) };
            if native.id == EVENT_NONE {
                return None;
            }
            if let Some(event) = self.translate(native) {
                return Some(event);
            }
        }
    }

    fn option(&self, name: &CStr, value: &CStr) -> Result<(), PlayerError> {
        let status = unsafe {
            (self.api.set_option_string)(self.handle.as_ptr(), name.as_ptr(), value.as_ptr())
        };
        self.api
            .check(&format!("configure {}", name.to_string_lossy()), status)
    }

    fn translate(&mut self, event: &NativeEvent) -> Option<PlayerEvent> {
        match event.id {
            EVENT_START_FILE => {
                let entry = unsafe { *event.data.cast::<i64>() };
                self.entries.started(entry);
                None
            }
            EVENT_END_FILE => {
                let end = unsafe { &*event.data.cast::<EndFile>() };
                let is_current = self.entries.active == Some(end.entry)
                    && self
                        .entries
                        .pending
                        .last_key_value()
                        .is_none_or(|(id, _)| *id < end.entry);
                let generation = self.entries.ended(end.entry)?;
                match end.reason {
                    END_EOF => Some(PlayerEvent::Eof { generation }),
                    END_STOP | END_QUIT => Some(PlayerEvent::Stopped { generation }),
                    END_ERROR => Some(PlayerEvent::Failed {
                        generation,
                        error: PlayerError::stream(
                            self.api.error("play stream", end.error).0,
                            end.error,
                        ),
                    }),
                    _ => {
                        // A URL may resolve to a file playlist instead of a media stream.
                        // Its entries have no application generation.
                        if is_current {
                            self.stop();
                        }
                        Some(PlayerEvent::Failed {
                            generation,
                            error: PlayerError::message(
                                "libmpv ended the stream unexpectedly".into(),
                            ),
                        })
                    }
                }
            }
            EVENT_FILE_LOADED => {
                let PlaybackEntry { generation, paused } = self.entries.active()?;
                // mpv can send the first pause property update before a file
                // starts. Report the applied pause intent alongside readiness.
                self.pending_event = Some(PlayerEvent::Paused { generation, paused });
                Some(PlayerEvent::Ready { generation })
            }
            EVENT_PLAYBACK_RESTART => Some(PlayerEvent::PlaybackRestarted {
                generation: self.entries.active()?.generation,
            }),
            EVENT_PROPERTY_CHANGE => translate_property(event, self.entries.active()?.generation),
            EVENT_QUEUE_OVERFLOW | EVENT_SHUTDOWN => {
                let generation = self.entries.latest_mut()?.generation;
                self.entries = EntryGenerations::default();
                if event.id == EVENT_QUEUE_OVERFLOW {
                    self.stop();
                }
                Some(PlayerEvent::Failed {
                    generation,
                    error: PlayerError::message("libmpv lost its playback event stream".into()),
                })
            }
            _ => None,
        }
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        // libmpv synchronizes callback updates with running wakeup callbacks.
        // Disable callbacks before dropping userdata or unloading the library.
        unsafe {
            (self.api.set_wakeup_callback)(self.handle.as_ptr(), None, null_mut());
            (self.api.terminate_destroy)(self.handle.as_ptr());
        }
    }
}

unsafe extern "C" fn wakeup_callback(userdata: *mut c_void) {
    let callback = unsafe { &*userdata.cast::<Wakeup>() };
    // Callers should only signal their event loop. Never unwind through libmpv.
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(callback));
}

#[derive(Clone, Copy)]
struct PlaybackEntry {
    generation: u64,
    paused: bool,
}

#[derive(Default)]
struct EntryGenerations {
    pending: BTreeMap<i64, PlaybackEntry>,
    started: BTreeMap<i64, PlaybackEntry>,
    active: Option<i64>,
}

impl EntryGenerations {
    fn requested(&mut self, entry: i64, playback: PlaybackEntry) {
        self.pending.insert(entry, playback);
    }

    fn started(&mut self, entry: i64) {
        self.active = Some(entry);
        if let Some(playback) = self.pending.remove(&entry) {
            self.started.insert(entry, playback);
        }
        // Replacement can remove a load before it starts, with no end event.
        self.pending = self.pending.split_off(&entry);
    }

    fn active(&self) -> Option<PlaybackEntry> {
        self.started.get(&self.active?).copied()
    }

    fn latest_mut(&mut self) -> Option<&mut PlaybackEntry> {
        if let Some(entry) = self.pending.last_entry() {
            return Some(entry.into_mut());
        }
        self.started.get_mut(&self.active?)
    }

    fn ended(&mut self, entry: i64) -> Option<u64> {
        if self.active == Some(entry) {
            self.active = None;
        }
        self.started
            .remove(&entry)
            .or_else(|| self.pending.remove(&entry))
            .map(|playback| playback.generation)
    }
}

fn translate_property(event: &NativeEvent, generation: u64) -> Option<PlayerEvent> {
    let property = unsafe { &*event.data.cast::<NativeProperty>() };
    match (event.reply_userdata, property.format) {
        (POSITION, FORMAT_DOUBLE) => {
            let seconds = unsafe { *property.data.cast::<f64>() };
            seconds.is_finite().then_some(PlayerEvent::Progress {
                generation,
                position_ms: (seconds * 1_000.0).round() as u64,
            })
        }
        (DURATION, FORMAT_DOUBLE) => {
            let seconds = unsafe { *property.data.cast::<f64>() };
            Some(PlayerEvent::Duration {
                generation,
                duration_ms: (seconds.is_finite() && seconds > 0.0)
                    .then(|| (seconds * 1_000.0).round() as u64),
            })
        }
        // The property became unavailable, as when the next file starts loading.
        (DURATION, _) => Some(PlayerEvent::Duration {
            generation,
            duration_ms: None,
        }),
        (PAUSE, FORMAT_FLAG) => Some(PlayerEvent::Paused {
            generation,
            paused: unsafe { *property.data.cast::<c_int>() != 0 },
        }),
        (CACHE_PERCENT, FORMAT_INT64) if !property.data.is_null() => {
            Some(PlayerEvent::CachePercent {
                generation,
                percent: unsafe { *property.data.cast::<i64>() }.clamp(0, 100) as u8,
            })
        }
        (BUFFERING, FORMAT_FLAG) => Some(PlayerEvent::Buffering {
            generation,
            buffering: unsafe { *property.data.cast::<c_int>() != 0 },
        }),
        (SEEKING, FORMAT_FLAG) => Some(PlayerEvent::Seeking {
            generation,
            seeking: unsafe { *property.data.cast::<c_int>() != 0 },
        }),
        (SEEKABLE, format) => Some(PlayerEvent::Seekable {
            generation,
            seekable: format == FORMAT_FLAG && unsafe { *property.data.cast::<c_int>() != 0 },
        }),
        _ => None,
    }
}

fn player_string(value: String) -> Result<CString, PlayerError> {
    CString::new(value).map_err(|_| PlayerError::message("Media input contains a NUL byte".into()))
}

fn request_header(name: &str, value: &str) -> Result<CString, PlayerError> {
    if name.is_empty()
        || !name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^_\x60|~".contains(&byte))
        || value
            .bytes()
            .any(|byte| byte.is_ascii_control() && byte != b'\t')
    {
        return Err(PlayerError::message(
            "Media input contains an invalid HTTP header".into(),
        ));
    }
    player_string(format!("{name}: {value}"))
}

const FORMAT_NONE: c_int = 0;
const FORMAT_STRING: c_int = 1;
const FORMAT_FLAG: c_int = 3;
const FORMAT_INT64: c_int = 4;
const FORMAT_DOUBLE: c_int = 5;
const FORMAT_NODE_ARRAY: c_int = 7;
const FORMAT_NODE_MAP: c_int = 8;

const EVENT_NONE: c_int = 0;
const EVENT_SHUTDOWN: c_int = 1;
const EVENT_START_FILE: c_int = 6;
const EVENT_END_FILE: c_int = 7;
const EVENT_FILE_LOADED: c_int = 8;
const EVENT_PLAYBACK_RESTART: c_int = 21;
const EVENT_PROPERTY_CHANGE: c_int = 22;
const EVENT_QUEUE_OVERFLOW: c_int = 24;
const END_EOF: c_int = 0;
const END_STOP: c_int = 2;
const END_QUIT: c_int = 3;
const END_ERROR: c_int = 4;
const ERROR_LOADING_FAILED: c_int = -13;
const ERROR_GENERIC: c_int = -20;
const POSITION: u64 = 1;
const PAUSE: u64 = 2;
const BUFFERING: u64 = 3;
const SEEKING: u64 = 4;
const DURATION: u64 = 5;
const SEEKABLE: u64 = 6;
const CACHE_PERCENT: u64 = 7;

// These representations mirror the x64 libmpv client header.
#[repr(C)]
struct NativeEvent {
    id: c_int,
    error: c_int,
    reply_userdata: u64,
    data: *mut c_void,
}

#[repr(C)]
struct NativeProperty {
    name: *const c_char,
    format: c_int,
    data: *mut c_void,
}

#[repr(C)]
struct EndFile {
    reason: c_int,
    error: c_int,
    entry: i64,
    insert_entry: i64,
    insert_count: c_int,
}

#[repr(C)]
struct Node {
    value: NodeValue,
    format: c_int,
}

#[repr(C)]
union NodeValue {
    string: *const c_char,
    list: *mut NodeList,
    int64: i64,
}

#[repr(C)]
struct NodeList {
    count: c_int,
    values: *mut Node,
    keys: *mut *const c_char,
}

impl Node {
    fn empty() -> Self {
        Self {
            value: NodeValue { int64: 0 },
            format: FORMAT_NONE,
        }
    }

    fn string(string: &CStr) -> Self {
        Self {
            value: NodeValue {
                string: string.as_ptr(),
            },
            format: FORMAT_STRING,
        }
    }

    fn list(format: c_int, list: &mut NodeList) -> Self {
        Self {
            value: NodeValue { list },
            format,
        }
    }

    fn get_int(&self, key: &CStr) -> Option<i64> {
        if self.format != FORMAT_NODE_MAP {
            return None;
        }
        // The live libmpv result owns both arrays and their strings.
        unsafe {
            let list = &*self.value.list;
            for index in 0..list.count as usize {
                let value = &*list.values.add(index);
                if CStr::from_ptr(*list.keys.add(index)) == key && value.format == FORMAT_INT64 {
                    return Some(value.value.int64);
                }
            }
        }
        None
    }
}

type NativeWakeup = unsafe extern "C" fn(*mut c_void);

struct Api {
    client_api_version: unsafe extern "C" fn() -> c_ulong,
    create: unsafe extern "C" fn() -> Handle,
    initialize: unsafe extern "C" fn(Handle) -> c_int,
    terminate_destroy: unsafe extern "C" fn(Handle),
    error_string: unsafe extern "C" fn(c_int) -> *const c_char,
    set_option_string: unsafe extern "C" fn(Handle, *const c_char, *const c_char) -> c_int,
    set_property: unsafe extern "C" fn(Handle, *const c_char, c_int, *mut c_void) -> c_int,
    get_property: unsafe extern "C" fn(Handle, *const c_char, c_int, *mut c_void) -> c_int,
    observe_property: unsafe extern "C" fn(Handle, u64, *const c_char, c_int) -> c_int,
    command_node: unsafe extern "C" fn(Handle, *mut Node, *mut Node) -> c_int,
    command: unsafe extern "C" fn(Handle, *const *const c_char) -> c_int,
    free_node_contents: unsafe extern "C" fn(*mut Node),
    wait_event: unsafe extern "C" fn(Handle, f64) -> *const NativeEvent,
    set_wakeup_callback: unsafe extern "C" fn(Handle, Option<NativeWakeup>, *mut c_void),
    _library: Library,
}

impl Api {
    fn load(path: &Path) -> Result<Self, PlayerError> {
        let library = unsafe {
            Library::load_with_flags(
                path,
                LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32,
            )
        }
        .map_err(|error| PlayerError::message(format!("Could not load {LIBRARY_NAME}: {error}")))?;
        macro_rules! symbol {
            ($name:ident) => {
                *unsafe { library.get(concat!("mpv_", stringify!($name), "\0").as_bytes()) }
                    .map_err(|error| {
                        PlayerError::message(format!(
                            "Invalid libmpv export {}: {error}",
                            stringify!($name)
                        ))
                    })?
            };
        }

        Ok(Self {
            client_api_version: symbol!(client_api_version),
            create: symbol!(create),
            initialize: symbol!(initialize),
            terminate_destroy: symbol!(terminate_destroy),
            error_string: symbol!(error_string),
            set_option_string: symbol!(set_option_string),
            set_property: symbol!(set_property),
            get_property: symbol!(get_property),
            observe_property: symbol!(observe_property),
            command_node: symbol!(command_node),
            command: symbol!(command),
            free_node_contents: symbol!(free_node_contents),
            wait_event: symbol!(wait_event),
            set_wakeup_callback: symbol!(set_wakeup_callback),
            _library: library,
        })
    }

    fn check(&self, operation: &str, status: c_int) -> Result<(), PlayerError> {
        if status < 0 {
            return Err(self.error(operation, status));
        }
        Ok(())
    }

    fn error(&self, operation: &str, status: c_int) -> PlayerError {
        let detail = unsafe { CStr::from_ptr((self.error_string)(status)) }.to_string_lossy();
        PlayerError::message(format!("Could not {operation}: {detail}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires YOURANDY_LIBMPV_DIR with a compatible x64 libmpv-2.dll"]
    fn volume_changes_reach_libmpv_before_and_after_loading_audio() {
        let directory = std::env::var_os("YOURANDY_LIBMPV_DIR").unwrap();
        let mut player = Player::open_from(Path::new(&directory), AudioOutput::Null).unwrap();
        let read_volume = |player: &Player| {
            let mut volume = 0.0;
            let status = unsafe {
                (player.api.get_property)(
                    player.handle.as_ptr(),
                    c"volume".as_ptr(),
                    FORMAT_DOUBLE,
                    (&mut volume as *mut f64).cast(),
                )
            };
            player.api.check("read volume", status).unwrap();
            volume
        };
        player.set_volume(37).unwrap();
        assert_eq!(read_volume(&player), 37.0);
        let fixture = tempfile::tempdir().unwrap();
        let path = fixture.path().join("silence.au");
        // Sun AU header followed by one second of signed 8-bit mono PCM.
        let mut audio = b".snd".to_vec();
        for field in [24_u32, 8000, 2, 8000, 1] {
            audio.extend_from_slice(&field.to_be_bytes());
        }
        audio.resize(24 + 8000, 0);
        std::fs::write(&path, audio).unwrap();
        let stream = ResolvedStream {
            url: path.to_str().unwrap().into(),
            headers: Default::default(),
            artist: String::new(),
            format_id: "silence".into(),
        };
        player.load(1, stream, 0, false).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            assert!(
                std::time::Instant::now() < deadline,
                "audio failed to start"
            );
            if matches!(
                player.wait_event(Duration::from_millis(50)),
                Some(PlayerEvent::Ready { .. })
            ) {
                break;
            }
        }
        assert_eq!(read_volume(&player), 37.0);
        for percent in [0, 100, 21] {
            player.set_volume(percent).unwrap();
            assert_eq!(read_volume(&player), f64::from(percent));
        }
    }

    #[test]
    fn only_stream_loading_or_generic_errors_are_eligible_for_refresh() {
        let loading = PlayerError::stream("loading failed".into(), ERROR_LOADING_FAILED);
        let transient = PlayerError::stream("generic error".into(), ERROR_GENERIC);
        let audio_device = PlayerError::stream("audio output initialization failed".into(), -14);
        assert!(loading.may_refresh_stream());
        assert!(transient.may_refresh_stream());
        assert!(!audio_device.may_refresh_stream());
    }

    #[test]
    fn late_end_keeps_the_generation_of_the_file_that_started() {
        let mut entries = EntryGenerations::default();
        entries.requested(
            5,
            PlaybackEntry {
                generation: 1,
                paused: false,
            },
        );
        entries.started(5);
        entries.requested(
            6,
            PlaybackEntry {
                generation: 2,
                paused: false,
            },
        );
        entries.requested(
            7,
            PlaybackEntry {
                generation: 3,
                paused: false,
            },
        );
        entries.started(7);
        assert_eq!(entries.ended(5), Some(1));
        assert_eq!(entries.ended(6), None);
        assert_eq!(entries.active().unwrap().generation, 3);
    }

    #[test]
    fn header_values_preserve_punctuation_and_reject_extra_header_lines() {
        assert_eq!(
            request_header("Accept-Language", "en-US,en;q=0.5")
                .unwrap()
                .as_bytes(),
            b"Accept-Language: en-US,en;q=0.5"
        );
        assert!(request_header("User-Agent", "fixture\r\nExtra: value").is_err());
    }
}
