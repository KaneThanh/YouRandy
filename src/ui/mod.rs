use std::{
    cell::{Cell, RefCell},
    ptr::{null, null_mut},
    rc::Rc,
    time::Instant,
};

use windows::core::Error;
use windows_sys::{
    core::{w, PCWSTR},
    Win32::{
        Foundation::{GetLastError, ERROR_CLASS_ALREADY_EXISTS, HWND, POINT, RECT},
        Graphics::Gdi::{
            CreateFontW, DeleteObject, DrawTextW, GetDC, GetStockObject, InvalidateRect,
            MapWindowPoints, PtInRect, RedrawWindow, ReleaseDC, SelectObject, SetBkColor,
            SetDCBrushColor, SetTextColor, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, DC_BRUSH,
            DEFAULT_CHARSET, DT_SINGLELINE, FW_NORMAL, HDC, HFONT, OUT_DEFAULT_PRECIS,
            RDW_ALLCHILDREN, RDW_ERASE, RDW_FRAME, RDW_INVALIDATE,
        },
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            Controls::*,
            HiDpi::{AdjustWindowRectExForDpi, GetSystemMetricsForDpi},
            Input::KeyboardAndMouse::{
                EnableWindow, GetCapture, GetFocus, ReleaseCapture, SetCapture, SetFocus, VK_TAB,
            },
            Shell::*,
            WindowsAndMessaging::*,
        },
    },
};

mod clipboard;
mod controls;
mod lists;
pub mod paint;
mod review;
pub mod theme;

use paint::{Icon, Painter, Type};
use theme::{scale, Palette, Settings};

use crate::{
    catalog::{parse_playlist, TrackId, VideoId},
    recordings::parse_video,
    store::SavedPlaylist,
    windows_host::{app_icon, wide, HostError},
};

const WINDOW_CLASS: PCWSTR = w!("YouRandy.PlaylistWindow");
// The Windows SDK defines TBM_GETPOS as WM_USER.
const TBM_GETPOS: u32 = WM_USER;
/// Set for the test process that checks how the first ShowWindow behaves.
const START_PROBE: &str = "YOURANDY_TEST_START";
// Sizes are in 96-DPI units, scaled to the DPI of the window.
const MIN_CLIENT: (i32, i32) = (900, 610);
const DEFAULT_CLIENT: (i32, i32) = (1080, 700);
/// Below this client width the queue is a tab of the centre card.
const WIDE: i32 = 1000;
/// In the system menu, where Windows uses the low four bits itself.
const EXIT_COMMAND: usize = 0x0010;
const LISTS: [Id; 7] = [
    Id::Playlists,
    Id::Tracks,
    Id::Opening,
    Id::Queue,
    Id::Unavailable,
    Id::Recordings,
    Id::SavedPlaylists,
];
const TABS: [Id; 3] = [Id::TracksTab, Id::OpeningTab, Id::QueueTab];
/// Text fields, whose frames are part of the surface behind them.
const FIELDS: [Id; 4] = [
    Id::Input,
    Id::TracksSearch,
    Id::QueueSearch,
    Id::ReviewSearch,
];
const HINTS: [&str; FIELDS.len()] = [
    "YouTube playlists, Spotify playlists or albums",
    "Search tracks",
    "Search queue",
    "Search songs",
];
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordingRow {
    pub track: TrackId,
    pub public: bool,
    pub title: String,
    pub label: String,
    pub video: Option<VideoId>,
    pub candidates: Vec<crate::matching::Candidate>,
}
/// Buttons that show only an icon. Their names appear as tooltips.
const ICON_BUTTONS: [Id; 8] = [
    Id::Back,
    Id::PlayPause,
    Id::Next,
    Id::Favourite,
    Id::OpenYouTube,
    Id::Discord,
    Id::SearchQueue,
    Id::DismissStatus,
];

thread_local! {
    static DIALOG: Cell<HWND> = const { Cell::new(null_mut()) };
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum UiAction {
    RecallLinks,
    ForgetLink(crate::catalog::PlaylistId),
    Import(String),
    TogglePlaylist(usize),
    CancelImport(usize),
    RetryImport(usize),
    AddOpening(usize),
    RemoveOpening(usize),
    MoveOpeningUp(usize),
    MoveOpeningDown(usize),
    PlayInOrder,
    Shuffle,
    Resume,
    PlayQueueRow(usize),
    PlayPause,
    SetVolume(u8),
    Seek {
        generation: u64,
        position_ms: u64,
    },
    Next,
    Back,
    Replay,
    RetryPlayback,
    Exit,
    Close,
    ConnectSpotify,
    DisconnectSpotify,
    ConfirmRecording(TrackId, bool, VideoId),
    DismissReview(TrackId, bool),
    ForgetRecording(TrackId, bool, VideoId),
    DismissUnavailable(TrackId),
    /// Search text for "Tracks in selected playlists".
    SearchTracks(String),
    /// Search text for "Play queue".
    SearchQueue(String),
    /// Heart or unheart the current queue entry.
    ToggleFavourite,
    /// Heart or unheart a visible row of "Tracks in selected playlists".
    ToggleFavouriteTrack(usize),
    /// Heart or unheart a visible row of "Play queue".
    ToggleFavouriteQueueRow(usize),
    ToggleDiscord,
    OpenOnYouTube,
    /// The status text was read; a newer one stays.
    DismissStatus(String),
}

#[derive(Clone)]
pub struct Rows {
    len: usize,
    label: Rc<dyn Fn(usize) -> String>,
}

impl Rows {
    pub fn new(len: usize, label: impl Fn(usize) -> String + 'static) -> Self {
        Self {
            len: len.min(100_000_000),
            label: Rc::new(label),
        }
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn get(&self, index: usize) -> Option<String> {
        (index < self.len).then(|| (self.label)(index))
    }
}

impl Default for Rows {
    fn default() -> Self {
        Self::new(0, |_| String::new())
    }
}

/// One row of the Library list. Row order equals `ViewState::playlists`.
#[derive(Debug, Eq, PartialEq)]
pub struct PlaylistRow {
    pub name: String,
    pub favourites: bool,
    pub selected: bool,
    /// Tracks available; `None` until known.
    pub count: Option<usize>,
    pub state: PlaylistState,
    /// A retry is useful for an interrupted import with a valid, accessible source.
    pub can_retry: bool,
}

#[derive(Debug, Eq, PartialEq)]
pub enum PlaylistState {
    Queued,
    /// Entries read so far.
    Reading(usize),
    Ready {
        unavailable: usize,
    },
    Failed(String),
    Cancelled,
}

/// One visible row of the track list or the queue.
#[derive(Debug, Eq, PartialEq)]
pub struct TrackRow {
    /// 1-based position in the unfiltered list or queue.
    pub number: usize,
    pub title: String,
    /// `None` when the store cannot say.
    pub listens: Option<u64>,
}

pub struct ViewState {
    pub volume: u8,
    pub position_ms: u64,
    /// `None` for a live stream or one whose length is not known.
    pub duration_ms: Option<u64>,
    pub seek_generation: Option<u64>,
    pub playlists: Rows,
    pub tracks: Rows,
    pub opening: Rows,
    pub queue: Rows,
    pub recordings: Rc<Vec<RecordingRow>>,
    pub unavailable_keys: Rc<Vec<TrackId>>,
    /// Tracks YouTube reported as removed, private or blocked; shown on demand over the queue.
    pub unavailable: Rows,
    pub queue_cursor: Option<usize>,
    pub title: String,
    pub status: String,
    /// `status` stays until dismissed; otherwise it disappears by itself.
    pub status_error: bool,
    pub can_shuffle: bool,
    pub can_resume: bool,
    pub can_replay: bool,
    pub can_next: bool,
    pub can_back: bool,
    pub can_play_pause: bool,
    pub can_retry_playback: bool,
    pub play_requested: bool,
    pub loading: bool,
    pub loading_percent: u8,
    pub playing: bool,
    pub spotify_configured: bool,
    pub can_disconnect_spotify: bool,
    /// Whether each visible row of `tracks` and of `queue` is a favourite.
    pub track_favourite: Rc<dyn Fn(usize) -> bool>,
    pub queue_favourite: Rc<dyn Fn(usize) -> bool>,
    /// Whether the current entry is a favourite.
    pub favourite: bool,
    pub can_favourite: bool,
    pub can_open_youtube: bool,
    pub playlist_rows: Rc<Vec<PlaylistRow>>,
    /// Details of a visible row of `tracks` and of `queue`, looked up when called.
    pub track_row: Rc<dyn Fn(usize) -> Option<TrackRow>>,
    pub queue_row: Rc<dyn Fn(usize) -> Option<TrackRow>>,
    /// Queue length without the search.
    pub queue_total: usize,
    /// Playlist and queue position of the current entry, such as "Chill evenings · 12 of 412".
    pub subtitle: String,
    pub artist: String,
}

// Written out because `Rc<dyn Fn>` has no `Default`.
impl Default for ViewState {
    fn default() -> Self {
        Self {
            volume: 0,
            position_ms: 0,
            duration_ms: None,
            seek_generation: None,
            playlists: Rows::default(),
            tracks: Rows::default(),
            opening: Rows::default(),
            queue: Rows::default(),
            recordings: Rc::default(),
            unavailable_keys: Rc::default(),
            unavailable: Rows::default(),
            queue_cursor: None,
            title: String::new(),
            status: String::new(),
            status_error: false,
            can_shuffle: false,
            can_resume: false,
            can_replay: false,
            can_next: false,
            can_back: false,
            can_play_pause: false,
            can_retry_playback: false,
            play_requested: false,
            loading: false,
            loading_percent: 0,
            playing: false,
            spotify_configured: false,
            can_disconnect_spotify: false,
            track_favourite: Rc::new(|_| false),
            queue_favourite: Rc::new(|_| false),
            favourite: false,
            can_favourite: false,
            can_open_youtube: false,
            playlist_rows: Rc::default(),
            track_row: Rc::new(|_| None),
            queue_row: Rc::new(|_| None),
            queue_total: 0,
            subtitle: String::new(),
            artist: String::new(),
        }
    }
}

pub struct Ui {
    state: Box<WindowState>,
}

impl Ui {
    pub fn open(send: impl Fn(UiAction) + 'static) -> Result<Self, HostError> {
        register_class()?;
        let window = unsafe {
            CreateWindowExW(
                WS_EX_APPWINDOW,
                WINDOW_CLASS,
                w!("YouRandy"),
                WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
                0,
                0,
                0,
                0,
                null_mut(),
                null_mut(),
                GetModuleHandleW(null()),
                null(),
            )
        };
        if window.is_null() {
            return Err(Error::from_win32());
        }
        let settings = Settings::read();
        let palette = Palette::new(
            theme::apply_backdrop(window, settings),
            settings.high_contrast,
        );
        let created = Painter::new(window, palette).and_then(|painter| {
            let controls = create_controls(window)?;
            Ok((painter, controls, create_tips(window, &controls)?))
        });
        let (painter, controls, tips) = match created {
            Ok(created) => created,
            Err(error) => {
                unsafe { DestroyWindow(window) };
                return Err(error);
            }
        };
        let state = Box::new(WindowState {
            window,
            controls,
            tips,
            font: RefCell::new(Font(null_mut())),
            painter,
            settings: Cell::new(settings),
            layered: Cell::new(false),
            surfaces: Cell::new(unsafe { std::mem::zeroed() }),
            fields: Cell::new(unsafe { std::mem::zeroed() }),
            saved_playlists: RefCell::default(),
            rows: RefCell::default(),
            playlist_rows: RefCell::default(),
            playlist_lines: RefCell::default(),
            track_rows: RefCell::new([Rc::new(|_| None), Rc::new(|_| None)]),
            hearts: RefCell::new([Rc::new(|_| false), Rc::new(|_| false)]),
            hover: Cell::new(None),
            opened: Instant::now(),
            recording_items: RefCell::default(),
            review_indices: RefCell::default(),
            recorded: Cell::new(false),
            unavailable_keys: RefCell::default(),
            queue_cursor: Cell::new(None),
            has_track_title: Cell::new(false),
            has_artist: Cell::new(false),
            queue_total: Cell::new(0),
            playing: Cell::new(false),
            loading: Cell::new(false),
            loading_percent: Cell::new(0),
            unavailable_count: Cell::new(0),
            recording_count: Cell::new(0),
            reviewing: Cell::new(false),
            expanded: Cell::new(false),
            searching: Cell::new(false),
            narrow: Cell::new(false),
            opening_tab: Cell::new(false),
            queue_tab: Cell::new(false),
            dragging: Cell::new(false),
            progress: Cell::default(),
            scrubbing: Cell::new(false),
            visuals: std::array::from_fn(|_| Cell::default()),
            toast: RefCell::default(),
            toast_area: Cell::new(unsafe { std::mem::zeroed() }),
            tab_strip: Cell::new(unsafe { std::mem::zeroed() }),
            send: Box::new(send),
        });
        unsafe {
            SetWindowLongPtrW(
                window,
                GWLP_USERDATA,
                (&*state as *const WindowState) as isize,
            );
            let menu = GetSystemMenu(window, 0);
            AppendMenuW(menu, MF_SEPARATOR, 0, null());
            AppendMenuW(menu, MF_STRING, EXIT_COMMAND, w!("Exit YouRandy"));
            SetWindowSubclass(
                state[Id::Volume],
                Some(volume_proc),
                1,
                &*state as *const WindowState as usize,
            );
            SetWindowSubclass(
                state[Id::Progress],
                Some(progress_proc),
                1,
                &*state as *const WindowState as usize,
            );
            for (index, id) in FIELDS.into_iter().enumerate() {
                SetWindowSubclass(
                    state[id],
                    Some(field_proc),
                    index,
                    &*state as *const WindowState as usize,
                );
            }
            for (id, _) in LABELS {
                SetWindowSubclass(
                    state[id],
                    Some(label_proc),
                    id as usize,
                    &*state as *const WindowState as usize,
                );
            }
            for id in LISTS {
                SetWindowSubclass(
                    state[id],
                    Some(lists::list_proc),
                    id as usize,
                    &*state as *const WindowState as usize,
                );
            }
            // Last, so that it sees messages the pointer handling above keeps to itself.
            state.subclass_controls();
            SendMessageW(window, WM_CHANGEUISTATE, UIS_INITIALIZE as usize, 0);
            SendMessageW(state[Id::Progress], TBM_SETLINESIZE, 0, 1_000);
            SendMessageW(state[Id::Progress], TBM_SETPAGESIZE, 0, 5_000);
        };
        DIALOG.set(window);
        state.style_controls();
        state.set_font();
        state.set_icons();
        state.place_window();
        state.layout();
        let mut ui = Self { state };
        ui.render(&ViewState::default());
        ui.show();
        Ok(ui)
    }

    pub fn is_open(&self) -> bool {
        unsafe { IsWindow(self.state.window) != 0 }
    }

    pub fn show(&self) {
        let window = self.state.window;
        unsafe {
            if cfg!(test) && std::env::var_os(START_PROBE).is_none() {
                // Tests must not take the keyboard from the user or from each other.
                ShowWindow(window, SW_SHOWNOACTIVATE);
                return;
            }
            let command = if IsIconic(window) != 0 {
                SW_RESTORE
            } else {
                SW_SHOW
            };
            ShowWindow(window, command);
            SetForegroundWindow(window);
        }
    }

    pub fn show_saved_links(&self, links: Vec<SavedPlaylist>) {
        let count = links.len();
        self.state.saved_playlists.replace(links);
        self.state.set_row_count(Id::SavedPlaylists, count);
        self.state.show_saved_panel(count > 0);
    }

    /// Updates only the progress controls.
    pub fn set_progress(
        &self,
        position_ms: u64,
        duration_ms: Option<u64>,
        generation: Option<u64>,
    ) {
        let state = &self.state;
        let progress = ProgressState {
            position_ms,
            duration_ms,
            generation,
        };
        let previous = state.progress.replace(progress);
        let slider = state[Id::Progress];
        if previous.generation != generation {
            if state.scrubbing.replace(false) && unsafe { GetCapture() } == slider {
                unsafe { ReleaseCapture() };
            }
            if generation.is_none() {
                state.leave(Id::Progress);
            }
            unsafe { EnableWindow(slider, generation.is_some().into()) };
        }
        if previous.duration_ms != duration_ms {
            unsafe { SendMessageW(slider, TBM_SETRANGEMAX, 1, progress.slider_max() as isize) };
            let total = duration_ms.map_or_else(|| "--:--".into(), clock);
            set_text(state[Id::Total], &total);
        }
        if !state.scrubbing.get() {
            state.show_position(position_ms);
        }
    }

    pub(crate) fn discord(&self, enabled: bool, pending: bool, accepted: Option<bool>) {
        let off = if pending {
            "Cancel Discord sign-in"
        } else {
            "Sign in to Discord and share music"
        };
        let on = match accepted {
            Some(true) => "Discord Desktop accepted this track. Click to disconnect.",
            Some(false) => {
                "Waiting for Discord Desktop to confirm this track. Click to disconnect."
            }
            None => "Stop sharing and disconnect Discord",
        };
        self.state.set_on(Id::Discord, enabled, [off, on]);
    }

    pub fn render(&mut self, model: &ViewState) {
        let state = &self.state;
        self.set_progress(model.position_ms, model.duration_ms, model.seek_generation);
        if !state.dragging.get() {
            unsafe { SendMessageW(state[Id::Volume], TBM_SETPOS, 1, model.volume.into()) };
        }
        set_text(state[Id::VolumeLabel], &format!("{}%", model.volume));
        state
            .unavailable_keys
            .replace(Rc::clone(&model.unavailable_keys));
        let review_changed = *state.recording_items.borrow() != model.recordings;
        if review_changed {
            state.update_recordings(Rc::clone(&model.recordings));
        }
        let hearts = [&model.track_favourite, &model.queue_favourite].map(Rc::clone);
        state.hearts.replace(hearts);
        let track_rows = [&model.track_row, &model.queue_row].map(Rc::clone);
        state.track_rows.replace(track_rows);
        state.playlist_rows.replace(Rc::clone(&model.playlist_rows));
        let mut playlist_lines = Vec::with_capacity(model.playlists.len);
        for row in 0..model.playlists.len {
            playlist_lines.push((row, false));
            if model.playlist_rows.get(row).is_some_and(
                |item| matches!(&item.state, PlaylistState::Failed(message) if !message.is_empty()),
            ) {
                playlist_lines.push((row, true));
            }
        }
        let playlist_count = playlist_lines.len();
        // An import may fail above the keyboard focus, inserting a detail line.
        let focused = state.focused_row(Id::Playlists).and_then(|index| {
            let current = *state.playlist_lines.borrow().get(index)?;
            if playlist_lines.get(index) == Some(&current) {
                return None;
            }
            playlist_lines
                .iter()
                .position(|line| *line == current)
                .or_else(|| {
                    playlist_lines
                        .iter()
                        .position(|line| *line == (current.0, false))
                })
        });
        let previous_playlist_count = state.playlist_lines.replace(playlist_lines).len();
        let rows = [
            &model.playlists,
            &model.tracks,
            &model.opening,
            &model.queue,
            &model.unavailable,
        ];
        for (index, (id, rows)) in LISTS.into_iter().zip(rows).enumerate() {
            let list = state[id];
            let previous = std::mem::replace(&mut state.rows.borrow_mut()[index], rows.clone());
            if id == Id::Playlists && playlist_count != previous_playlist_count {
                state.set_row_count(id, playlist_count);
            } else if id != Id::Playlists && previous.len != rows.len {
                state.set_row_count(id, rows.len);
            }
            unsafe { InvalidateRect(list, null(), 0) };
        }
        if let Some(row) = focused {
            state.focus_row(Id::Playlists, row);
        }
        let opening = match model.opening.len {
            0 => "Opening".into(),
            count => format!("Opening · {count}"),
        };
        if get_text(state[Id::OpeningTab]) != opening {
            set_text(state[Id::OpeningTab], &opening);
            state.place_tabs();
        }
        state.queue_total.set(model.queue_total);
        state.unavailable_count.set(model.unavailable.len);
        let has_artist = !model.artist.is_empty();
        let artist_changed = state.has_artist.replace(has_artist) != has_artist;
        set_text(state[Id::Artist], &model.artist);
        if review_changed || artist_changed {
            state.layout();
        } else {
            state.name_queue();
        }
        state.playing.set(model.playing);
        if state.queue_cursor.replace(model.queue_cursor) != model.queue_cursor {
            if let Some(cursor) = model
                .queue_cursor
                .filter(|cursor| *cursor < model.queue.len)
            {
                unsafe { SendMessageW(state[Id::Queue], LVM_ENSUREVISIBLE, cursor, 0) };
            }
        }
        state.refresh_hover();
        state.spin();

        state.has_track_title.set(!model.title.is_empty());
        let title = if model.title.is_empty() {
            "No track selected"
        } else {
            &model.title
        };
        set_text(state[Id::Title], title);
        set_text(state[Id::Subtitle], &model.subtitle);
        let names = ["Add to favourites", "Remove from favourites"];
        state.set_on(Id::Favourite, model.favourite, names);
        if state.loading_percent.replace(model.loading_percent) != model.loading_percent
            && model.loading
        {
            unsafe { InvalidateRect(state[Id::PlayPause], null(), 0) };
        }
        if state.loading.replace(model.loading) != model.loading {
            state.update_loading_timer();
            unsafe { InvalidateRect(state[Id::PlayPause], null(), 0) };
        }
        let loading;
        let pause = if model.loading {
            loading = format!("Loading {}%, Pause", model.loading_percent);
            &loading
        } else {
            "Pause"
        };
        state.set_on(Id::PlayPause, model.play_requested, ["Play", pause]);
        state.set_toast(&model.status, model.status_error, model.can_retry_playback);
        for (id, enabled) in [
            (Id::PlayInOrder, model.can_shuffle),
            (Id::Shuffle, model.can_shuffle),
            (Id::Resume, model.can_resume),
            (Id::Replay, model.can_replay),
            (Id::PlayPause, model.can_play_pause),
            (Id::Back, model.can_back),
            (Id::Next, model.can_next),
            (Id::RetryPlayback, model.can_retry_playback),
            (Id::Favourite, model.can_favourite),
            (Id::OpenYouTube, model.can_open_youtube),
        ] {
            if !enabled {
                state.leave(id);
            }
            unsafe { EnableWindow(state[id], enabled.into()) };
        }
        // They share one place, and are never both enabled.
        let replay = model.can_replay && !model.can_resume;
        state.show(Id::Resume, !replay);
        state.show(Id::Replay, replay);
    }
}

impl Drop for Ui {
    fn drop(&mut self) {
        let window = self.state.window;
        if DIALOG.get() == window {
            DIALOG.set(null_mut());
        }
        unsafe {
            SetWindowLongPtrW(window, GWLP_USERDATA, 0);
            DestroyWindow(window);
        }
    }
}

// IsDialogMessage provides Tab / Shift+Tab navigation for native controls.
pub(crate) fn navigate(message: &windows::Win32::UI::WindowsAndMessaging::MSG) -> bool {
    if !(WM_KEYFIRST..=WM_KEYLAST).contains(&message.message) {
        return false;
    }
    let window = DIALOG.get();
    if window.is_null() {
        return false;
    }
    let raw = MSG {
        hwnd: message.hwnd.0,
        message: message.message,
        wParam: message.wParam.0,
        lParam: message.lParam.0,
        time: message.time,
        pt: windows_sys::Win32::Foundation::POINT {
            x: message.pt.x,
            y: message.pt.y,
        },
    };
    unsafe { IsDialogMessageW(window, &raw) != 0 }
}

/// Text drawn on the glass by `label_proc`.
const LABELS: [(Id, Type); 10] = [
    (Id::LibraryLabel, Type::Heading),
    (Id::InputLabel, Type::Label),
    (Id::QueueLabel, Type::Heading),
    (Id::RecordingFeedback, Type::Status),
    (Id::Title, Type::Title),
    (Id::Artist, Type::Label),
    (Id::Subtitle, Type::Label),
    (Id::VolumeLabel, Type::Meta),
    (Id::Elapsed, Type::Elapsed),
    (Id::Total, Type::Total),
];

#[derive(Clone, Copy, Debug, PartialEq)]
#[repr(u16)]
enum Id {
    // 1 and 2 are IDOK and IDCANCEL, which IsDialogMessage sends for Enter and Escape.
    Input = 3,
    Import,
    ConnectSpotify,
    DisconnectSpotify,
    Playlists,
    Tracks,
    Opening,
    Queue,
    Recordings,
    Video,
    ConfirmRecording,
    PlayInOrder,
    Shuffle,
    Resume,
    Replay,
    Back,
    PlayPause,
    Next,
    RetryPlayback,
    Title,
    Artist,
    Subtitle,
    Status,
    LibraryLabel,
    InputLabel,
    QueueLabel,
    ReviewSearch,
    ToggleRecorded,
    Suggestions,
    RecordingFeedback,
    ToggleRecordings,
    ToggleUnavailable,
    Unavailable,
    TracksSearch,
    SearchQueue,
    QueueSearch,
    VolumeLabel,
    Volume,
    Elapsed,
    Progress,
    Total,
    RecallLinks,
    SavedPlaylists,
    Favourite,
    Discord,
    OpenYouTube,
    DismissStatus,
    TracksTab,
    OpeningTab,
    QueueTab,
    Count,
}

type Controls = [HWND; Id::Count as usize];

#[derive(Clone, Copy, PartialEq)]
enum ControlClass {
    Slider,
    Button,
    Text,
    Edit,
    List,
}

#[derive(Clone, Copy, Default)]
struct ProgressState {
    position_ms: u64,
    duration_ms: Option<u64>,
    generation: Option<u64>,
}

impl ProgressState {
    fn slider_max(self) -> u64 {
        self.duration_ms.unwrap_or(0).min(i32::MAX as u64)
    }

    fn time_at(self, slider_position: u64) -> u64 {
        (u128::from(slider_position) * u128::from(self.duration_ms.unwrap_or(0))
            / u128::from(self.slider_max().max(1))) as u64
    }
}

fn clock(ms: u64) -> String {
    format!("{}:{:02}", ms / 60_000, ms / 1000 % 60)
}

/// The GDI font of native controls.
struct Font(HFONT);

impl Font {
    fn new(painter: &Painter) -> Self {
        Self(unsafe {
            CreateFontW(
                -scale(theme::FONT_BODY, painter.dpi()),
                0,
                0,
                0,
                FW_NORMAL as i32,
                0,
                0,
                0,
                DEFAULT_CHARSET as u32,
                OUT_DEFAULT_PRECIS as u32,
                CLIP_DEFAULT_PRECIS as u32,
                CLEARTYPE_QUALITY as u32,
                0,
                painter.family().0,
            )
        })
    }
}

impl Drop for Font {
    fn drop(&mut self) {
        unsafe { DeleteObject(self.0) };
    }
}

struct WindowState {
    window: HWND,
    controls: Controls,
    /// The tooltips of `ICON_BUTTONS`.
    tips: HWND,
    painter: Painter,
    font: RefCell<Font>,
    settings: Cell<Settings>,
    /// Whether `show_layered` has run.
    layered: Cell<bool>,
    /// The library, centre and queue cards, then the bar, in client pixels. The queue card is empty
    /// while the window is narrow.
    surfaces: Cell<[RECT; 4]>,
    /// The frames of `FIELDS`, in client pixels; empty for a hidden field.
    fields: Cell<[RECT; FIELDS.len()]>,
    saved_playlists: RefCell<Vec<SavedPlaylist>>,
    rows: RefCell<[Rows; LISTS.len()]>,
    playlist_rows: RefCell<Rc<Vec<PlaylistRow>>>,
    /// Maps native list items to playlist rows, reserving a second item for each inline error.
    playlist_lines: RefCell<Vec<(usize, bool)>>,
    /// `ViewState::track_row` and `queue_row`.
    track_rows: RefCell<[Rc<dyn Fn(usize) -> Option<TrackRow>>; 2]>,
    /// `ViewState::track_favourite` and `queue_favourite`.
    hearts: RefCell<[Rc<dyn Fn(usize) -> bool>; 2]>,
    hover: Cell<Option<lists::Hover>>,
    /// The start of the turning circles.
    opened: Instant,
    recording_items: RefCell<Rc<Vec<RecordingRow>>>,
    review_indices: RefCell<Vec<usize>>,
    recorded: Cell<bool>,
    unavailable_keys: RefCell<Rc<Vec<TrackId>>>,
    queue_cursor: Cell<Option<usize>>,
    has_track_title: Cell<bool>,
    has_artist: Cell<bool>,
    queue_total: Cell<usize>,
    playing: Cell<bool>,
    loading: Cell<bool>,
    loading_percent: Cell<u8>,
    unavailable_count: Cell<usize>,
    recording_count: Cell<usize>,
    reviewing: Cell<bool>,
    /// Whether the unavailable list is expanded over the play queue.
    expanded: Cell<bool>,
    /// Whether the queue search is open.
    searching: Cell<bool>,
    narrow: Cell<bool>,
    /// Opening was chosen over Tracks.
    opening_tab: Cell<bool>,
    /// Up next was chosen; it counts only while the window is narrow.
    queue_tab: Cell<bool>,
    /// The volume thumb is held down: `render` must not move it from the model.
    dragging: Cell<bool>,
    progress: Cell<ProgressState>,
    scrubbing: Cell<bool>,
    visuals: [Cell<controls::Visual>; Id::Count as usize],
    toast: RefCell<controls::Toast>,
    /// Where the toast rests after its slide, in client pixels.
    toast_area: Cell<RECT>,
    /// Drawn behind the tabs, in client pixels.
    tab_strip: Cell<RECT>,
    send: Box<dyn Fn(UiAction)>,
}

impl std::ops::Index<Id> for WindowState {
    type Output = HWND;

    fn index(&self, index: Id) -> &Self::Output {
        &self.controls[index as usize]
    }
}

impl WindowState {
    fn show_position(&self, position_ms: u64) {
        let progress = self.progress.get();
        let length = progress.duration_ms.unwrap_or(0);
        let slider_position = u128::from(position_ms.min(length))
            * u128::from(progress.slider_max())
            / u128::from(length.max(1));
        unsafe { SendMessageW(self[Id::Progress], TBM_SETPOS, 1, slider_position as isize) };
        set_text(self[Id::Elapsed], &clock(position_ms));
    }

    fn seek(&self, position_ms: u64) {
        if let Some(generation) = self.progress.get().generation {
            (self.send)(UiAction::Seek {
                generation,
                position_ms,
            });
        }
    }

    /// The window size for a client area in 96-DPI units.
    fn frame_size(&self, (width, height): (i32, i32)) -> (i32, i32) {
        let dpi = self.painter.dpi();
        let mut frame = RECT {
            left: 0,
            top: 0,
            right: scale(width, dpi),
            bottom: scale(height, dpi),
        };
        unsafe {
            AdjustWindowRectExForDpi(&mut frame, WS_OVERLAPPEDWINDOW, 0, WS_EX_APPWINDOW, dpi)
        };
        (frame.right - frame.left, frame.bottom - frame.top)
    }

    /// Centres the window in the work area at its default size.
    fn place_window(&self) {
        let mut work: RECT = unsafe { std::mem::zeroed() };
        unsafe { SystemParametersInfoW(SPI_GETWORKAREA, 0, (&mut work as *mut RECT).cast(), 0) };
        let (available_width, available_height) = (work.right - work.left, work.bottom - work.top);
        let (min_width, min_height) = self.frame_size(MIN_CLIENT);
        let (width, height) = self.frame_size(DEFAULT_CLIENT);
        let width = available_width.clamp(min_width, width);
        let height = available_height.clamp(min_height, height);
        unsafe {
            SetWindowPos(
                self.window,
                null_mut(),
                work.left + (available_width - width).max(0) / 2,
                work.top + (available_height - height).max(0) / 2,
                width,
                height,
                SWP_NOZORDER | SWP_NOACTIVATE,
            )
        };
    }

    /// Gives the title bar and the taskbar the images of the size that this DPI asks for.
    fn set_icons(&self) {
        let dpi = self.painter.dpi();
        for (kind, metric) in [(ICON_SMALL, SM_CXSMICON), (ICON_BIG, SM_CXICON)] {
            let size = unsafe { GetSystemMetricsForDpi(metric, dpi) };
            unsafe {
                SendMessageW(
                    self.window,
                    WM_SETICON,
                    kind as usize,
                    app_icon(size) as isize,
                )
            };
        }
    }

    fn set_font(&self) {
        let font = Font::new(&self.painter);
        for control in self.controls.iter().filter(|control| !control.is_null()) {
            unsafe { SendMessageW(*control, WM_SETFONT, font.0 as usize, 1) };
        }
        // Frees the old font after the last control let go of it.
        self.font.replace(font);
        self.size_rows();
    }

    /// Gives native controls the dark Windows theme, or the system one in high contrast.
    fn style_controls(&self) {
        let high_contrast = self.settings.get().high_contrast;
        let controls = self.controls.iter().filter(|control| !control.is_null());
        for control in controls.chain([&self.tips]) {
            let name = if high_contrast {
                null()
            } else {
                w!("DarkMode_Explorer")
            };
            unsafe { SetWindowTheme(*control, name, null()) };
        }
        let palette = self.painter.palette();
        let fill = palette.card_control.colorref() as isize;
        for id in LISTS {
            unsafe {
                let tips = SendMessageW(self[id], LVM_GETTOOLTIPS, 0, 0) as HWND;
                let name = if high_contrast {
                    null()
                } else {
                    w!("DarkMode_Explorer")
                };
                SetWindowTheme(tips, name, null());
                SendMessageW(self[id], LVM_SETBKCOLOR, 0, fill);
                SendMessageW(self[id], LVM_SETTEXTBKCOLOR, 0, fill);
                SendMessageW(
                    self[id],
                    LVM_SETTEXTCOLOR,
                    0,
                    palette.text.colorref() as isize,
                );
            }
        }
    }

    fn apply_settings(&self, settings: Settings) {
        self.settings.set(settings);
        self.update_loading_timer();
        let backdrop = theme::apply_backdrop(self.window, settings);
        self.painter
            .set_palette(Palette::new(backdrop, settings.high_contrast));
        self.style_controls();
        self.redraw();
    }

    /// Gives layered children their surfaces, once the window is first on screen.
    ///
    /// Layered while the window is hidden or minimised, they stay blank for good. `Ui::show` does
    /// not settle that: the first ShowWindow of a process follows its launcher, which may ask for
    /// a hidden or minimised start, and the taskbar restores the window without `Ui::show`.
    fn show_layered(&self) {
        for control in self.controls.iter().filter(|control| !control.is_null()) {
            unsafe {
                let style = GetWindowLongPtrW(*control, GWL_EXSTYLE);
                let layered = WS_EX_LAYERED as isize;
                if style & layered != 0 {
                    SetWindowLongPtrW(*control, GWL_EXSTYLE, style & !layered);
                    SetWindowLongPtrW(*control, GWL_EXSTYLE, style);
                    SetLayeredWindowAttributes(*control, 0, 255, LWA_ALPHA);
                }
            }
        }
        self.redraw();
    }

    fn redraw(&self) {
        unsafe {
            RedrawWindow(
                self.window,
                null(),
                null_mut(),
                RDW_INVALIDATE | RDW_ERASE | RDW_FRAME | RDW_ALLCHILDREN,
            )
        };
    }

    /// Draws everything behind the child controls, in client coordinates.
    fn draw_surface(&self) {
        let painter = &self.painter;
        let palette = painter.palette();
        let px = |value| scale(value, painter.dpi());
        let [cards @ .., bar] = self.surfaces.get();
        for card in cards {
            painter.card(card);
        }
        painter.bar(bar);
        painter.fill(self.tab_strip.get(), px(12) as f32, palette.tab_strip);
        for (id, frame) in FIELDS.into_iter().zip(self.fields.get()) {
            let radius = px(theme::RADIUS_CONTROL) as f32;
            let (edge, width) = if unsafe { GetFocus() } == self[id] {
                (palette.accent, 2)
            } else {
                (palette.field_edge, 1)
            };
            painter.fill(frame, radius, palette.card_control);
            painter.ring(frame, radius, px(width) as f32, edge);
            if id != Id::Input {
                let glass = RECT {
                    left: frame.left + px(12),
                    right: frame.left + px(26),
                    ..frame
                };
                painter.icon(Icon::Search, glass, 14, palette.text_secondary);
            }
        }
        let right = bar.right - px(20);
        let speaker = RECT {
            left: right - px(192),
            top: bar.top + px(12),
            right: right - px(174),
            bottom: bar.top + px(60),
        };
        painter.icon(Icon::Volume, speaker, 18, palette.text_secondary);
        let divider = RECT {
            left: right - px(207),
            top: bar.top + px(26),
            right: right - px(207) + px(1),
            bottom: bar.top + px(46),
        };
        painter.fill(divider, 0.0, palette.track);
    }

    /// The rectangle of a child in client coordinates.
    fn child_rect(&self, child: HWND) -> RECT {
        let mut rect: RECT = unsafe { std::mem::zeroed() };
        unsafe {
            GetClientRect(child, &mut rect);
            MapWindowPoints(
                child,
                self.window,
                (&mut rect as *mut RECT).cast::<POINT>(),
                2,
            );
        }
        rect
    }

    /// Takes the keyboard focus off a control that is about to be hidden or disabled, where no key
    /// would reach the window any more.
    fn leave(&self, id: Id) {
        unsafe {
            if GetFocus() == self[id] {
                SetFocus(self.window);
            }
        }
    }

    fn show(&self, id: Id, visible: bool) {
        if !visible {
            self.leave(id);
        }
        unsafe { ShowWindow(self[id], if visible { SW_SHOWNA } else { SW_HIDE }) };
    }

    /// The selected tab.
    fn tab(&self) -> Id {
        if self.narrow.get() && self.queue_tab.get() {
            Id::QueueTab
        } else if self.opening_tab.get() {
            Id::OpeningTab
        } else {
            Id::TracksTab
        }
    }

    /// Shows the controls of the selected tab and places everything.
    fn layout(&self) {
        let mut client: RECT = unsafe { std::mem::zeroed() };
        unsafe { GetClientRect(self.window, &mut client) };
        let dpi = self.painter.dpi();
        let width = (client.right * 96 / dpi as i32).max(MIN_CLIENT.0);
        let height = (client.bottom * 96 / dpi as i32).max(MIN_CLIENT.1);
        let area = |x, y, width, height| RECT {
            left: scale(x, dpi),
            top: scale(y, dpi),
            right: scale(x + width, dpi),
            bottom: scale(y + height, dpi),
        };
        let move_to = |id, to: RECT| unsafe {
            let (width, height) = (to.right - to.left, to.bottom - to.top);
            MoveWindow(self[id], to.left, to.top, width, height, 1);
        };
        let place = |id, x, y, width, height| move_to(id, area(x, y, width, height));

        let narrow = width < WIDE;
        self.narrow.set(narrow);
        let tab = self.tab();
        let queue = !narrow || tab == Id::QueueTab;
        let expanded = self.expanded.get();
        let reviewing = queue && self.reviewing.get();
        let show_queue = queue && !expanded && !reviewing;
        let searching = show_queue && self.searching.get();
        let has_recordings = !self.recording_items.borrow().is_empty();
        let recorded = self.recorded.get();
        for (id, visible) in [
            (Id::QueueTab, narrow),
            (Id::TracksSearch, tab == Id::TracksTab),
            (Id::Tracks, tab == Id::TracksTab),
            (Id::Opening, tab == Id::OpeningTab),
            (Id::QueueLabel, queue),
            // The search filters the queue only, so it steps aside with it.
            (Id::SearchQueue, show_queue),
            (Id::QueueSearch, searching),
            (Id::Queue, show_queue),
            (Id::Unavailable, queue && expanded),
            (Id::ToggleUnavailable, queue),
            (Id::ToggleRecordings, queue && has_recordings),
            (Id::ReviewSearch, reviewing),
            (Id::ToggleRecorded, reviewing),
            (Id::Recordings, reviewing),
            (Id::Suggestions, reviewing && !recorded),
            (Id::Video, reviewing),
            (Id::ConfirmRecording, reviewing),
            (Id::RecordingFeedback, reviewing),
        ] {
            self.show(id, visible);
        }

        // Cards end 12 above the bar and have a padding of 16.
        let bar = height - 114;
        let (top, bottom) = (4, bar - 12);
        let (first, last) = (top + 16, bottom - 16);
        let centre = 276;
        let centre_width = width - 16 - centre - if narrow { 0 } else { 312 };
        let nothing = area(0, 0, 0, 0);
        self.surfaces.set([
            area(16, top, 248, bottom - top),
            area(centre, top, centre_width, bottom - top),
            if narrow {
                nothing
            } else {
                area(width - 316, top, 300, bottom - top)
            },
            area(16, bar, width - 32, 98),
        ]);

        place(Id::LibraryLabel, 32, first, 216, 15);
        place(Id::InputLabel, 32, first + 27, 216, 16);
        place(Id::Input, 43, first + 56, 194, 54);
        place(Id::Import, 32, first + 129, 104, 32);
        place(Id::RecallLinks, 144, first + 129, 104, 32);
        place(Id::SavedPlaylists, 32, first + 177, 216, last - first - 281);
        place(Id::Playlists, 32, first + 177, 216, last - first - 281);
        place(Id::PlayInOrder, 32, last - 92, 104, 44);
        place(Id::Shuffle, 144, last - 92, 104, 44);
        place(Id::Resume, 32, last - 36, 216, 36);
        place(Id::Replay, 32, last - 36, 216, 36);

        let (x, inner) = (centre + 16, centre_width - 32);
        let discord_right = x + inner - if narrow && show_queue { 36 } else { 0 };
        place(Id::Discord, discord_right - 36, first, 36, 36);
        self.tab_strip.set(area(x, first, 0, 36));
        self.place_tabs();
        for id in TABS {
            unsafe { SendMessageW(self[id], BM_SETCHECK, usize::from(id == tab), 0) };
        }
        let body = first + 48;
        let search = |id, x, y, width| {
            place(id, x + 34, y + 9, width - 46, 18);
            area(x, y, width, 36)
        };
        let tracks_field = search(Id::TracksSearch, x, body, inner);
        place(Id::Tracks, x, body + 48, inner, last - body - 48);
        place(Id::Opening, x, body, inner, last - body);
        // The queue has its own card, or the centre card with its heading beside the tabs.
        let (x, inner, mut body) = if narrow {
            place(Id::SearchQueue, x + inner - 28, first + 4, 28, 28);
            (x, inner, body)
        } else {
            place(Id::QueueLabel, width - 300, first, 228, 28);
            place(Id::SearchQueue, width - 60, first, 28, 28);
            (width - 300, 268, first + 40)
        };
        let queue_field = search(Id::QueueSearch, x, body, inner);
        if searching {
            body += 48;
        }
        let queue_end = last - if has_recordings { 84 } else { 44 };
        let review_list_end = queue_end - if reviewing { 100 } else { 0 };
        // Leave room for the toast's slide above the review controls and footer.
        let toast_bottom = if narrow && queue && has_recordings {
            review_list_end - controls::TOAST_SLIDE
        } else {
            bottom - 12
        };
        let toast_width = centre_width - 32;
        self.place_toast(area(centre + 16, toast_bottom - 44, toast_width, 44));
        place(Id::Queue, x, body, inner, queue_end - body);
        place(Id::Unavailable, x, body, inner, queue_end - body);
        place(Id::ToggleRecordings, x, last - 72, inner, 32);
        place(Id::ToggleUnavailable, x, last - 32, inner, 32);
        let review_field = if reviewing {
            let frame = search(Id::ReviewSearch, x, body, inner - 120);
            place(Id::ToggleRecorded, x + inner - 112, body, 112, 36);
            place(
                Id::Recordings,
                x,
                body + 44,
                inner,
                review_list_end - body - 44,
            );
            place(Id::RecordingFeedback, x, queue_end - 98, inner, 20);
            place(Id::Video, x, queue_end - 74, inner, 28);
            place(Id::Suggestions, x, queue_end - 38, inner - 156, 32);
            set_text(
                self[Id::ConfirmRecording],
                if recorded {
                    "Save link"
                } else {
                    "Confirm recording"
                },
            );
            place(
                Id::ConfirmRecording,
                x + inner - 148,
                queue_end - 38,
                148,
                32,
            );
            frame
        } else {
            nothing
        };
        self.fields.set([
            area(32, first + 49, 216, 68),
            if tab == Id::TracksTab {
                tracks_field
            } else {
                nothing
            },
            if searching { queue_field } else { nothing },
            review_field,
        ]);

        let middle = width / 2;
        let end = width - 36;
        self.show(Id::Artist, self.has_artist.get());
        if !self.has_artist.get() {
            place(Id::Title, 36, bar + 15, 300, 25);
            place(Id::Subtitle, 36, bar + 40, 300, 18);
        } else {
            place(Id::Title, 36, bar + 5, 300, 25);
            place(Id::Artist, 36, bar + 30, 300, 18);
            place(Id::Subtitle, 36, bar + 49, 300, 18);
        }
        place(Id::Back, middle - 78, bar + 16, 40, 40);
        place(Id::PlayPause, middle - 32, bar + 4, 64, 64);
        place(Id::Next, middle + 38, bar + 16, 40, 40);
        place(Id::Favourite, end - 303, bar + 18, 36, 36);
        place(Id::OpenYouTube, end - 257, bar + 18, 36, 36);
        // A track starts 10 inside its slider.
        place(Id::Volume, end - 174, bar + 26, 140, 20);
        place(Id::VolumeLabel, end - 34, bar + 28, 34, 16);
        place(Id::Elapsed, 36, bar + 70, 36, 16);
        place(Id::Progress, 72, bar + 68, width - 144, 20);
        place(Id::Total, end - 36, bar + 70, 36, 16);
        self.name_queue();
        unsafe { InvalidateRect(self.window, null(), 0) };
    }

    /// Makes the tabs as wide as their names, and puts the heading of a narrow queue beside them.
    fn place_tabs(&self) {
        let px = |value| scale(value, self.painter.dpi());
        let narrow = self.narrow.get();
        let mut strip = self.tab_strip.get();
        let place = |id, left, right, pad| unsafe {
            let (top, height) = (strip.top + pad, strip.bottom - strip.top - 2 * pad);
            MoveWindow(self[id], left, top, right - left, height, 1);
        };
        let mut left = strip.left + px(3);
        for id in TABS.into_iter().take(if narrow { 3 } else { 2 }) {
            let right = left + self.painter.width(&get_text(self[id]), Type::Button) + px(28);
            place(id, left, right, px(3));
            strip.right = right + px(3);
            left = right + px(4);
        }
        if narrow {
            let end = self.surfaces.get()[1].right - px(96);
            place(Id::QueueLabel, strip.right + px(16), end, 0);
        }
        self.tab_strip.set(strip);
        unsafe { InvalidateRect(self.window, null(), 0) };
    }

    /// Writes the heading of the queue and the toggle below it.
    fn name_queue(&self) {
        let count = self.unavailable_count.get();
        let recorded = self.recording_items.borrow().len() - self.recording_count.get();
        let arrow = if self.recorded.get() { "▾" } else { "▸" };
        set_text(
            self[Id::ToggleRecorded],
            &format!("{arrow} Recorded ({recorded})"),
        );
        let (heading, total, action) = if self.reviewing.get() && self.recorded.get() {
            ("RECORDED", recorded, "Show")
        } else if self.reviewing.get() {
            ("NEEDS A RECORDING", self.recording_count.get(), "Show")
        } else if self.expanded.get() {
            ("UNAVAILABLE ON YOUTUBE", count, "Hide")
        } else {
            ("UP NEXT", self.queue_total.get(), "Show")
        };
        let heading = match total {
            0 => heading.into(),
            total => format!("{heading} · {total}"),
        };
        set_text(self[Id::QueueLabel], &heading);
        // Drawn at the two ends of the button.
        let toggle = format!("Unavailable ({count}): {action}");
        set_text(self[Id::ToggleUnavailable], &toggle);
        set_text(
            self[Id::ToggleRecordings],
            &if self.reviewing.get() {
                "Back to queue".into()
            } else if self.recording_count.get() == 0 && recorded > 0 {
                format!("Recorded ({recorded})")
            } else {
                format!("Needs a recording ({})", self.recording_count.get())
            },
        );
    }

    /// Shows a scroll bar once the links need one.
    fn fit_input(&self) {
        let input = self[Id::Input];
        unsafe {
            let lines = SendMessageW(input, EM_GETLINECOUNT, 0, 0);
            ShowScrollBar(input, SB_VERT, (lines > 3).into());
        }
    }

    fn select_tab(&self, id: Id) {
        // A radio button reports a click again when it gets the focus.
        if self.tab() == id {
            return;
        }
        self.queue_tab.set(id == Id::QueueTab);
        if id != Id::QueueTab {
            self.opening_tab.set(id == Id::OpeningTab);
        }
        self.layout();
    }

    /// Opens the queue search, or closes it and shows the whole queue again.
    fn toggle_queue_search(&self) {
        let open = !self.searching.get();
        self.searching.set(open);
        if !open {
            set_text(self[Id::QueueSearch], "");
        }
        let name = if open { "Close search" } else { "Search queue" };
        set_text(self[Id::SearchQueue], name);
        self.layout();
        if open {
            unsafe { SetFocus(self[Id::QueueSearch]) };
        }
    }

    fn selected(&self, list: Id) -> Option<usize> {
        let index = unsafe {
            SendMessageW(
                self[list],
                LVM_GETNEXTITEM,
                usize::MAX,
                LVNI_SELECTED as isize,
            )
        };
        usize::try_from(index).ok()
    }

    fn saved_panel_open(&self) -> bool {
        unsafe { GetWindowLongPtrW(self[Id::SavedPlaylists], GWL_STYLE) as u32 & WS_VISIBLE != 0 }
    }

    fn show_saved_panel(&self, open: bool) {
        self.show(Id::SavedPlaylists, open);
        self.show(Id::Playlists, !open);
        unsafe {
            SetFocus(
                self[if open {
                    Id::SavedPlaylists
                } else {
                    Id::RecallLinks
                }],
            );
            InvalidateRect(self[Id::RecallLinks], null(), 0);
            InvalidateRect(self[Id::SavedPlaylists], null(), 0);
        }
    }

    fn choose_saved_link(&self, row: usize) {
        let links = self.saved_playlists.borrow();
        let Some(link) = links.get(row) else { return };
        let input = self[Id::Input];
        let mut draft = get_text(input);
        let canonical = link.id.provider_link();
        if !draft
            .lines()
            .filter_map(|line| parse_playlist(line).ok())
            .any(|id| id.provider_link() == canonical)
        {
            if !draft.is_empty() && !draft.ends_with('\n') {
                draft.push_str("\r\n");
            }
            draft.push_str(&canonical);
            set_text(input, &draft);
            self.fit_input();
        }
        self.show_saved_panel(false);
    }

    fn command(&self, id: u16) -> Option<UiAction> {
        if self.controls.get(id as usize)?.is_null() {
            return None;
        }
        match id {
            id if id == Id::Import as u16 => {
                if self.saved_panel_open() {
                    self.show_saved_panel(false);
                }
                Some(UiAction::Import(get_text(self[Id::Input])))
            }
            id if id == Id::RecallLinks as u16 && self.saved_panel_open() => {
                self.show_saved_panel(false);
                None
            }
            id if id == Id::RecallLinks as u16 => Some(UiAction::RecallLinks),
            id if id == Id::ToggleRecorded as u16 && self.reviewing.get() => {
                self.recorded.set(!self.recorded.get());
                self.filter_recordings(None);
                self.layout();
                None
            }
            id if id == Id::Suggestions as u16 && self.reviewing.get() => {
                self.suggest_recording();
                None
            }
            id if id == Id::ConfirmRecording as u16 && self.reviewing.get() => {
                self.confirm_recording()
            }
            id if id == Id::PlayInOrder as u16 => Some(UiAction::PlayInOrder),
            id if id == Id::Shuffle as u16 => Some(UiAction::Shuffle),
            id if id == Id::Resume as u16 => Some(UiAction::Resume),
            id if id == Id::Replay as u16 => Some(UiAction::Replay),
            id if id == Id::PlayPause as u16 => Some(UiAction::PlayPause),
            id if id == Id::Back as u16 => Some(UiAction::Back),
            id if id == Id::Next as u16 => Some(UiAction::Next),
            id if id == Id::RetryPlayback as u16 => Some(UiAction::RetryPlayback),
            id if id == Id::ConnectSpotify as u16 => Some(UiAction::ConnectSpotify),
            id if id == Id::DisconnectSpotify as u16 => Some(UiAction::DisconnectSpotify),
            id if id == Id::Favourite as u16 => Some(UiAction::ToggleFavourite),
            id if id == Id::Discord as u16 => Some(UiAction::ToggleDiscord),
            id if id == Id::OpenYouTube as u16 => Some(UiAction::OpenOnYouTube),
            id if id == Id::DismissStatus as u16 => Some(self.dismiss_status()),
            id if id == Id::ToggleUnavailable as u16 => {
                self.reviewing.set(false);
                self.expanded.set(!self.expanded.get());
                self.layout();
                None
            }
            id if id == Id::ToggleRecordings as u16
                && !self.recording_items.borrow().is_empty() =>
            {
                self.expanded.set(false);
                let open = !self.reviewing.get();
                self.reviewing.set(open);
                if open {
                    self.recorded.set(self.recording_count.get() == 0);
                    set_text(self[Id::ReviewSearch], "");
                    self.filter_recordings(None);
                }
                self.layout();
                let focus = if open { Id::Recordings } else { Id::Queue };
                unsafe { SetFocus(self[focus]) };
                None
            }
            id if id == Id::SearchQueue as u16 => {
                self.toggle_queue_search();
                None
            }
            id => {
                if let Some(tab) = TABS.into_iter().find(|tab| *tab as u16 == id) {
                    self.select_tab(tab);
                }
                None
            }
        }
    }

    fn move_opening(&self, index: usize, direction: isize) -> Option<UiAction> {
        let moved = index.checked_add_signed(direction)?;
        let list = self[Id::Opening];
        if moved >= unsafe { SendMessageW(list, LVM_GETITEMCOUNT, 0, 0) } as usize {
            return None;
        }
        let mut item: LVITEMW = unsafe { std::mem::zeroed() };
        item.stateMask = LVIS_SELECTED | LVIS_FOCUSED;
        unsafe { SendMessageW(list, LVM_SETITEMSTATE, index, &item as *const _ as isize) };
        item.state = item.stateMask;
        unsafe {
            SendMessageW(list, LVM_SETITEMSTATE, moved, &item as *const _ as isize);
            SendMessageW(list, LVM_ENSUREVISIBLE, moved, 0);
        }
        Some(if direction < 0 {
            UiAction::MoveOpeningUp(index)
        } else {
            UiAction::MoveOpeningDown(index)
        })
    }
}

fn register_class() -> Result<(), HostError> {
    let common = INITCOMMONCONTROLSEX {
        dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32,
        dwICC: ICC_LISTVIEW_CLASSES | ICC_BAR_CLASSES,
    };
    if unsafe { InitCommonControlsEx(&common) } == 0 {
        return Err(Error::from_win32());
    }
    let mut class: WNDCLASSW = unsafe { std::mem::zeroed() };
    class.hInstance = unsafe { GetModuleHandleW(null()) };
    class.lpszClassName = WINDOW_CLASS;
    class.lpfnWndProc = Some(window_proc);
    class.hCursor = unsafe { LoadCursorW(null_mut(), IDC_ARROW) };
    class.hIcon = app_icon(unsafe { GetSystemMetrics(SM_CXICON) });
    if unsafe { RegisterClassW(&class) } == 0
        && unsafe { GetLastError() } != ERROR_CLASS_ALREADY_EXISTS
    {
        return Err(Error::from_win32());
    }
    Ok(())
}

fn create_controls(window: HWND) -> Result<Controls, HostError> {
    use ControlClass::{Button as BUTTON, Edit as EDIT, List as LIST, Text as TEXT};

    const SS_NOPREFIX: u32 = 0x0080;
    const SS_NOTIFY: u32 = 0x0100;
    const OWNER_DATA: u32 =
        LVS_REPORT | LVS_OWNERDATA | LVS_NOCOLUMNHEADER | LVS_SINGLESEL | LVS_SHOWSELALWAYS;

    let mut controls = [null_mut(); Id::Count as usize];
    for (id, class, label, style) in [
        // First, so that it lies above the other controls, with its buttons inside it.
        (Id::Status, TEXT, "", WS_CLIPCHILDREN),
        (Id::RetryPlayback, BUTTON, "Retry playback", 0),
        (Id::DismissStatus, BUTTON, "Dismiss", 0),
        (Id::LibraryLabel, TEXT, "LIBRARY", 0),
        (
            Id::InputLabel,
            TEXT,
            "Playlist links or IDs, one per line",
            0,
        ),
        (
            Id::Input,
            EDIT,
            "",
            (ES_MULTILINE | ES_AUTOVSCROLL | ES_AUTOHSCROLL | ES_WANTRETURN) as u32,
        ),
        (Id::Import, BUTTON, "Import", 0),
        (Id::RecallLinks, BUTTON, "Saved links", 0),
        (Id::SavedPlaylists, LIST, "Saved links", OWNER_DATA),
        (Id::ConnectSpotify, BUTTON, "Connect Spotify", 0),
        (Id::DisconnectSpotify, BUTTON, "Disconnect Spotify", 0),
        (Id::Playlists, LIST, "Playlists", OWNER_DATA),
        (Id::PlayInOrder, BUTTON, "Play", 0),
        (Id::Shuffle, BUTTON, "Shuffle", 0),
        (Id::Resume, BUTTON, "Resume last session", 0),
        (Id::Replay, BUTTON, "Replay this order", 0),
        // A group of radio buttons has arrow keys and a selected state.
        (
            Id::TracksTab,
            BUTTON,
            "Tracks",
            BS_AUTORADIOBUTTON as u32 | WS_GROUP,
        ),
        (Id::OpeningTab, BUTTON, "Opening", BS_AUTORADIOBUTTON as u32),
        (Id::QueueTab, BUTTON, "Up next", BS_AUTORADIOBUTTON as u32),
        (
            Id::Discord,
            BUTTON,
            "Sign in to Discord and share music",
            WS_GROUP,
        ),
        (Id::TracksSearch, EDIT, "", ES_AUTOHSCROLL as u32 | WS_GROUP),
        (Id::Tracks, LIST, "Tracks", OWNER_DATA),
        (Id::Opening, LIST, "Opening tracks", OWNER_DATA),
        (Id::QueueLabel, TEXT, "UP NEXT", 0),
        (Id::SearchQueue, BUTTON, "Search queue", 0),
        (Id::QueueSearch, EDIT, "", ES_AUTOHSCROLL as u32),
        (Id::Queue, LIST, "Up next", OWNER_DATA),
        (Id::Unavailable, LIST, "Unavailable on YouTube", OWNER_DATA),
        (Id::ToggleUnavailable, BUTTON, "", 0),
        (Id::ReviewSearch, EDIT, "", ES_AUTOHSCROLL as u32),
        (Id::ToggleRecorded, BUTTON, "Recorded", 0),
        (
            Id::Recordings,
            LIST,
            "Tracks needing a recording",
            OWNER_DATA,
        ),
        (Id::Suggestions, BUTTON, "Suggestions", 0),
        (Id::Video, EDIT, "", ES_AUTOHSCROLL as u32 | WS_BORDER),
        (Id::ConfirmRecording, BUTTON, "Confirm recording", 0),
        (
            Id::RecordingFeedback,
            TEXT,
            "Select a song, then choose or paste a video.",
            0,
        ),
        (Id::ToggleRecordings, BUTTON, "", 0),
        (Id::Title, TEXT, "", SS_NOTIFY),
        (Id::Artist, TEXT, "", 0),
        (Id::Subtitle, TEXT, "", 0),
        (Id::Back, BUTTON, "Back", 0),
        (Id::PlayPause, BUTTON, "Play", 0),
        (Id::Next, BUTTON, "Next", 0),
        (Id::Favourite, BUTTON, "Add to favourites", 0),
        (Id::OpenYouTube, BUTTON, "Open on YouTube", 0),
        (Id::Volume, ControlClass::Slider, "Volume", TBS_NOTICKS),
        (Id::VolumeLabel, TEXT, "", 0),
        (Id::Elapsed, TEXT, "0:00", 0),
        (
            Id::Progress,
            ControlClass::Slider,
            "Track progress",
            TBS_NOTICKS | WS_DISABLED,
        ),
        (Id::Total, TEXT, "--:--", 0),
    ] {
        // The legacy account controls still have no HWND or tab stop.
        if matches!(id, Id::ConnectSpotify | Id::DisconnectSpotify) {
            continue;
        }
        // GDI leaves alpha at zero, which the backdrop would shine through. A layered child has a
        // surface of its own, which the window manager composes as opaque.
        let ex_style = match class {
            // The toast floats above layered lists, and Tab goes into it.
            TEXT if matches!(id, Id::Status) => WS_EX_LAYERED | WS_EX_CONTROLPARENT,
            TEXT | BUTTON | ControlClass::Slider => 0,
            _ => WS_EX_LAYERED,
        };
        let style = style
            | WS_CHILD
            | WS_VISIBLE
            | if class == TEXT {
                SS_NOPREFIX
            } else {
                WS_TABSTOP
            };
        let class_name = match class {
            ControlClass::Slider => TRACKBAR_CLASSW,
            BUTTON => w!("BUTTON"),
            TEXT => w!("STATIC"),
            EDIT => w!("EDIT"),
            LIST => WC_LISTVIEWW,
        };
        let parent = match id {
            Id::RetryPlayback | Id::DismissStatus => controls[Id::Status as usize],
            _ => window,
        };
        let control = unsafe {
            CreateWindowExW(
                ex_style,
                class_name,
                wide(label).as_ptr(),
                style,
                0,
                0,
                0,
                0,
                parent,
                id as usize as _,
                GetModuleHandleW(null()),
                null(),
            )
        };
        if control.is_null() {
            return Err(Error::from_win32());
        }
        if matches!(
            id,
            Id::SavedPlaylists
                | Id::Status
                | Id::ToggleRecordings
                | Id::ReviewSearch
                | Id::ToggleRecorded
                | Id::Recordings
                | Id::Suggestions
                | Id::Video
                | Id::ConfirmRecording
                | Id::RecordingFeedback
        ) {
            unsafe { ShowWindow(control, SW_HIDE) };
        }
        if class == ControlClass::Slider {
            unsafe { SendMessageW(control, TBM_SETRANGE, 0, 100 << 16) };
        }
        if class == LIST {
            let mut column: LVCOLUMNW = unsafe { std::mem::zeroed() };
            column.mask = LVCF_WIDTH;
            column.cx = 180;
            unsafe {
                SendMessageW(control, LVM_SETUNICODEFORMAT, 1, 0);
                SendMessageW(control, LVM_INSERTCOLUMNW, 0, &column as *const _ as isize);
                SendMessageW(
                    control,
                    LVM_SETEXTENDEDLISTVIEWSTYLE,
                    0,
                    (LVS_EX_FULLROWSELECT | LVS_EX_DOUBLEBUFFER | LVS_EX_INFOTIP) as isize,
                );
            }
        }
        controls[id as usize] = control;
    }
    for (id, message, hint) in [
        (Id::TracksSearch, EM_SETCUEBANNER, HINTS[1]),
        (Id::QueueSearch, EM_SETCUEBANNER, HINTS[2]),
        (Id::ReviewSearch, EM_SETCUEBANNER, HINTS[3]),
        (Id::Video, EM_SETCUEBANNER, "YouTube link or video ID"),
    ] {
        let (control, hint) = (controls[id as usize], wide(hint));
        unsafe { SendMessageW(control, message, 1, hint.as_ptr() as isize) };
    }
    Ok(controls)
}

/// Creates the tooltips of the icon buttons, which ask for their text when they open.
fn create_tips(window: HWND, controls: &Controls) -> Result<HWND, HostError> {
    let tips = unsafe {
        CreateWindowExW(
            WS_EX_TOPMOST,
            TOOLTIPS_CLASSW,
            null(),
            WS_POPUP | TTS_ALWAYSTIP | TTS_NOPREFIX,
            0,
            0,
            0,
            0,
            window,
            null_mut(),
            GetModuleHandleW(null()),
            null(),
        )
    };
    if tips.is_null() {
        return Err(Error::from_win32());
    }
    for id in ICON_BUTTONS {
        let mut tool: TTTOOLINFOW = unsafe { std::mem::zeroed() };
        tool.cbSize = size_of::<TTTOOLINFOW>() as u32;
        tool.uFlags = TTF_IDISHWND | TTF_SUBCLASS;
        tool.hwnd = window;
        tool.uId = controls[id as usize] as usize;
        // LPSTR_TEXTCALLBACK
        tool.lpszText = -1isize as *mut u16;
        unsafe { SendMessageW(tips, TTM_ADDTOOLW, 0, &tool as *const _ as isize) };
    }
    Ok(tips)
}

/// Draws the hint in an empty field. The cue banner of Windows is too dark on the card, and a field
/// of several lines has none. Also leaves the Tab key to IsDialogMessage, which shows the focus.
unsafe extern "system" fn field_proc(
    field: HWND,
    message: u32,
    wparam: usize,
    lparam: isize,
    index: usize,
    state: usize,
) -> isize {
    let state = unsafe { &*(state as *const WindowState) };
    let result = unsafe { DefSubclassProc(field, message, wparam, lparam) };
    if message == WM_GETDLGCODE {
        let pressed = unsafe { (lparam as *const MSG).as_ref() };
        if pressed.is_some_and(|key| key.message == WM_KEYDOWN && key.wParam == VK_TAB as usize) {
            return result & !(DLGC_WANTALLKEYS | DLGC_WANTTAB) as isize;
        }
    }
    if message == WM_PAINT && unsafe { GetWindowTextLengthW(field) } == 0 {
        let hint = wide(HINTS[index]);
        let palette = state.painter.palette();
        unsafe {
            let mut area: RECT = std::mem::zeroed();
            SendMessageW(field, EM_GETRECT, 0, &mut area as *mut _ as isize);
            let hdc = GetDC(field);
            let font = SelectObject(hdc, state.font.borrow().0);
            SetTextColor(hdc, palette.text_secondary.colorref());
            SetBkColor(hdc, palette.card_control.colorref());
            DrawTextW(hdc, hint.as_ptr(), -1, &mut area, DT_SINGLELINE);
            SelectObject(hdc, font);
            ReleaseDC(field, hdc);
        }
    }
    result
}

/// Draws a STATIC control with its text directly on the glass behind it.
unsafe extern "system" fn label_proc(
    label: HWND,
    message: u32,
    wparam: usize,
    lparam: isize,
    id: usize,
    state: usize,
) -> isize {
    let state = unsafe { &*(state as *const WindowState) };
    match message {
        WM_CONTEXTMENU if id == Id::Title as usize && lparam != -1 => {
            if state.has_track_title.get() {
                clipboard::copy_title_menu(state.window, message_point(lparam), &get_text(label));
            }
            0
        }
        WM_PAINT | WM_PRINTCLIENT => {
            let rect = state.child_rect(label);
            let origin = POINT {
                x: rect.left,
                y: rect.top,
            };
            let palette = state.painter.palette();
            let style = LABELS.iter().find(|(label, _)| *label as usize == id);
            let style = style.map_or(Type::Label, |(_, style)| *style);
            let color = match style {
                Type::Title => palette.text,
                _ => palette.text_secondary,
            };
            let text = get_text(label);
            let printed = (message == WM_PRINTCLIENT).then_some(wparam as HDC);
            state.painter.paint(label, printed, origin, || {
                state.draw_surface();
                state.painter.text(&text, rect, style, color);
            });
            0
        }
        WM_ERASEBKGND => 1,
        // STATIC would paint the new text itself, outside WM_PAINT.
        WM_SETTEXT => unsafe {
            let result = DefWindowProcW(label, message, wparam, lparam);
            InvalidateRect(label, null(), 0);
            result
        },
        _ => unsafe { DefSubclassProc(label, message, wparam, lparam) },
    }
}

/// Keeps the volume thumb under the pointer from the click to the release.
unsafe extern "system" fn volume_proc(
    slider: HWND,
    message: u32,
    wparam: usize,
    lparam: isize,
    _id: usize,
    state: usize,
) -> isize {
    let state = unsafe { &*(state as *const WindowState) };
    match message {
        WM_LBUTTONDOWN => unsafe {
            SetFocus(slider);
            SetCapture(slider);
            state.dragging.set(true);
        },
        WM_MOUSEMOVE if state.dragging.get() => {}
        WM_LBUTTONUP | WM_CANCELMODE | WM_CAPTURECHANGED => {
            state.dragging.set(false);
            if message != WM_CAPTURECHANGED && unsafe { GetCapture() } == slider {
                unsafe { ReleaseCapture() };
            }
            return unsafe { DefSubclassProc(slider, message, wparam, lparam) };
        }
        _ => return unsafe { DefSubclassProc(slider, message, wparam, lparam) },
    }
    let percent = state.slider_position(slider, lparam as i16 as i32, 100) as isize;
    if percent != unsafe { SendMessageW(slider, TBM_GETPOS, 0, 0) } {
        unsafe { SendMessageW(slider, TBM_SETPOS, 1, percent) };
        (state.send)(UiAction::SetVolume(percent as u8));
    }
    0
}

unsafe extern "system" fn progress_proc(
    slider: HWND,
    message: u32,
    wparam: usize,
    lparam: isize,
    _id: usize,
    state: usize,
) -> isize {
    let state = unsafe { &*(state as *const WindowState) };
    let progress = state.progress.get();
    let preview = || {
        let x = lparam as i16 as i32;
        let position = state.slider_position(slider, x, progress.slider_max());
        let time = progress.time_at(position);
        state.show_position(time);
        time
    };
    match message {
        WM_LBUTTONDOWN if progress.generation.is_some() => {
            unsafe {
                SetFocus(slider);
                SetCapture(slider);
            }
            state.scrubbing.set(true);
            preview();
            return 0;
        }
        WM_MOUSEMOVE if state.scrubbing.get() => {
            preview();
            return 0;
        }
        WM_LBUTTONUP if state.scrubbing.replace(false) => {
            let time = preview();
            if unsafe { GetCapture() } == slider {
                unsafe { ReleaseCapture() };
            }
            state.seek(time);
            return 0;
        }
        WM_CAPTURECHANGED | WM_CANCELMODE if state.scrubbing.replace(false) => {
            state.show_position(progress.position_ms);
            if message == WM_CANCELMODE && unsafe { GetCapture() } == slider {
                unsafe { ReleaseCapture() };
            }
        }
        _ => {}
    }
    unsafe { DefSubclassProc(slider, message, wparam, lparam) }
}

unsafe extern "system" fn window_proc(
    window: HWND,
    message: u32,
    wparam: usize,
    lparam: isize,
) -> isize {
    let state = unsafe { GetWindowLongPtrW(window, GWLP_USERDATA) as *const WindowState };
    let Some(state) = (unsafe { state.as_ref() }) else {
        return unsafe { DefWindowProcW(window, message, wparam, lparam) };
    };
    match message {
        WM_GETMINMAXINFO => {
            let info = unsafe { &mut *(lparam as *mut MINMAXINFO) };
            let (x, y) = state.frame_size(MIN_CLIENT);
            info.ptMinTrackSize = POINT { x, y };
        }
        WM_PAINT | WM_PRINTCLIENT => {
            let printed = (message == WM_PRINTCLIENT).then_some(wparam as HDC);
            let origin = POINT { x: 0, y: 0 };
            state
                .painter
                .paint(window, printed, origin, || state.draw_surface());
        }
        WM_ERASEBKGND => return 1,
        WM_DPICHANGED => {
            let to = unsafe { &*(lparam as *const RECT) };
            // On failure the window keeps the old scale, which is still usable.
            if state.painter.set_dpi(wparam as u16 as u32).is_ok() {
                state.set_font();
                state.set_icons();
            }
            unsafe {
                SetWindowPos(
                    window,
                    null_mut(),
                    to.left,
                    to.top,
                    to.right - to.left,
                    to.bottom - to.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                )
            };
            state.layout();
        }
        WM_SETTINGCHANGE => {
            let settings = Settings::read();
            if settings != state.settings.get() {
                state.apply_settings(settings);
            }
        }
        WM_SYSCOLORCHANGE => {
            // Windows tells only top-level windows; common controls rely on their parent.
            for control in state.controls.iter().filter(|control| !control.is_null()) {
                unsafe { SendMessageW(*control, message, wparam, lparam) };
            }
            state.apply_settings(Settings::read());
        }
        WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX => {
            let palette = state.painter.palette();
            let fill = palette.card_control.colorref();
            unsafe {
                SetTextColor(wparam as HDC, palette.text.colorref());
                SetBkColor(wparam as HDC, fill);
                SetDCBrushColor(wparam as HDC, fill);
                return GetStockObject(DC_BRUSH) as isize;
            }
        }
        // The frame of a text field is wider than the field itself.
        WM_LBUTTONDOWN => {
            let point = POINT {
                x: lparam as i16 as i32,
                y: (lparam >> 16) as i16 as i32,
            };
            let mut fields = FIELDS.into_iter().zip(state.fields.get());
            if let Some((id, _)) = fields.find(|(_, frame)| unsafe { PtInRect(frame, point) } != 0)
            {
                unsafe { SetFocus(state[id]) };
            }
        }
        WM_SYSCOMMAND if wparam & 0xfff0 == EXIT_COMMAND => (state.send)(UiAction::Exit),
        WM_HSCROLL if lparam as HWND == state[Id::Progress] => {
            if matches!(
                wparam as u16 as u32,
                TB_LINEUP | TB_LINEDOWN | TB_PAGEUP | TB_PAGEDOWN | TB_TOP | TB_BOTTOM
            ) {
                let position = unsafe { SendMessageW(state[Id::Progress], TBM_GETPOS, 0, 0) };
                let time = state.progress.get().time_at(position as u64);
                state.show_position(time);
                state.seek(time);
            }
        }
        WM_HSCROLL if lparam as HWND == state[Id::Volume] => {
            if wparam as u16 as u32 == TB_ENDTRACK {
                state.dragging.set(false);
            }
            let percent = unsafe { SendMessageW(state[Id::Volume], TBM_GETPOS, 0, 0) };
            (state.send)(UiAction::SetVolume(percent as u8));
        }
        WM_CLOSE => (state.send)(UiAction::Close),
        WM_WINDOWPOSCHANGED => {
            // Sends WM_SIZE.
            unsafe { DefWindowProcW(window, message, wparam, lparam) };
            let on_screen = unsafe { IsWindowVisible(window) != 0 && IsIconic(window) == 0 };
            if on_screen && !state.layered.replace(true) {
                state.show_layered();
            }
        }
        WM_SIZE if wparam != SIZE_MINIMIZED as usize => state.layout(),
        WM_COMMAND if wparam >> 16 == BN_CLICKED as usize => {
            if let Some(action) = state.command(wparam as u16) {
                (state.send)(action);
            }
        }
        WM_COMMAND if matches!((wparam >> 16) as u32, EN_SETFOCUS | EN_KILLFOCUS) => {
            for frame in state.fields.get() {
                unsafe { InvalidateRect(window, &frame, 0) };
            }
        }
        WM_COMMAND if wparam >> 16 == EN_CHANGE as usize => {
            let id = wparam as u16;
            // The hint comes and goes with the text.
            unsafe { InvalidateRect(lparam as HWND, null(), 1) };
            if id == Id::Input as u16 {
                state.fit_input();
            } else if id == Id::TracksSearch as u16 {
                (state.send)(UiAction::SearchTracks(get_text(state[Id::TracksSearch])));
            } else if id == Id::ReviewSearch as u16 {
                state.filter_recordings(None);
            } else if id == Id::QueueSearch as u16 {
                (state.send)(UiAction::SearchQueue(get_text(state[Id::QueueSearch])));
            }
        }
        WM_NOTIFY if lparam != 0 => {
            let header = unsafe { &*(lparam as *const NMHDR) };
            if header.hwndFrom != state.tips || header.code != TTN_GETDISPINFOW {
                return unsafe { state.list_notify(lparam) };
            }
            // With TTF_IDISHWND the id is the button.
            let name = get_text(header.idFrom as HWND);
            let tip = unsafe { &mut *(lparam as *mut NMTTDISPINFOW) };
            let space = tip.szText.len() as i32;
            tip.lpszText = tip.szText.as_mut_ptr();
            unsafe { lists::copy_text(&name, tip.lpszText, space) };
        }
        _ => return unsafe { DefWindowProcW(window, message, wparam, lparam) },
    }
    0
}

fn set_text(window: HWND, value: &str) {
    // The same text again would only cause a redraw.
    if get_text(window) != value {
        unsafe { SetWindowTextW(window, wide(value).as_ptr()) };
    }
}

fn message_point(lparam: isize) -> POINT {
    POINT {
        x: lparam as i16 as i32,
        y: (lparam >> 16) as i16 as i32,
    }
}

fn get_text(window: HWND) -> String {
    let len = unsafe { GetWindowTextLengthW(window) };
    let mut text = vec![0; len as usize + 1];
    let copied = unsafe { GetWindowTextW(window, text.as_mut_ptr(), text.len() as i32) };
    String::from_utf16_lossy(&text[..copied as usize])
}

#[cfg(test)]
mod tests {
    use super::*;
    use paint::tests::{references, Bitmap};
    use std::collections::BTreeSet;
    use windows_sys::Win32::{
        Graphics::{
            Dwm::{DwmGetWindowAttribute, DWMSBT_NONE, DWMWA_SYSTEMBACKDROP_TYPE},
            Gdi::{
                GetObjectW, GetSysColor, IntersectRect, COLOR_WINDOW, COLOR_WINDOWTEXT, LOGFONTW,
            },
        },
        UI::HiDpi::{
            GetAwarenessFromDpiAwarenessContext, GetWindowDpiAwarenessContext,
            DPI_AWARENESS_PER_MONITOR_AWARE,
        },
        UI::Input::KeyboardAndMouse::{
            VK_DELETE, VK_DOWN, VK_F5, VK_H, VK_RETURN, VK_RIGHT, VK_SPACE, VK_UP,
        },
    };

    /// Gives the window a client area of `width` x `height` 96-DPI units at `dpi`.
    pub(super) fn resize(ui: &Ui, width: i32, height: i32, dpi: u32) {
        ui.state.painter.set_dpi(dpi).unwrap();
        let (right, bottom) = ui.state.frame_size((width, height));
        let wanted = (scale(width, dpi), scale(height, dpi));
        let mut to = RECT {
            left: 0,
            top: 0,
            right,
            bottom,
        };
        let mut client: RECT = unsafe { std::mem::zeroed() };
        // The real frame is as thick as the DPI of the screen asks, so the first size can be off.
        for _ in 0..2 {
            to.right += if client.right > 0 {
                wanted.0 - client.right
            } else {
                0
            };
            to.bottom += if client.right > 0 {
                wanted.1 - client.bottom
            } else {
                0
            };
            unsafe {
                SendMessageW(
                    ui.state.window,
                    WM_DPICHANGED,
                    (dpi << 16 | dpi) as usize,
                    &to as *const _ as isize,
                );
                GetClientRect(ui.state.window, &mut client);
            }
        }
        assert_eq!((client.right, client.bottom), wanted);
    }

    pub(super) fn visible(ui: &Ui, id: Id) -> bool {
        unsafe { IsWindowVisible(ui.state[id]) != 0 }
    }

    pub(super) fn press(ui: &Ui, id: Id) {
        unsafe { SendMessageW(ui.state[id], BM_CLICK, 0, 0) };
    }

    pub(super) fn with_recording_review(mut model: ViewState) -> ViewState {
        model.recordings = Rc::new(vec![RecordingRow {
            track: TrackId::Spotify("fixture".into()),
            public: true,
            title: "Fixture track".into(),
            label: "Fixture track".into(),
            video: None,
            candidates: Vec::new(),
        }]);
        model
    }

    /// What the window draws behind its controls.
    fn surface(ui: &Ui) -> Bitmap {
        let mut client: RECT = unsafe { std::mem::zeroed() };
        unsafe { GetClientRect(ui.state.window, &mut client) };
        let bitmap = Bitmap::new(client.right, client.bottom);
        unsafe { SendMessageW(ui.state.window, WM_PRINTCLIENT, bitmap.hdc as usize, 0) };
        bitmap
    }

    #[test]
    fn transparency_off_uses_solid_background() {
        let ui = Ui::open(|_| {}).unwrap();
        ui.state.apply_settings(Settings {
            transparency: false,
            high_contrast: false,
            animations: true,
        });
        let mut backdrop = 0;
        unsafe {
            DwmGetWindowAttribute(
                ui.state.window,
                DWMWA_SYSTEMBACKDROP_TYPE as u32,
                (&mut backdrop as *mut i32).cast(),
                4,
            )
        };
        assert_eq!(backdrop, DWMSBT_NONE);
        let card = ui.state.surfaces.get()[0];
        let bitmap = surface(&ui);
        assert_eq!(bitmap.pixel(0, 0), 0xff05080a);
        assert_eq!(bitmap.pixel(card.left + 2, card.bottom - 40), 0xff0b1519);

        // The stale setting above is replaced by the real one.
        let current = Settings::read();
        ui.state.settings.set(Settings {
            transparency: !current.transparency,
            ..current
        });
        unsafe { SendMessageW(ui.state.window, WM_SETTINGCHANGE, 0, 0) };
        assert_eq!(ui.state.settings.get(), current);
    }

    #[test]
    fn high_contrast_uses_opaque_system_colours() {
        let ui = Ui::open(|_| {}).unwrap();
        ui.state.apply_settings(Settings {
            transparency: true,
            high_contrast: true,
            animations: true,
        });
        let system = |index| unsafe { GetSysColor(index) };
        let opaque = 0xff000000 | system(COLOR_WINDOW).swap_bytes() >> 8;
        let card = ui.state.surfaces.get()[0];
        let bitmap = surface(&ui);
        assert_eq!(bitmap.pixel(0, 0), opaque);
        assert_eq!(bitmap.pixel(card.left + 2, card.bottom - 40), opaque);
        let text = unsafe { SendMessageW(ui.state[Id::Queue], LVM_GETTEXTCOLOR, 0, 0) };
        assert_eq!(text as u32, system(COLOR_WINDOWTEXT));
    }

    /// The visible native controls that PrintWindow shows as blank.
    fn blank_controls(ui: &Ui) -> Vec<usize> {
        #[link(name = "user32")]
        extern "system" {
            fn PrintWindow(window: HWND, hdc: HDC, flags: u32) -> i32;
        }
        let mut frame: RECT = unsafe { std::mem::zeroed() };
        unsafe { GetWindowRect(ui.state.window, &mut frame) };
        let bitmap = Bitmap::new(frame.right - frame.left, frame.bottom - frame.top);
        assert_ne!(
            unsafe { PrintWindow(ui.state.window, bitmap.hdc, PW_RENDERFULLCONTENT) },
            0
        );
        let drawn = |id: usize, control| {
            let mut rect: RECT = unsafe { std::mem::zeroed() };
            unsafe { GetWindowRect(control, &mut rect) };
            let (left, right) = (rect.left - frame.left, rect.right - frame.left);
            let (top, bottom) = (rect.top - frame.top, rect.bottom - frame.top);
            let pixel = |x, y| bitmap.pixel(x, y) & 0xffffff;
            let centre = pixel((left + right) / 2, (top + bottom) / 2);
            if LISTS.iter().any(|list| *list as usize == id) {
                // An empty list is only its fill.
                return centre == ui.state.painter.palette().card_control.rgb;
            }
            // Every other control has a border, text or a channel.
            let brightness = |pixel: u32| pixel.to_be_bytes().iter().map(|c| *c as u32).sum();
            let levels: Vec<u32> = (top..bottom)
                .flat_map(|y| (left..right).map(move |x| (x, y)))
                .map(|(x, y)| brightness(pixel(x, y)))
                .collect();
            levels.iter().max().unwrap() - levels.iter().min().unwrap() > 60
        };
        let label = |id: usize| LABELS.iter().any(|(label, _)| *label as usize == id);
        (0..Id::Count as usize)
            .filter(|id| !label(*id))
            .filter(|id| {
                let control = ui.state.controls[*id];
                !control.is_null()
                    && unsafe { IsWindowVisible(control) } != 0
                    && !drawn(*id, control)
            })
            .collect()
    }

    #[test]
    fn native_controls_draw_after_a_normal_minimised_or_hidden_start() {
        use std::{
            os::windows::process::CommandExt,
            process::Command,
            time::{Duration, Instant},
        };

        let pump = |time| {
            let end = Instant::now() + Duration::from_millis(time);
            while Instant::now() < end {
                let mut message = unsafe { std::mem::zeroed() };
                while unsafe { PeekMessageW(&mut message, null_mut(), 0, 0, PM_REMOVE) } != 0 {
                    unsafe { DispatchMessageW(&message) };
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        if let Ok(start) = std::env::var(START_PROBE) {
            let mut ui = Ui::open(|_| {}).unwrap();
            // The heart is drawn only with a track, and the progress line is faint without one.
            let model = || ViewState {
                can_favourite: true,
                duration_ms: Some(60_000),
                position_ms: 30_000,
                seek_generation: Some(1),
                ..ViewState::default()
            };
            ui.render(&model());
            let window = ui.state.window;
            pump(300);
            let (on_screen, iconic) =
                unsafe { (IsWindowVisible(window) != 0, IsIconic(window) != 0) };
            assert_eq!(
                (on_screen, iconic),
                match start.parse().unwrap() {
                    SW_HIDE => (false, false),
                    SW_SHOWMINNOACTIVE => (true, true),
                    _ => (true, false),
                }
            );
            // The taskbar restores the window without `Ui::show`.
            unsafe { ShowWindow(window, SW_SHOWNOACTIVATE) };
            let drawn = |ui: &Ui, what: &str| {
                let end = Instant::now() + Duration::from_secs(3);
                loop {
                    pump(200);
                    let blank = blank_controls(ui);
                    if blank.is_empty() {
                        return;
                    }
                    assert!(Instant::now() < end, "{what}: blank controls: {blank:?}");
                }
            };
            drawn(&ui, "first");
            // These were hidden when the window first came on screen.
            press(&ui, Id::OpeningTab);
            press(&ui, Id::SearchQueue);
            drawn(&ui, "opening and queue search");
            press(&ui, Id::ToggleUnavailable);
            for (retry, button) in [(false, Id::DismissStatus), (true, Id::RetryPlayback)] {
                ui.render(&ViewState {
                    status: "Playback failed".into(),
                    status_error: true,
                    can_retry_playback: retry,
                    ..model()
                });
                assert!(visible(&ui, Id::Unavailable) && visible(&ui, Id::Status));
                assert!(visible(&ui, button));
                drawn(&ui, "unavailable list and toast");
            }
            return;
        }
        // Only the first ShowWindow of a process follows its launcher, so each start needs one.
        let failed: Vec<_> = [SW_SHOWNORMAL, SW_SHOWMINNOACTIVE, SW_HIDE]
            .into_iter()
            .filter_map(|start| {
                let output = Command::new(std::env::current_exe().unwrap())
                    .args(["--exact", "--nocapture"])
                    .arg("ui::tests::native_controls_draw_after_a_normal_minimised_or_hidden_start")
                    .env(START_PROBE, start.to_string())
                    .show_window(start as u16)
                    .output()
                    .unwrap();
                let log = String::from_utf8_lossy(&output.stdout).into_owned()
                    + &String::from_utf8_lossy(&output.stderr);
                // A renamed test would succeed without running.
                let passed = output.status.success() && log.contains("1 passed");
                (!passed).then_some((start, log))
            })
            .collect();
        assert!(failed.is_empty(), "{failed:#?}");
    }

    #[test]
    fn dpi_change_rescales_layout() {
        let ui = Ui::open(|_| {}).unwrap();
        for (dpi, input_left, input_top, font_height) in [(96, 43, 76, -13), (144, 65, 114, -20)] {
            let suggested = RECT {
                left: 10,
                top: 20,
                right: 10 + 1100 * dpi / 96,
                bottom: 20 + 700 * dpi / 96,
            };
            let mut window: RECT = unsafe { std::mem::zeroed() };
            let mut font: LOGFONTW = unsafe { std::mem::zeroed() };
            let mut limits: MINMAXINFO = unsafe { std::mem::zeroed() };
            unsafe {
                SendMessageW(
                    ui.state.window,
                    WM_DPICHANGED,
                    (dpi << 16 | dpi) as usize,
                    &suggested as *const _ as isize,
                );
                GetWindowRect(ui.state.window, &mut window);
                let handle = SendMessageW(ui.state[Id::Input], WM_GETFONT, 0, 0);
                let size = size_of::<LOGFONTW>() as i32;
                GetObjectW(handle as _, size, (&mut font as *mut LOGFONTW).cast());
                SendMessageW(
                    ui.state.window,
                    WM_GETMINMAXINFO,
                    0,
                    &mut limits as *mut _ as isize,
                );
            }
            assert_eq!(
                (window.left, window.top, window.right, window.bottom),
                (
                    suggested.left,
                    suggested.top,
                    suggested.right,
                    suggested.bottom
                )
            );
            let mut input: RECT = unsafe { std::mem::zeroed() };
            unsafe {
                GetWindowRect(ui.state[Id::Input], &mut input);
                MapWindowPoints(
                    null_mut(),
                    ui.state.window,
                    (&mut input as *mut RECT).cast(),
                    2,
                );
            }
            assert_eq!((input.left, input.top), (input_left, input_top));
            assert_eq!(font.lfHeight, font_height);
            let client = (limits.ptMinTrackSize.x, limits.ptMinTrackSize.y);
            assert_eq!(client, ui.state.frame_size((900, 610)));
            assert!(client.0 >= scale(900, dpi as u32) && client.1 > scale(610, dpi as u32));
        }
    }

    #[test]
    fn manifest_gives_new_common_controls_and_per_monitor_dpi() {
        let ui = Ui::open(|_| {}).unwrap();
        // Common Controls before version 6 have no cue banners.
        let mut cue = [0u16; 8];
        unsafe {
            SendMessageW(
                ui.state[Id::TracksSearch],
                EM_GETCUEBANNER,
                cue.as_mut_ptr() as usize,
                cue.len() as isize,
            );
            assert_eq!(
                GetAwarenessFromDpiAwarenessContext(GetWindowDpiAwarenessContext(ui.state.window)),
                DPI_AWARENESS_PER_MONITOR_AWARE
            );
        }
        assert_eq!(&cue[..6], &wide("Search")[..6]);
    }

    #[test]
    fn closing_the_window_frees_fonts_and_direct2d() {
        let ui = Ui::open(|_| {}).unwrap();
        let bitmap = surface(&ui);
        // DirectWrite lets go of its factory only after it has drawn some text.
        for id in [Id::Title, Id::Shuffle, Id::Volume, Id::Favourite] {
            unsafe { SendMessageW(ui.state[id], WM_PRINTCLIENT, bitmap.hdc as usize, 0) };
        }
        let font = ui.state.font.borrow().0;
        let factories = ui.state.painter.factories();
        let exists = || {
            let mut info: LOGFONTW = unsafe { std::mem::zeroed() };
            let size = size_of::<LOGFONTW>() as i32;
            unsafe { GetObjectW(font, size, (&mut info as *mut LOGFONTW).cast()) != 0 }
        };
        assert!(exists());
        drop(ui);
        assert!(!exists());
        // Every target, brush, geometry and text format holds a reference to its factory.
        assert_eq!(references(&factories.0), 1);
        assert_eq!(references(&factories.1), 1);
    }

    #[test]
    fn volume_slider_renders_saved_position_and_sends_user_changes() {
        let (send, receive) = std::sync::mpsc::channel();
        let mut ui = Ui::open(move |action| send.send(action).unwrap()).unwrap();
        set_text(ui.state[Id::Input], "PLone\r\nUnfinished draft");
        unsafe { SendMessageW(ui.state[Id::RecallLinks], BM_CLICK, 0, 0) };
        assert_eq!(receive.try_recv().unwrap(), UiAction::RecallLinks);
        ui.show_saved_links(
            ["PLone", "PLtwo", "PLthree"]
                .map(|id| SavedPlaylist {
                    id: crate::catalog::PlaylistId::YouTube(id.into()),
                    details: Some((id.into(), 5)),
                })
                .to_vec(),
        );
        assert_eq!(get_text(ui.state[Id::Input]), "PLone\r\nUnfinished draft");
        ui.state.choose_saved_link(0);
        ui.state.choose_saved_link(1);
        assert_eq!(
            get_text(ui.state[Id::Input]),
            "PLone\r\nUnfinished draft\r\nhttps://www.youtube.com/playlist?list=PLtwo"
        );
        assert!(receive.try_recv().is_err());
        ui.render(&ViewState {
            volume: 36,
            ..ViewState::default()
        });
        let slider = ui.state[Id::Volume];
        unsafe {
            assert_eq!(SendMessageW(slider, TBM_GETRANGEMIN, 0, 0), 0);
            assert_eq!(SendMessageW(slider, TBM_GETRANGEMAX, 0, 0), 100);
            assert_eq!(SendMessageW(slider, TBM_GETPOS, 0, 0), 36);
            assert_eq!(get_text(ui.state[Id::VolumeLabel]), "36%");
            SendMessageW(slider, TBM_SETPOS, 1, 8);
            SendMessageW(ui.state.window, WM_HSCROLL, 0, slider as isize);
        }
        assert_eq!(receive.try_recv().unwrap(), UiAction::SetVolume(8));
    }

    fn click(slider: HWND, x: i32) {
        unsafe { SendMessageW(slider, WM_LBUTTONDOWN, 1, x as isize & 0xffff | 10 << 16) };
    }

    #[test]
    fn click_on_channel_sets_volume_at_cursor() {
        let (send, receive) = std::sync::mpsc::channel();
        let ui = Ui::open(move |action| send.send(action).unwrap()).unwrap();
        let slider = ui.state[Id::Volume];
        let mut channel: RECT = unsafe { std::mem::zeroed() };
        unsafe {
            SendMessageW(
                slider,
                TBM_GETCHANNELRECT,
                0,
                &mut channel as *mut _ as isize,
            )
        };
        click(slider, channel.left + (channel.right - channel.left) / 4);
        let pos = unsafe { SendMessageW(slider, TBM_GETPOS, 0, 0) };
        assert!((24..=26).contains(&pos), "pos {pos}");
        // The default drag may repeat the value; Desktop skips equal volumes.
        let sent: Vec<_> = receive.try_iter().collect();
        assert!(!sent.is_empty());
        for action in sent {
            let UiAction::SetVolume(sent) = action else {
                panic!("expected SetVolume")
            };
            assert!((24..=26).contains(&sent), "sent {sent}");
        }
    }

    #[test]
    fn render_during_drag_keeps_thumb_under_cursor() {
        let mut ui = Ui::open(|_| {}).unwrap();
        let slider = ui.state[Id::Volume];
        let mut channel: RECT = unsafe { std::mem::zeroed() };
        unsafe {
            SendMessageW(
                slider,
                TBM_GETCHANNELRECT,
                0,
                &mut channel as *mut _ as isize,
            )
        };
        click(slider, channel.left + (channel.right - channel.left) / 4);
        ui.render(&ViewState {
            volume: 80,
            ..ViewState::default()
        });
        assert!(unsafe { SendMessageW(slider, TBM_GETPOS, 0, 0) } < 30);
        unsafe {
            SendMessageW(
                ui.state.window,
                WM_HSCROLL,
                TB_ENDTRACK as usize,
                slider as isize,
            )
        };
        ui.render(&ViewState {
            volume: 80,
            ..ViewState::default()
        });
        assert_eq!(unsafe { SendMessageW(slider, TBM_GETPOS, 0, 0) }, 80);
    }

    #[test]
    fn progress_shows_elapsed_and_total_and_unknown_length() {
        let ui = Ui::open(|_| {}).unwrap();
        ui.set_progress(65_400, Some(215_000), Some(1));
        let bar = ui.state[Id::Progress];
        assert_eq!(get_text(ui.state[Id::Elapsed]), "1:05");
        assert_eq!(get_text(ui.state[Id::Total]), "3:35");
        unsafe {
            assert_eq!(SendMessageW(bar, TBM_GETRANGEMAX, 0, 0), 215_000);
            assert_eq!(SendMessageW(bar, TBM_GETPOS, 0, 0), 65_400);
        }
        ui.set_progress(3_000, None, None);
        assert_eq!(get_text(ui.state[Id::Total]), "--:--");
        unsafe { assert_eq!(SendMessageW(bar, TBM_GETPOS, 0, 0), 0) };
    }

    #[test]
    fn progress_clicks_and_drags_to_the_pointer_then_seeks_once() {
        let (send, receive) = std::sync::mpsc::channel();
        let ui = Ui::open(move |action| send.send(action).unwrap()).unwrap();
        let slider = ui.state[Id::Progress];
        let mut channel: RECT = unsafe { std::mem::zeroed() };
        unsafe {
            SendMessageW(
                slider,
                TBM_GETCHANNELRECT,
                0,
                &mut channel as *mut _ as isize,
            )
        };
        let width = channel.right - channel.left;
        let duration = u64::try_from(width).unwrap() * 1_000;
        let pointer = |message, offset| unsafe {
            SendMessageW(slider, message, 0, (channel.left + offset) as isize)
        };

        ui.set_progress(1_000, Some(duration), Some(11));
        pointer(WM_LBUTTONDOWN, 30);
        assert_eq!(get_text(ui.state[Id::Elapsed]), "0:30");
        pointer(WM_LBUTTONUP, 30);
        assert_eq!(
            receive.try_recv(),
            Ok(UiAction::Seek {
                generation: 11,
                position_ms: 30_000
            })
        );

        pointer(WM_LBUTTONDOWN, 45);
        pointer(WM_MOUSEMOVE, 95);
        ui.set_progress(2_000, Some(duration), Some(11));
        assert_eq!(get_text(ui.state[Id::Elapsed]), "1:35");
        assert!(receive.try_recv().is_err());
        pointer(WM_LBUTTONUP, 120);
        assert_eq!(
            receive.try_recv(),
            Ok(UiAction::Seek {
                generation: 11,
                position_ms: 120_000
            })
        );
        assert!(receive.try_recv().is_err());

        pointer(WM_LBUTTONDOWN, 55);
        ui.set_progress(4_000, None, None);
        pointer(WM_LBUTTONUP, 70);
        assert_eq!(get_text(ui.state[Id::Elapsed]), "0:04");
        assert!(receive.try_recv().is_err());
    }

    #[test]
    fn release_or_capture_loss_allows_volume_to_render_without_endtrack() {
        let mut ui = Ui::open(|_| {}).unwrap();
        let slider = ui.state[Id::Volume];
        for message in [WM_CAPTURECHANGED, WM_LBUTTONUP] {
            // A drag guard with no native drag in progress cannot receive TB_ENDTRACK.
            ui.state.dragging.set(true);
            unsafe { SendMessageW(slider, message, 0, 0) };
            ui.render(&ViewState {
                volume: 87,
                ..Default::default()
            });
            assert!(!ui.state.dragging.get());
            assert_eq!(unsafe { SendMessageW(slider, TBM_GETPOS, 0, 0) }, 87);
        }
    }

    #[test]
    fn shipping_window_has_no_spotify_controls_or_commands() {
        let ui = Ui::open(|_| {}).unwrap();
        for id in [
            Id::ConnectSpotify,
            Id::DisconnectSpotify,
            Id::ReviewSearch,
            Id::ToggleRecorded,
            Id::Recordings,
            Id::Suggestions,
            Id::Video,
            Id::ConfirmRecording,
            Id::RecordingFeedback,
            Id::ToggleRecordings,
        ] {
            assert_eq!(unsafe { IsWindowVisible(ui.state[id]) }, 0);
            assert!(ui.state.command(id as u16).is_none());
        }
    }

    #[test]
    fn recording_review_can_confirm_a_candidate_or_a_pasted_video() {
        let (send, receive) = std::sync::mpsc::channel();
        let mut ui = Ui::open(move |action| send.send(action).unwrap()).unwrap();
        let track = TrackId::Spotify("fixture".into());
        let candidate = VideoId("aaaaaaaaaaa".into());
        ui.render(&ViewState {
            recordings: Rc::new(vec![RecordingRow {
                track: track.clone(),
                public: true,
                title: "Spotify song".into(),
                label: "Spotify song".into(),
                video: None,
                candidates: vec![crate::matching::Candidate {
                    video_id: candidate.clone(),
                    title: "YouTube candidate".into(),
                    artists: vec![],
                    channel: None,
                    duration_ms: None,
                    official: false,
                }],
            }]),
            ..ViewState::default()
        });
        if ui.state.narrow.get() {
            press(&ui, Id::QueueTab);
        }
        press(&ui, Id::ToggleRecordings);
        assert!(visible(&ui, Id::Recordings));
        assert!(!visible(&ui, Id::Queue));
        let select = |index| {
            let mut item: LVITEMW = unsafe { std::mem::zeroed() };
            item.stateMask = LVIS_SELECTED;
            unsafe {
                SendMessageW(
                    ui.state[Id::Recordings],
                    LVM_SETITEMSTATE,
                    usize::MAX,
                    &item as *const _ as isize,
                );
                item.state = LVIS_SELECTED;
                SendMessageW(
                    ui.state[Id::Recordings],
                    LVM_SETITEMSTATE,
                    index,
                    &item as *const _ as isize,
                );
            }
        };
        select(0);
        let song = ui.state.selected_recording().unwrap();
        ui.state.choose_candidate(&song, 0);
        press(&ui, Id::ConfirmRecording);
        assert!(matches!(
            receive.try_recv().unwrap(),
            UiAction::ConfirmRecording(id, true, video) if id == track && video == candidate
        ));
        select(0);
        set_text(ui.state[Id::Video], "https://youtu.be/bbbbbbbbbbb");
        press(&ui, Id::ConfirmRecording);
        assert!(matches!(
            receive.try_recv().unwrap(),
            UiAction::ConfirmRecording(id, true, video) if id == track && video == VideoId("bbbbbbbbbbb".into())
        ));
        ui.render(&ViewState::default());
        assert!(visible(&ui, Id::Queue));
        assert!(!visible(&ui, Id::ToggleRecordings));
        assert!(!visible(&ui, Id::Recordings));
    }

    #[test]
    fn playback_error_leaves_recording_controls_reachable_in_the_queue_tab() {
        let mut ui = Ui::open(|_| {}).unwrap();
        resize(&ui, MIN_CLIENT.0, MIN_CLIENT.1, 96);
        ui.render(&with_recording_review(ViewState {
            status: "Playback paused. 3 tracks in a row need a recording. Press Next to continue, or choose a recording in Needs a recording and retry playback.".into(),
            status_error: true,
            can_retry_playback: true,
            ..ViewState::default()
        }));
        press(&ui, Id::QueueTab);
        let rect = |id| ui.state.child_rect(ui.state[id]);
        let clear = |id| {
            assert!(visible(&ui, id));
            let mut overlap = rect(id);
            assert_eq!(
                unsafe { IntersectRect(&mut overlap, &rect(id), &rect(Id::Status)) },
                0,
                "{id:?} overlaps the playback error"
            );
        };
        clear(Id::ToggleRecordings);
        clear(Id::ToggleUnavailable);
        press(&ui, Id::ToggleRecordings);
        for id in [
            Id::RecordingFeedback,
            Id::Video,
            Id::Suggestions,
            Id::ConfirmRecording,
            Id::ToggleRecordings,
        ] {
            clear(id);
        }
    }

    #[test]
    fn controls_stay_apart_and_inside_the_client_area() {
        let mut ui = Ui::open(|_| {}).unwrap();
        assert!(!visible(&ui, Id::Artist));
        ui.render(&with_recording_review(ViewState {
            artist: "Lead, Guest".into(),
            status: "Playback failed".into(),
            status_error: true,
            ..ViewState::default()
        }));
        let overlap = |a: RECT, b: RECT| unsafe { IntersectRect(&mut a.clone(), &a, &b) } != 0;
        let mut checked = BTreeSet::new();
        for dpi in [96, 144] {
            for (width, height) in [MIN_CLIENT, DEFAULT_CLIENT] {
                resize(&ui, width, height, dpi);
                for step in [
                    Id::TracksTab,
                    Id::OpeningTab,
                    Id::QueueTab,
                    Id::SearchQueue,
                    Id::ToggleUnavailable,
                    // Back to the start.
                    Id::ToggleUnavailable,
                    Id::SearchQueue,
                    Id::ToggleRecordings,
                    Id::ToggleRecordings,
                ] {
                    if !visible(&ui, step) {
                        assert!(step == Id::QueueTab && width >= WIDE);
                        continue;
                    }
                    press(&ui, step);
                    let state = &ui.state;
                    let mut client: RECT = unsafe { std::mem::zeroed() };
                    unsafe { GetClientRect(state.window, &mut client) };
                    let surfaces = state.surfaces.get();
                    let bar = surfaces[3];
                    let toast = state.child_rect(state[Id::Status]);
                    assert!(toast.bottom <= bar.top && toast.bottom - toast.top >= scale(34, dpi));
                    assert!(!overlap(toast, surfaces[0]), "the library stays free");
                    let shown: Vec<_> = (0..Id::Count as usize)
                        .filter(|id| {
                            let control = state.controls[*id];
                            // The toast floats, with its button inside it.
                            ![Id::Status, Id::DismissStatus]
                                .map(|id| id as usize)
                                .contains(id)
                                && !control.is_null()
                                && unsafe { IsWindowVisible(control) } != 0
                        })
                        .map(|id| (id, state.child_rect(state.controls[id])))
                        .collect();
                    for (index, (id, rect)) in shown.iter().enumerate() {
                        checked.insert(*id);
                        let what = format!("{id} at {width} x {height}, {dpi} DPI");
                        assert!(rect.right > rect.left && rect.bottom > rect.top, "{what}");
                        // One surface holds the whole control, and the client area the surface.
                        let home = surfaces.iter().find(|surface| {
                            surface.left <= rect.left
                                && surface.top <= rect.top
                                && surface.right >= rect.right
                                && surface.bottom >= rect.bottom
                        });
                        let home = home.unwrap_or_else(|| panic!("{what} is outside"));
                        assert!(home.left >= 0 && home.right <= client.right, "{what}");
                        assert!(home.top >= 0 && home.bottom <= client.bottom, "{what}");
                        for (other, place) in &shown[index + 1..] {
                            assert!(!overlap(*rect, *place), "{what} overlaps {other}");
                        }
                    }
                }
            }
        }
        let excluded = [
            Id::Status,
            Id::RetryPlayback,
            Id::DismissStatus,
            Id::SavedPlaylists,
            Id::Replay,
            Id::ConnectSpotify,
            Id::DisconnectSpotify,
        ]
        .map(|id| id as usize);
        let expected: BTreeSet<_> = (Id::Input as usize..Id::Count as usize)
            .filter(|id| !excluded.contains(id))
            .collect();
        assert_eq!(checked, expected);
        assert_eq!(get_text(ui.state[Id::Artist]), "Lead, Guest");
        ui.render(&ViewState::default());
        assert!(!visible(&ui, Id::Artist));
    }

    #[test]
    fn narrow_width_moves_queue_into_tab() {
        let (send, receive) = std::sync::mpsc::channel();
        let mut ui = Ui::open(move |action| send.send(action).unwrap()).unwrap();
        ui.render(&ViewState {
            queue: Rows::new(3, |_| String::new()),
            queue_total: 412,
            unavailable: Rows::new(2, |_| String::new()),
            ..ViewState::default()
        });
        let shown = |ui: &Ui| {
            [Id::Tracks, Id::Opening, Id::Queue, Id::Unavailable].map(|id| visible(ui, id))
        };
        let checked =
            |ui: &Ui| TABS.map(|id| unsafe { SendMessageW(ui.state[id], BM_GETCHECK, 0, 0) } == 1);
        let focus = |id| unsafe { SetFocus(ui.state[id]) };
        let focused = || unsafe { GetFocus() };
        assert_eq!(get_text(ui.state[Id::QueueLabel]), "UP NEXT \u{b7} 412");

        resize(&ui, 1080, 700, 96);
        assert_eq!(shown(&ui), [true, false, true, false]);
        assert!(!visible(&ui, Id::QueueTab));
        press(&ui, Id::OpeningTab);
        assert_eq!(shown(&ui), [false, true, true, false]);
        press(&ui, Id::SearchQueue);
        assert_eq!(focused(), ui.state[Id::QueueSearch]);
        set_text(ui.state[Id::QueueSearch], "rain");
        assert_eq!(receive.try_recv(), Ok(UiAction::SearchQueue("rain".into())));
        set_text(ui.state[Id::TracksSearch], "sea");
        assert_eq!(receive.try_recv(), Ok(UiAction::SearchTracks("sea".into())));

        // The queue disappears behind its tab, and the keyboard focus leaves it.
        resize(&ui, 980, 700, 96);
        assert_eq!(shown(&ui), [false, true, false, false]);
        assert_eq!(checked(&ui), [false, true, false]);
        assert!(visible(&ui, Id::QueueTab) && !visible(&ui, Id::QueueSearch));
        assert!(!visible(&ui, Id::QueueLabel) && !visible(&ui, Id::ToggleUnavailable));
        assert_eq!(focused(), ui.state.window);
        press(&ui, Id::QueueTab);
        assert_eq!(shown(&ui), [false, false, true, false]);
        assert_eq!(checked(&ui), [false, false, true]);
        assert!(visible(&ui, Id::QueueSearch) && !visible(&ui, Id::TracksSearch));
        press(&ui, Id::ToggleUnavailable);
        assert_eq!(shown(&ui), [false, false, false, true]);
        assert!(!visible(&ui, Id::QueueSearch) && !visible(&ui, Id::SearchQueue));

        // Wide again: the centre shows the tab chosen before, and the rest is as it was.
        focus(Id::QueueTab);
        resize(&ui, 1080, 700, 96);
        assert_eq!(shown(&ui), [false, true, false, true]);
        assert_eq!(checked(&ui), [false, true, false]);
        assert_eq!(focused(), ui.state.window);
        resize(&ui, 900, 610, 144);
        assert_eq!(checked(&ui), [false, false, true]);
        assert_eq!(shown(&ui), [false, false, false, true]);
        press(&ui, Id::ToggleUnavailable);
        assert!(visible(&ui, Id::QueueSearch));
        assert_eq!(get_text(ui.state[Id::QueueSearch]), "rain");
        assert_eq!(get_text(ui.state[Id::TracksSearch]), "sea");
        assert!(receive.try_recv().is_err(), "a resize sends nothing");

        // A closed search must not go on filtering.
        press(&ui, Id::SearchQueue);
        assert!(!visible(&ui, Id::QueueSearch));
        assert_eq!(receive.try_recv(), Ok(UiAction::SearchQueue("".into())));
    }

    #[test]
    fn opening_tab_counts_its_tracks() {
        let mut ui = Ui::open(|_| {}).unwrap();
        resize(&ui, 900, 610, 96);
        let mut tab = |count| {
            ui.render(&ViewState {
                opening: Rows::new(count, |_| String::new()),
                ..ViewState::default()
            });
            let [opening, queue] = [Id::OpeningTab, Id::QueueTab].map(|id| ui.state[id]);
            let (place, next) = (ui.state.child_rect(opening), ui.state.child_rect(queue));
            assert!(place.right < next.left);
            (get_text(opening), place.right - place.left)
        };
        let (name, width) = tab(0);
        assert_eq!(name, "Opening");
        let (name, wider) = tab(12);
        assert_eq!(name, "Opening \u{b7} 12");
        assert!(wider > width);
        assert_eq!(tab(0), ("Opening".into(), width));
    }

    #[test]
    fn the_window_and_the_tray_wear_the_app_icon() {
        use crate::windows_host::app_icon;
        for size in [16, 24, 32, 48, 256] {
            assert!(!app_icon(size).is_null(), "no image of {size} pixels");
        }
        let ui = Ui::open(|_| {}).unwrap();
        for kind in [ICON_SMALL, ICON_BIG] {
            let icon = unsafe { SendMessageW(ui.state.window, WM_GETICON, kind as usize, 0) };
            assert_ne!(icon, 0, "kind {kind}");
        }
        assert_ne!(unsafe { GetClassLongPtrW(ui.state.window, GCLP_HICON) }, 0);
    }

    #[test]
    fn resume_and_replay_share_one_place() {
        let mut ui = Ui::open(|_| {}).unwrap();
        for (can_resume, can_replay, shown, enabled) in [
            (true, false, Id::Resume, true),
            (false, false, Id::Resume, false),
            (false, true, Id::Replay, true),
        ] {
            unsafe {
                EnableWindow(ui.state[Id::Resume], 1);
                SetFocus(ui.state[Id::Resume]);
            }
            ui.render(&ViewState {
                can_resume,
                can_replay,
                ..ViewState::default()
            });
            assert_eq!(visible(&ui, Id::Resume), shown == Id::Resume);
            assert_eq!(visible(&ui, Id::Replay), shown == Id::Replay);
            let state = unsafe { GetWindowLongPtrW(ui.state[shown], GWL_STYLE) } as u32;
            assert_eq!(state & WS_DISABLED == 0, enabled);
            // No key reaches a window whose focus is on a hidden or disabled control.
            let kept = shown == Id::Resume && enabled;
            let expected = if kept {
                ui.state[Id::Resume]
            } else {
                ui.state.window
            };
            assert_eq!(unsafe { GetFocus() }, expected);
        }
    }

    #[test]
    fn icon_buttons_show_their_names_as_tips() {
        let mut ui = Ui::open(|_| {}).unwrap();
        ui.render(&ViewState {
            play_requested: true,
            favourite: true,
            ..ViewState::default()
        });
        let tips = ui.state.tips;
        let count = unsafe { SendMessageW(tips, TTM_GETTOOLCOUNT, 0, 0) };
        let mut names = Vec::new();
        for index in 0..count as usize {
            let mut text = [0u16; 80];
            let mut tool: TTTOOLINFOW = unsafe { std::mem::zeroed() };
            tool.cbSize = size_of::<TTTOOLINFOW>() as u32;
            unsafe {
                let info = &mut tool as *mut _ as isize;
                assert_ne!(SendMessageW(tips, TTM_ENUMTOOLSW, index, info), 0);
                tool.lpszText = text.as_mut_ptr();
                // Asks the window for the text, as when the tip opens.
                let info = &mut tool as *mut _ as isize;
                SendMessageW(tips, TTM_GETTEXTW, text.len(), info);
            }
            let len = text.iter().position(|unit| *unit == 0).unwrap();
            names.push(String::from_utf16(&text[..len]).unwrap());
        }
        assert_eq!(
            names,
            [
                "Back",
                "Pause",
                "Next",
                "Remove from favourites",
                "Open on YouTube",
                "Sign in to Discord and share music",
                "Search queue",
                "Dismiss"
            ]
        );
    }

    #[test]
    fn saved_links_open_below_buttons_and_return_focus_when_closed() {
        let ui = Ui::open(|_| {}).unwrap();
        ui.show_saved_links(vec![SavedPlaylist {
            id: crate::catalog::PlaylistId::YouTube("PLone".into()),
            details: None,
        }]);
        let combo = ui.state[Id::SavedPlaylists];
        assert!(visible(&ui, Id::SavedPlaylists));
        let (field, card) = (ui.state.child_rect(combo), ui.state.surfaces.get()[0]);
        assert!(field.left >= card.left && field.right <= card.right);
        let buttons = ui.state.child_rect(ui.state[Id::Import]);
        assert!(field.top >= buttons.bottom);
        assert_eq!(field.left, buttons.left);
        assert!(visible(&ui, Id::RecallLinks));
        assert!(!visible(&ui, Id::Playlists));
        press(&ui, Id::RecallLinks);
        assert!(!visible(&ui, Id::SavedPlaylists));
        assert_eq!(unsafe { GetFocus() }, ui.state[Id::RecallLinks]);
    }

    #[test]
    fn choosing_a_saved_spotify_link_canonicalizes_and_avoids_duplicate_input() {
        let ui = Ui::open(|_| {}).unwrap();
        let key = "01AAAAAAAAAAAAAAAAAAAA";
        let id = crate::catalog::PlaylistId::SpotifyPublic(key.into());
        let input = ui.state[Id::Input];
        let show = || {
            ui.show_saved_links(vec![SavedPlaylist {
                id: id.clone(),
                details: None,
            }])
        };
        show();
        ui.state.choose_saved_link(0);
        assert_eq!(
            get_text(input),
            format!("https://open.spotify.com/playlist/{key}")
        );
        assert!(!visible(&ui, Id::SavedPlaylists));

        let localized = format!("https://open.spotify.com/intl-th/playlist/{key}?si=share");
        set_text(input, &localized);
        show();
        ui.state.choose_saved_link(0);
        assert_eq!(get_text(input), localized);
    }

    #[test]
    fn link_field_scrolls_from_the_fourth_line() {
        let ui = Ui::open(|_| {}).unwrap();
        let input = ui.state[Id::Input];
        for (key, lines, bar) in [('\r', 3, false), ('\r', 4, true), ('\u{8}', 3, false)] {
            while unsafe { SendMessageW(input, EM_GETLINECOUNT, 0, 0) } != lines {
                unsafe { SendMessageW(input, WM_CHAR, key as usize, 0) };
            }
            let style = unsafe { GetWindowLongPtrW(input, GWL_STYLE) } as u32;
            assert_eq!(style & WS_VSCROLL != 0, bar, "{lines}");
        }
    }

    #[test]
    fn a_click_on_the_frame_of_a_field_focuses_it() {
        let ui = Ui::open(|_| {}).unwrap();
        press(&ui, Id::SearchQueue);
        for (id, frame) in FIELDS.into_iter().zip(ui.state.fields.get()) {
            if id == Id::ReviewSearch {
                continue;
            }
            unsafe {
                SetFocus(ui.state.window);
                let point = (frame.top + 2) << 16 | (frame.left + 8);
                SendMessageW(ui.state.window, WM_LBUTTONDOWN, 1, point as isize);
                assert_eq!(GetFocus(), ui.state[id]);
            }
            // The edge takes the accent colour.
            let edge = surface(&ui).pixel((frame.left + frame.right) / 2, frame.bottom - 1);
            assert_eq!(edge, 0xff22d3ee);
        }
    }

    /// What a user can do; `None` for the dormant Spotify actions.
    fn name(action: &UiAction) -> Option<&'static str> {
        // No wildcard: a new action must be given a place here.
        Some(match action {
            UiAction::RecallLinks => "RecallLinks",
            UiAction::ForgetLink(_) => "ForgetLink",
            UiAction::Import(_) => "Import",
            UiAction::TogglePlaylist(_) => "TogglePlaylist",
            UiAction::CancelImport(_) => "CancelImport",
            UiAction::RetryImport(_) => "RetryImport",
            UiAction::AddOpening(_) => "AddOpening",
            UiAction::RemoveOpening(_) => "RemoveOpening",
            UiAction::MoveOpeningUp(_) => "MoveOpeningUp",
            UiAction::MoveOpeningDown(_) => "MoveOpeningDown",
            UiAction::PlayInOrder => "PlayInOrder",
            UiAction::Shuffle => "Shuffle",
            UiAction::Resume => "Resume",
            UiAction::PlayQueueRow(_) => "PlayQueueRow",
            UiAction::PlayPause => "PlayPause",
            UiAction::SetVolume(_) => "SetVolume",
            UiAction::Seek { .. } => "Seek",
            UiAction::Next => "Next",
            UiAction::Back => "Back",
            UiAction::Replay => "Replay",
            UiAction::RetryPlayback => "RetryPlayback",
            UiAction::Exit => "Exit",
            UiAction::Close => "Close",
            UiAction::SearchTracks(_) => "SearchTracks",
            UiAction::SearchQueue(_) => "SearchQueue",
            UiAction::ToggleFavourite => "ToggleFavourite",
            UiAction::ToggleFavouriteTrack(_) => "ToggleFavouriteTrack",
            UiAction::ToggleFavouriteQueueRow(_) => "ToggleFavouriteQueueRow",
            UiAction::ToggleDiscord => "ToggleDiscord",
            UiAction::OpenOnYouTube => "OpenOnYouTube",
            UiAction::DismissStatus(_) => "DismissStatus",
            UiAction::ConnectSpotify
            | UiAction::DisconnectSpotify
            | UiAction::DismissUnavailable(..)
            | UiAction::DismissReview(..)
            | UiAction::ForgetRecording(..)
            | UiAction::ConfirmRecording(..) => return None,
        })
    }

    #[test]
    fn every_action_is_reachable_at_both_widths() {
        for width in [900, 1080] {
            let (send, receive) = std::sync::mpsc::channel();
            let mut ui = Ui::open(move |action| send.send(action).unwrap()).unwrap();
            resize(&ui, width, 610, 96);
            let model = |can_replay: bool, can_retry_playback| ViewState {
                playlists: Rows::new(2, |_| String::new()),
                tracks: Rows::new(3, |_| String::new()),
                opening: Rows::new(3, |_| String::new()),
                queue: Rows::new(3, |_| String::new()),
                status: "Offline".into(),
                status_error: true,
                can_shuffle: true,
                can_resume: !can_replay,
                can_replay,
                can_next: true,
                can_back: true,
                can_play_pause: true,
                can_retry_playback,
                can_favourite: true,
                can_open_youtube: true,
                duration_ms: Some(60_000),
                seek_generation: Some(1),
                ..ViewState::default()
            };
            // Only what is visible and enabled counts.
            let usable = |ui: &Ui, id| {
                let disabled = unsafe { GetWindowLongPtrW(ui.state[id], GWL_STYLE) } as u32;
                assert!(
                    visible(ui, id) && disabled & WS_DISABLED == 0,
                    "{}",
                    id as u16
                );
            };
            let use_button = |ui: &Ui, id| {
                usable(ui, id);
                press(ui, id);
            };
            let keys = |ui: &Ui, id, keys: &[(u32, u16)]| {
                usable(ui, id);
                let mut item: LVITEMW = unsafe { std::mem::zeroed() };
                item.stateMask = LVIS_FOCUSED;
                item.state = LVIS_FOCUSED;
                for (message, key) in keys {
                    let item = &item as *const _ as isize;
                    unsafe {
                        SendMessageW(ui.state[id], LVM_SETITEMSTATE, 1, item);
                        SendMessageW(ui.state[id], *message, *key as usize, 0);
                    }
                }
            };

            ui.render(&model(false, false));
            for id in [
                Id::Import,
                Id::RecallLinks,
                Id::PlayInOrder,
                Id::Shuffle,
                Id::Resume,
                Id::Back,
                Id::PlayPause,
                Id::Next,
                Id::Favourite,
                Id::OpenYouTube,
                Id::Discord,
                Id::DismissStatus,
            ] {
                use_button(&ui, id);
            }
            ui.show_saved_links(
                ["PLa", "PLb"]
                    .map(|id| SavedPlaylist {
                        id: crate::catalog::PlaylistId::YouTube(id.into()),
                        details: None,
                    })
                    .to_vec(),
            );
            keys(&ui, Id::SavedPlaylists, &[(WM_KEYDOWN, VK_DELETE)]);
            use_button(&ui, Id::RecallLinks);
            let list = [VK_SPACE, VK_DELETE, VK_F5].map(|key| (WM_KEYDOWN, key));
            keys(&ui, Id::Playlists, &list);
            use_button(&ui, Id::TracksTab);
            usable(&ui, Id::TracksSearch);
            set_text(ui.state[Id::TracksSearch], "a");
            let row = [VK_RETURN, VK_H].map(|key| (WM_KEYDOWN, key));
            keys(&ui, Id::Tracks, &row);
            use_button(&ui, Id::OpeningTab);
            let moves = [(WM_SYSKEYDOWN, VK_UP), (WM_SYSKEYDOWN, VK_DOWN)];
            keys(&ui, Id::Opening, &moves);
            keys(&ui, Id::Opening, &[(WM_KEYDOWN, VK_DELETE)]);
            if width < WIDE {
                use_button(&ui, Id::QueueTab);
            }
            keys(&ui, Id::Queue, &row);
            use_button(&ui, Id::SearchQueue);
            usable(&ui, Id::QueueSearch);
            set_text(ui.state[Id::QueueSearch], "a");
            for id in [Id::Volume, Id::Progress] {
                usable(&ui, id);
                unsafe { SendMessageW(ui.state[id], WM_KEYDOWN, VK_RIGHT as usize, 0) };
            }
            ui.render(&model(true, true));
            use_button(&ui, Id::Replay);
            use_button(&ui, Id::RetryPlayback);
            unsafe {
                // The item in the system menu.
                let menu = GetSystemMenu(ui.state.window, 0);
                let mut text = [0u16; 40];
                let exit = EXIT_COMMAND as u32;
                let len = GetMenuStringW(menu, exit, text.as_mut_ptr(), 40, MF_BYCOMMAND);
                assert_eq!(
                    String::from_utf16_lossy(&text[..len as usize]),
                    "Exit YouRandy"
                );
                SendMessageW(ui.state.window, WM_SYSCOMMAND, EXIT_COMMAND, 0);
                SendMessageW(ui.state.window, WM_CLOSE, 0, 0);
            }
            let sent: BTreeSet<_> = receive.try_iter().filter_map(|sent| name(&sent)).collect();
            let all = BTreeSet::from([
                "RecallLinks",
                "ForgetLink",
                "Import",
                "TogglePlaylist",
                "CancelImport",
                "RetryImport",
                "AddOpening",
                "RemoveOpening",
                "MoveOpeningUp",
                "MoveOpeningDown",
                "PlayInOrder",
                "Shuffle",
                "Resume",
                "PlayQueueRow",
                "PlayPause",
                "SetVolume",
                "Seek",
                "Next",
                "Back",
                "Replay",
                "RetryPlayback",
                "Exit",
                "Close",
                "SearchTracks",
                "SearchQueue",
                "ToggleFavourite",
                "ToggleFavouriteTrack",
                "ToggleFavouriteQueueRow",
                "OpenOnYouTube",
                "ToggleDiscord",
                "DismissStatus",
            ]);
            assert_eq!(sent, all);
        }
    }

    #[test]
    fn native_window_dispatches_commands_and_can_be_recreated() {
        let (send, receive) = std::sync::mpsc::channel();
        let mut ui = Ui::open(move |action| send.send(action).unwrap()).unwrap();
        let rows_requested = Rc::new(Cell::new(0));
        let observed = Rc::clone(&rows_requested);
        ui.render(&ViewState {
            queue: Rows::new(10_000, move |index| {
                observed.set(observed.get() + 1);
                format!("Track {index}")
            }),
            can_next: true,
            ..ViewState::default()
        });

        let queue = ui.state[Id::Queue];
        let mut label = [0; 20];
        let mut info: NMLVDISPINFOW = unsafe { std::mem::zeroed() };
        info.hdr.hwndFrom = queue;
        info.hdr.code = LVN_GETDISPINFOW;
        info.item.mask = LVIF_TEXT;
        info.item.iItem = 9_999;
        info.item.pszText = label.as_mut_ptr();
        info.item.cchTextMax = label.len() as i32;
        assert_eq!(
            unsafe { SendMessageW(queue, LVM_GETITEMCOUNT, 0, 0) },
            10_000
        );
        unsafe {
            SendMessageW(
                ui.state.window,
                WM_NOTIFY,
                Id::Queue as usize,
                &mut info as *mut _ as isize,
            );
        }
        assert_eq!(&label[..11], wide("Track 9999"));

        let click = |from_right: i32| {
            let mut row: RECT = unsafe { std::mem::zeroed() };
            row.left = LVIR_BOUNDS as i32;
            unsafe {
                assert_ne!(
                    SendMessageW(queue, LVM_GETITEMRECT, 2, &mut row as *mut _ as isize),
                    0
                );
                let x = row.right - scale(from_right, ui.state.painter.dpi());
                let point = (((row.top + row.bottom) / 2) << 16 | x) as isize;
                // The list view can pump mouse-up itself while checking for a drag.
                PostMessageW(queue, WM_LBUTTONUP, 0, point);
                SendMessageW(queue, WM_LBUTTONDOWN, 1, point);
                let mut message = std::mem::zeroed();
                if PeekMessageW(&mut message, queue, WM_LBUTTONUP, WM_LBUTTONUP, PM_REMOVE) != 0 {
                    DispatchMessageW(&message);
                }
            }
        };
        click(100);
        assert_eq!(receive.try_recv(), Ok(UiAction::PlayQueueRow(2)));
        // The heart is at the right end.
        click(18);
        assert_eq!(receive.try_recv(), Ok(UiAction::ToggleFavouriteQueueRow(2)));

        ui.render(&ViewState {
            unavailable: Rows::new(2, |index| format!("Gone {index}")),
            can_next: true,
            ..ViewState::default()
        });
        let toggle = ui.state[Id::ToggleUnavailable];
        let visible = |id| unsafe { IsWindowVisible(ui.state[id]) } != 0;
        assert_eq!(get_text(toggle), "Unavailable (2): Show");
        assert!(visible(Id::Queue) && !visible(Id::Unavailable));
        unsafe { SendMessageW(toggle, BM_CLICK, 0, 0) };
        assert!(!visible(Id::Queue) && visible(Id::Unavailable));
        assert_eq!(get_text(toggle), "Unavailable (2): Hide");
        assert_eq!(
            unsafe { SendMessageW(ui.state[Id::Unavailable], LVM_GETITEMCOUNT, 0, 0) },
            2
        );
        unsafe { SendMessageW(toggle, BM_CLICK, 0, 0) };
        assert!(visible(Id::Queue) && !visible(Id::Unavailable));

        set_text(ui.state[Id::TracksSearch], "hon hop");
        assert!(matches!(receive.try_recv(), Ok(UiAction::SearchTracks(q)) if q == "hon hop"));
        set_text(ui.state[Id::QueueSearch], "x");
        assert!(matches!(receive.try_recv(), Ok(UiAction::SearchQueue(q)) if q == "x"));

        unsafe {
            SendMessageW(ui.state.controls[Id::Next as usize], BM_CLICK, 0, 0);
            SendMessageW(ui.state.window, WM_CLOSE, 0, 0);
        }
        assert!(matches!(receive.try_recv(), Ok(UiAction::Next)));
        assert!(matches!(receive.try_recv(), Ok(UiAction::Close)));
        assert!(rows_requested.get() < 10_000);
        let window = ui.state.window;
        drop(ui);
        assert_eq!(unsafe { IsWindow(window) }, 0);
        assert!(Ui::open(|_| {}).unwrap().is_open());
    }
}
