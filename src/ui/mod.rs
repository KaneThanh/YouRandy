use std::{
    cell::{Cell, RefCell},
    ptr::{null, null_mut},
    rc::Rc,
};

use windows::core::Error;
use windows_sys::{
    core::{w, PCWSTR},
    Win32::{
        Foundation::{GetLastError, ERROR_CLASS_ALREADY_EXISTS, HWND, POINT, RECT},
        Graphics::Gdi::{
            CreateFontW, DeleteObject, GetStockObject, InvalidateRect, MapWindowPoints,
            RedrawWindow, SetBkColor, SetDCBrushColor, SetTextColor, CLEARTYPE_QUALITY,
            CLIP_DEFAULT_PRECIS, DC_BRUSH, DEFAULT_CHARSET, FW_NORMAL, HDC, HFONT,
            OUT_DEFAULT_PRECIS, RDW_ALLCHILDREN, RDW_ERASE, RDW_FRAME, RDW_INVALIDATE,
        },
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            Controls::*,
            HiDpi::GetSystemMetricsForDpi,
            Input::KeyboardAndMouse::{
                EnableWindow, GetCapture, ReleaseCapture, SetCapture, SetFocus,
            },
            Shell::*,
            WindowsAndMessaging::*,
        },
    },
};

mod controls;
pub mod paint;
pub mod theme;

use paint::{Painter, Type};
use theme::{scale, Palette, Settings};

use crate::{
    catalog::{parse_playlist, TrackId, VideoId},
    recordings::parse_video,
    store::SavedPlaylist,
    windows_host::{wide, HostError},
};

const WINDOW_CLASS: PCWSTR = w!("YouRandy.PlaylistWindow");
// The Windows SDK defines TBM_GETPOS as WM_USER.
const TBM_GETPOS: u32 = WM_USER;
// Sizes are in 96-DPI units, scaled to the DPI of the window.
const MIN_WIDTH: i32 = 930;
const MIN_HEIGHT: i32 = 655;
const MIN_CLIENT_WIDTH: i32 = 900;
const MIN_CLIENT_HEIGHT: i32 = 610;
/// The heart column of the track and queue lists.
const HEART_WIDTH: i32 = 26;
const LISTS: [Id; 5] = [
    Id::Playlists,
    Id::Tracks,
    Id::Opening,
    Id::Queue,
    Id::Unavailable,
];

thread_local! {
    static DIALOG: Cell<HWND> = const { Cell::new(null_mut()) };
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum UiAction {
    RecallLinks,
    Import(String),
    TogglePlaylist(usize),
    CancelImport(usize),
    RetryImport(usize),
    AddOpening(usize),
    RemoveOpening(usize),
    MoveOpeningUp(usize),
    MoveOpeningDown(usize),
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
    ConfirmRecording(TrackId, VideoId),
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
    pub recordings: Rows,
    pub recording_keys: Rc<Vec<(TrackId, Option<VideoId>)>>,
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
            recordings: Rows::default(),
            recording_keys: Rc::default(),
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
            Ok((painter, controls))
        });
        let (painter, controls) = match created {
            Ok(created) => created,
            Err(error) => {
                unsafe { DestroyWindow(window) };
                return Err(error);
            }
        };
        let state = Box::new(WindowState {
            window,
            controls,
            font: RefCell::new(Font(null_mut())),
            painter,
            settings: Cell::new(settings),
            layered: Cell::new(false),
            surfaces: Cell::new(unsafe { std::mem::zeroed() }),
            saved_playlists: RefCell::default(),
            rows: RefCell::default(),
            hearts: RefCell::new([Rc::new(|_| false), Rc::new(|_| false)]),
            recording_keys: RefCell::default(),
            queue_cursor: Cell::new(None),
            unavailable_count: Cell::new(0),
            expanded: Cell::new(false),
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
            for (id, _) in LABELS {
                SetWindowSubclass(
                    state[id],
                    Some(label_proc),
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
        let combo = self.state[Id::SavedPlaylists];
        unsafe {
            SendMessageW(combo, CB_RESETCONTENT, 0, 0);
            for (index, link) in links.iter().enumerate() {
                let label = match &link.details {
                    Some((name, 1)) => format!("{name} (1 track)"),
                    Some((name, count)) => format!("{name} ({count} tracks)"),
                    None => format!("{} (not imported yet)", link.id.provider_link()),
                };
                let row = SendMessageW(combo, CB_ADDSTRING, 0, wide(&label).as_ptr() as isize);
                if row >= 0 {
                    SendMessageW(combo, CB_SETITEMDATA, row as usize, index as isize);
                }
            }
            self.state.saved_playlists.replace(links);
            ShowWindow(combo, SW_SHOW);
            windows_sys::Win32::UI::Input::KeyboardAndMouse::SetFocus(combo);
            SendMessageW(combo, CB_SHOWDROPDOWN, 1, 0);
        }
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

    pub fn render(&mut self, model: &ViewState) {
        let state = &self.state;
        self.set_progress(model.position_ms, model.duration_ms, model.seek_generation);
        if !state.dragging.get() {
            unsafe { SendMessageW(state[Id::Volume], TBM_SETPOS, 1, model.volume.into()) };
        }
        set_text(state[Id::VolumeLabel], &format!("Volume {}%", model.volume));
        state
            .recording_keys
            .replace(Rc::clone(&model.recording_keys));
        let hearts = [&model.track_favourite, &model.queue_favourite].map(Rc::clone);
        let previous = state.hearts.replace(hearts);
        for (id, (old, new)) in [Id::Tracks, Id::Queue].into_iter().zip(
            previous
                .iter()
                .zip([&model.track_favourite, &model.queue_favourite]),
        ) {
            if !Rc::ptr_eq(old, new) {
                unsafe { InvalidateRect(state[id], null(), 0) };
            }
        }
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
            if previous.len != rows.len {
                unsafe { SendMessageW(list, LVM_SETITEMCOUNT, rows.len, LVSICF_NOSCROLL as isize) };
            }
            if !Rc::ptr_eq(&previous.label, &rows.label) {
                unsafe { InvalidateRect(list, null(), 0) };
            }
        }
        if state.unavailable_count.replace(model.unavailable.len) != model.unavailable.len {
            state.show_unavailable();
        }
        if state.queue_cursor.replace(model.queue_cursor) != model.queue_cursor {
            if let Some(cursor) = model
                .queue_cursor
                .filter(|cursor| *cursor < model.queue.len)
            {
                unsafe { SendMessageW(state[Id::Queue], LVM_ENSUREVISIBLE, cursor, 0) };
            }
        }

        let title = if model.title.is_empty() {
            "No track selected"
        } else {
            &model.title
        };
        set_text(state[Id::Title], title);
        let names = ["Add to favourites", "Remove from favourites"];
        state.set_on(Id::Favourite, model.favourite, names);
        state.set_on(Id::PlayPause, model.play_requested, ["Play", "Pause"]);
        state.set_toast(&model.status, model.status_error, model.can_retry_playback);
        for (id, enabled) in [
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
            unsafe { EnableWindow(state[id], enabled.into()) };
        }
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
const LABELS: [(Id, Type); 9] = [
    (Id::InputLabel, Type::Label),
    (Id::PlaylistsLabel, Type::Label),
    (Id::TracksLabel, Type::Label),
    (Id::OpeningLabel, Type::Label),
    (Id::QueueLabel, Type::Label),
    (Id::Title, Type::Title),
    (Id::VolumeLabel, Type::Label),
    (Id::Elapsed, Type::Label),
    (Id::Total, Type::Label),
];

#[derive(Clone, Copy)]
#[repr(u16)]
enum Id {
    Input = 1,
    Import,
    ConnectSpotify,
    DisconnectSpotify,
    Exit,
    Playlists,
    TogglePlaylist,
    CancelImport,
    RetryImport,
    Tracks,
    AddOpening,
    Opening,
    RemoveOpening,
    MoveOpeningUp,
    MoveOpeningDown,
    Queue,
    Recordings,
    Video,
    ConfirmRecording,
    Shuffle,
    Resume,
    Replay,
    Back,
    PlayPause,
    Next,
    RetryPlayback,
    Title,
    Status,
    InputLabel,
    PlaylistsLabel,
    TracksLabel,
    OpeningLabel,
    QueueLabel,
    RecordingsLabel,
    VideoLabel,
    RecordingFeedback,
    ToggleUnavailable,
    Unavailable,
    TracksSearch,
    QueueSearch,
    VolumeLabel,
    Volume,
    Elapsed,
    Progress,
    Total,
    RecallLinks,
    SavedPlaylists,
    Favourite,
    OpenYouTube,
    DismissStatus,
    TracksTab,
    OpeningTab,
    Count,
}

type Controls = [HWND; Id::Count as usize];

#[derive(Clone, Copy, PartialEq)]
enum ControlClass {
    Combo,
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
    painter: Painter,
    font: RefCell<Font>,
    settings: Cell<Settings>,
    /// Whether `show_layered` has run.
    layered: Cell<bool>,
    /// The five cards, then the bar, in client pixels.
    surfaces: Cell<[RECT; 6]>,
    saved_playlists: RefCell<Vec<SavedPlaylist>>,
    rows: RefCell<[Rows; LISTS.len()]>,
    /// `ViewState::track_favourite` and `queue_favourite`, for the heart column.
    hearts: RefCell<[Rc<dyn Fn(usize) -> bool>; 2]>,
    recording_keys: RefCell<Rc<Vec<(TrackId, Option<VideoId>)>>>,
    queue_cursor: Cell<Option<usize>>,
    unavailable_count: Cell<usize>,
    /// Whether the unavailable list is expanded over the play queue.
    expanded: Cell<bool>,
    /// The volume thumb is held down: `render` must not move it from the model.
    dragging: Cell<bool>,
    progress: Cell<ProgressState>,
    scrubbing: Cell<bool>,
    visuals: [Cell<controls::Visual>; Id::Count as usize],
    toast: RefCell<controls::Toast>,
    /// Where the toast rests after its slide, in client pixels.
    toast_area: Cell<RECT>,
    /// Drawn behind the tabs, in client pixels; empty while they are hidden.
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

    /// Centres the window in the work area at its default size.
    fn place_window(&self) {
        let mut work: RECT = unsafe { std::mem::zeroed() };
        unsafe { SystemParametersInfoW(SPI_GETWORKAREA, 0, (&mut work as *mut RECT).cast(), 0) };
        let px = |value| scale(value, self.painter.dpi());
        let (available_width, available_height) = (work.right - work.left, work.bottom - work.top);
        let width = available_width.clamp(px(MIN_WIDTH), px(1080));
        let height = available_height.clamp(px(MIN_HEIGHT), px(760));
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

    fn set_font(&self) {
        let font = Font::new(&self.painter);
        for control in self.controls.iter().filter(|control| !control.is_null()) {
            unsafe { SendMessageW(*control, WM_SETFONT, font.0 as usize, 1) };
        }
        // Frees the old font after the last control let go of it.
        self.font.replace(font);
    }

    /// Gives native controls the dark Windows theme, or the system one in high contrast.
    fn style_controls(&self) {
        let high_contrast = self.settings.get().high_contrast;
        for control in self.controls.iter().filter(|control| !control.is_null()) {
            let fields = [Id::TracksSearch, Id::QueueSearch, Id::SavedPlaylists];
            let name = if high_contrast {
                null()
            } else if fields.iter().any(|id| self[*id] == *control) {
                w!("DarkMode_CFD")
            } else {
                w!("DarkMode_Explorer")
            };
            unsafe { SetWindowTheme(*control, name, null()) };
        }
        let palette = self.painter.palette();
        let fill = palette.card_control.colorref() as isize;
        for id in LISTS {
            unsafe {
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
        let [cards @ .., bar] = self.surfaces.get();
        for card in cards {
            self.painter.card(card);
        }
        self.painter.bar(bar);
        let strip = self.tab_strip.get();
        if strip.right > strip.left {
            let radius = scale(12, self.painter.dpi()) as f32;
            let fill = self.painter.palette().tab_strip;
            self.painter.fill(strip, radius, fill);
        }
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

    fn layout(&self) {
        let mut client: RECT = unsafe { std::mem::zeroed() };
        unsafe { GetClientRect(self.window, &mut client) };
        let dpi = self.painter.dpi();
        let width = (client.right * 96 / dpi as i32).max(MIN_CLIENT_WIDTH);
        let height = (client.bottom * 96 / dpi as i32).max(MIN_CLIENT_HEIGHT);
        let margin = 20;
        let gap = 28;
        let half = (width - 2 * margin - gap) / 2;
        let third = (width - 2 * margin - 2 * gap) / 3;
        let right = margin + half + gap;
        let area = |x, y, width, height| RECT {
            left: scale(x, dpi),
            top: scale(y, dpi),
            right: scale(x + width, dpi),
            bottom: scale(y + height, dpi),
        };
        let place = |id, x, y, width, height| {
            let to = area(x, y, width, height);
            unsafe {
                MoveWindow(
                    self[id],
                    to.left,
                    to.top,
                    to.right - to.left,
                    to.bottom - to.top,
                    1,
                )
            };
        };
        let list = |id, x, y, width, height| {
            place(id, x, y, width, height);
            let column = scale(x + width, dpi)
                - scale(x, dpi)
                - unsafe { GetSystemMetricsForDpi(SM_CXVSCROLL, dpi) }
                - 4;
            if matches!(id, Id::Tracks | Id::Queue) {
                let heart = scale(HEART_WIDTH, dpi);
                unsafe {
                    SendMessageW(self[id], LVM_SETCOLUMNWIDTH, 0, heart as isize);
                    SendMessageW(self[id], LVM_SETCOLUMNWIDTH, 1, (column - heart) as isize);
                }
            } else {
                unsafe { SendMessageW(self[id], LVM_SETCOLUMNWIDTH, 0, column as isize) };
            }
        };
        let buttons = |ids: &[Id], x, y, width| {
            let width = (width - 6 * (ids.len() as i32 - 1)) / ids.len() as i32;
            for (index, id) in ids.iter().enumerate() {
                place(*id, x + (width + 6) * index as i32, y, width, 25);
            }
        };

        // Cards reach 8 past their controls, which leaves a gap of 12 between them.
        let card = |x, width| area(x - 8, 164, width + 16, height - 311);
        self.surfaces.set([
            area(margin - 8, 4, half + 16, 150),
            area(right - 8, 4, half + 16, 150),
            card(margin, third),
            card(margin + third + gap, third),
            card(margin + 2 * (third + gap), third),
            area(margin - 8, height - 137, width - 2 * margin + 16, 127),
        ]);

        place(Id::InputLabel, margin, 12, half, 20);
        place(Id::Input, margin, 34, half - 133, 82);
        place(Id::RecallLinks, margin, 121, 100, 25);
        place(Id::SavedPlaylists, margin + 106, 121, half - 106, 260);
        place(Id::Import, margin + half - 125, 34, 125, 26);
        place(Id::PlaylistsLabel, right, 12, half, 20);
        list(Id::Playlists, right, 34, half, 82);
        buttons(
            &[Id::TogglePlaylist, Id::CancelImport, Id::RetryImport],
            right,
            121,
            half,
        );

        for (index, (label, rows)) in [
            (Id::TracksLabel, Id::Tracks),
            (Id::OpeningLabel, Id::Opening),
            (Id::QueueLabel, Id::Queue),
        ]
        .into_iter()
        .enumerate()
        {
            let left = margin + (third + gap) * index as i32;
            let label_width = if index == 2 { third - 176 } else { third };
            place(label, left, 175, label_width, 20);
            // Tracks and the queue get a search box above the list.
            match index {
                0 | 2 => {
                    let search = if index == 0 {
                        Id::TracksSearch
                    } else {
                        Id::QueueSearch
                    };
                    place(search, left, 198, third, 24);
                    list(rows, left, 226, third, height - 411);
                }
                _ => list(rows, left, 198, third, height - 383),
            }
            if index == 2 {
                place(Id::ToggleUnavailable, left + third - 170, 172, 170, 24);
                list(Id::Unavailable, left, 198, third, height - 383);
            }
        }
        self.show_unavailable();
        buttons(&[Id::AddOpening], margin, height - 180, third);
        buttons(
            &[Id::RemoveOpening, Id::MoveOpeningUp, Id::MoveOpeningDown],
            margin + third + gap,
            height - 180,
            third,
        );

        place(
            Id::Title,
            margin,
            height - 130,
            width - 2 * margin - 392,
            24,
        );
        place(Id::Favourite, width - margin - 380, height - 129, 30, 25);
        place(Id::OpenYouTube, width - margin - 344, height - 129, 110, 25);
        place(Id::VolumeLabel, width - margin - 228, height - 125, 82, 20);
        place(Id::Volume, width - margin - 146, height - 129, 146, 25);
        place(Id::Elapsed, margin, height - 101, 44, 18);
        place(
            Id::Progress,
            margin + 48,
            height - 103,
            width - 2 * margin - 96,
            22,
        );
        place(Id::Total, width - margin - 44, height - 101, 44, 18);
        self.place_toast(area(margin, height - 81, width - 2 * margin, 34));
        buttons(
            &[
                Id::Shuffle,
                Id::Resume,
                Id::Replay,
                Id::Back,
                Id::PlayPause,
                Id::Next,
                Id::Exit,
            ],
            margin,
            height - 43,
            width - 2 * margin,
        );
        unsafe { InvalidateRect(self.window, null(), 0) };
    }

    /// Swap the play queue and the unavailable list in the third column.
    fn show_unavailable(&self) {
        let expanded = self.expanded.get();
        let (shown, hidden) = if expanded {
            (Id::Unavailable, Id::Queue)
        } else {
            (Id::Queue, Id::Unavailable)
        };
        unsafe {
            ShowWindow(self[hidden], SW_HIDE);
            ShowWindow(self[shown], SW_SHOW);
            // The queue search filters the queue only, so it steps aside with it.
            ShowWindow(
                self[Id::QueueSearch],
                if expanded { SW_HIDE } else { SW_SHOW },
            );
        }
        let count = self.unavailable_count.get();
        set_text(
            self[Id::QueueLabel],
            if expanded {
                "Unavailable on YouTube (skipped)"
            } else {
                "Play queue"
            },
        );
        set_text(
            self[Id::ToggleUnavailable],
            &if expanded {
                "Show play queue".into()
            } else {
                format!("Show unavailable ({count})")
            },
        );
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

    fn command(&self, id: u16) -> Option<UiAction> {
        if self.controls.get(id as usize)?.is_null() {
            return None;
        }
        match id {
            id if id == Id::Import as u16 => Some(UiAction::Import(get_text(self[Id::Input]))),
            id if id == Id::RecallLinks as u16 => Some(UiAction::RecallLinks),
            id if id == Id::TogglePlaylist as u16 => {
                self.selected(Id::Playlists).map(UiAction::TogglePlaylist)
            }
            id if id == Id::CancelImport as u16 => {
                self.selected(Id::Playlists).map(UiAction::CancelImport)
            }
            id if id == Id::RetryImport as u16 => {
                self.selected(Id::Playlists).map(UiAction::RetryImport)
            }
            id if id == Id::AddOpening as u16 => {
                self.selected(Id::Tracks).map(UiAction::AddOpening)
            }
            id if id == Id::RemoveOpening as u16 => {
                self.selected(Id::Opening).map(UiAction::RemoveOpening)
            }
            id if id == Id::MoveOpeningUp as u16 => self.move_opening(-1),
            id if id == Id::MoveOpeningDown as u16 => self.move_opening(1),
            id if id == Id::ConfirmRecording as u16 => self.confirm_recording(),
            id if id == Id::Shuffle as u16 => Some(UiAction::Shuffle),
            id if id == Id::Resume as u16 => Some(UiAction::Resume),
            id if id == Id::Replay as u16 => Some(UiAction::Replay),
            id if id == Id::PlayPause as u16 => Some(UiAction::PlayPause),
            id if id == Id::Back as u16 => Some(UiAction::Back),
            id if id == Id::Next as u16 => Some(UiAction::Next),
            id if id == Id::RetryPlayback as u16 => Some(UiAction::RetryPlayback),
            id if id == Id::ConnectSpotify as u16 => Some(UiAction::ConnectSpotify),
            id if id == Id::DisconnectSpotify as u16 => Some(UiAction::DisconnectSpotify),
            id if id == Id::Exit as u16 => Some(UiAction::Exit),
            id if id == Id::Favourite as u16 => Some(UiAction::ToggleFavourite),
            id if id == Id::OpenYouTube as u16 => Some(UiAction::OpenOnYouTube),
            id if id == Id::DismissStatus as u16 => Some(self.dismiss_status()),
            id if id == Id::ToggleUnavailable as u16 => {
                self.expanded.set(!self.expanded.get());
                self.show_unavailable();
                None
            }
            _ => None,
        }
    }

    fn move_opening(&self, direction: isize) -> Option<UiAction> {
        let index = self.selected(Id::Opening)?;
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

    fn confirm_recording(&self) -> Option<UiAction> {
        let keys = self.recording_keys.borrow();
        let selected = self
            .selected(Id::Recordings)
            .and_then(|index| keys.get(index));
        let Some((track, candidate)) = selected else {
            set_text(
                self[Id::RecordingFeedback],
                "Select a track or candidate first.",
            );
            return None;
        };
        let input = get_text(self[Id::Video]);
        let video = if input.trim().is_empty() {
            candidate.clone()
        } else {
            parse_video(&input).ok()
        };
        let Some(video) = video else {
            set_text(
                self[Id::RecordingFeedback],
                "Select a candidate or paste a valid YouTube video link or ID.",
            );
            return None;
        };
        set_text(self[Id::RecordingFeedback], "");
        set_text(self[Id::Video], "");
        Some(UiAction::ConfirmRecording(track.clone(), video))
    }

    unsafe fn display_row(&self, info: &mut NMLVDISPINFOW) {
        let item = &mut info.item;
        if item.mask & LVIF_TEXT == 0 || item.pszText.is_null() || item.cchTextMax <= 0 {
            return;
        }
        let list = LISTS.iter().position(|id| self[*id] == info.hdr.hwndFrom);
        let rows = list.map(|index| self.rows.borrow()[index].clone());
        // Tracks and the queue show a heart in column 0 and the title in column 1.
        let heart = match list.map(|index| LISTS[index]) {
            Some(Id::Tracks) => Some(0),
            Some(Id::Queue) => Some(1),
            _ => None,
        };
        let text = rows
            .and_then(|rows| {
                let index = usize::try_from(item.iItem).ok()?;
                (index < rows.len).then(|| match (heart, item.iSubItem) {
                    (Some(heart), 0) if (self.hearts.borrow()[heart])(index) => "♥".into(),
                    (Some(_), 0) => "♡".into(),
                    _ => (rows.label)(index),
                })
            })
            .unwrap_or_default();
        let output =
            unsafe { std::slice::from_raw_parts_mut(item.pszText, item.cchTextMax as usize) };
        let mut len = 0;
        for character in text.chars() {
            if character == '\0' || len + character.len_utf16() >= output.len() {
                break;
            }
            len += character.encode_utf16(&mut output[len..]).len();
        }
        output[len] = 0;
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
    class.hIcon = unsafe { LoadIconW(null_mut(), IDI_APPLICATION) };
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
    const OWNER_DATA: u32 =
        LVS_REPORT | LVS_OWNERDATA | LVS_NOCOLUMNHEADER | LVS_SINGLESEL | LVS_SHOWSELALWAYS;

    let mut controls = [null_mut(); Id::Count as usize];
    for (id, class, label, style) in [
        // First, so that it lies above the other controls, with its buttons inside it.
        (Id::Status, TEXT, "", WS_CLIPCHILDREN),
        (Id::RetryPlayback, BUTTON, "Retry playback", 0),
        (Id::DismissStatus, BUTTON, "Dismiss", 0),
        (
            Id::InputLabel,
            TEXT,
            "Playlist links or IDs (one per line)",
            0,
        ),
        (
            Id::Input,
            EDIT,
            "",
            (ES_MULTILINE | ES_AUTOVSCROLL | ES_WANTRETURN) as u32 | WS_VSCROLL,
        ),
        (Id::Import, BUTTON, "Import playlists", 0),
        (Id::RecallLinks, BUTTON, "Saved links", 0),
        (
            Id::SavedPlaylists,
            ControlClass::Combo,
            "",
            CBS_DROPDOWNLIST as u32 | WS_VSCROLL,
        ),
        (Id::ConnectSpotify, BUTTON, "Connect Spotify", 0),
        (Id::DisconnectSpotify, BUTTON, "Disconnect Spotify", 0),
        (Id::PlaylistsLabel, TEXT, "Playlists and import status", 0),
        (Id::Playlists, LIST, "", OWNER_DATA),
        (Id::TogglePlaylist, BUTTON, "Select / Deselect", 0),
        (Id::CancelImport, BUTTON, "Cancel import", 0),
        (Id::RetryImport, BUTTON, "Retry import", 0),
        // Hidden until the layout has one place for both lists. A group of radio buttons gives
        // them arrow keys and a selected state.
        (
            Id::TracksTab,
            BUTTON,
            "Tracks",
            BS_AUTORADIOBUTTON as u32 | WS_GROUP,
        ),
        (Id::OpeningTab, BUTTON, "Opening", BS_AUTORADIOBUTTON as u32),
        (
            Id::TracksLabel,
            TEXT,
            "Tracks in selected playlists",
            WS_GROUP,
        ),
        (Id::Tracks, LIST, "", OWNER_DATA),
        (Id::AddOpening, BUTTON, "Add to opening tracks", 0),
        (Id::OpeningLabel, TEXT, "Opening tracks (in order)", 0),
        (Id::Opening, LIST, "", OWNER_DATA),
        (Id::RemoveOpening, BUTTON, "Remove", 0),
        (Id::MoveOpeningUp, BUTTON, "Move up", 0),
        (Id::MoveOpeningDown, BUTTON, "Move down", 0),
        (Id::QueueLabel, TEXT, "Play queue", 0),
        (Id::Queue, LIST, "", OWNER_DATA),
        (
            Id::RecordingsLabel,
            TEXT,
            "Spotify tracks needing a recording",
            0,
        ),
        (Id::Recordings, LIST, "", OWNER_DATA),
        (Id::VideoLabel, TEXT, "Optional YouTube video link or ID", 0),
        (Id::Video, EDIT, "", ES_AUTOHSCROLL as u32),
        (Id::ConfirmRecording, BUTTON, "Confirm recording", 0),
        (Id::RecordingFeedback, TEXT, "", 0),
        (Id::Title, TEXT, "", 0),
        (Id::VolumeLabel, TEXT, "Volume", 0),
        (Id::Volume, ControlClass::Slider, "Volume", TBS_NOTICKS),
        (Id::Elapsed, TEXT, "0:00", 0),
        (
            Id::Progress,
            ControlClass::Slider,
            "Track progress",
            TBS_NOTICKS | WS_DISABLED,
        ),
        (Id::Total, TEXT, "--:--", 0),
        (Id::Shuffle, BUTTON, "New Shuffle", 0),
        (Id::Resume, BUTTON, "Resume", 0),
        (Id::Replay, BUTTON, "Replay this order", 0),
        (Id::Back, BUTTON, "Back", 0),
        (Id::PlayPause, BUTTON, "Play", 0),
        (Id::Next, BUTTON, "Next", 0),
        (Id::Exit, BUTTON, "Exit", 0),
        (Id::ToggleUnavailable, BUTTON, "Show unavailable (0)", 0),
        (Id::Unavailable, LIST, "", OWNER_DATA),
        (Id::TracksSearch, EDIT, "", ES_AUTOHSCROLL as u32),
        (Id::QueueSearch, EDIT, "", ES_AUTOHSCROLL as u32),
        (Id::Favourite, BUTTON, "Add to favourites", 0),
        (Id::OpenYouTube, BUTTON, "Open on YouTube", 0),
    ] {
        // Keep the Spotify integration dormant; these controls have no HWND or tab stop.
        if matches!(
            id,
            Id::ConnectSpotify
                | Id::DisconnectSpotify
                | Id::RecordingsLabel
                | Id::Recordings
                | Id::VideoLabel
                | Id::Video
                | Id::ConfirmRecording
                | Id::RecordingFeedback
        ) {
            continue;
        }
        // GDI leaves alpha at zero, which the backdrop would shine through. A layered child has a
        // surface of its own, which the window manager composes as opaque.
        let ex_style = match class {
            // The toast floats above layered lists, and Tab goes into it.
            TEXT if matches!(id, Id::Status) => WS_EX_LAYERED | WS_EX_CONTROLPARENT,
            TEXT | BUTTON | ControlClass::Slider => 0,
            EDIT => WS_EX_LAYERED | WS_EX_CLIENTEDGE,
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
            ControlClass::Combo => w!("COMBOBOX"),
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
        if class == ControlClass::Combo || matches!(id, Id::Status | Id::TracksTab | Id::OpeningTab)
        {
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
                if matches!(id, Id::Tracks | Id::Queue) {
                    SendMessageW(control, LVM_INSERTCOLUMNW, 1, &column as *const _ as isize);
                }
                SendMessageW(
                    control,
                    LVM_SETEXTENDEDLISTVIEWSTYLE,
                    0,
                    (LVS_EX_FULLROWSELECT | LVS_EX_LABELTIP) as isize,
                );
            }
        }
        controls[id as usize] = control;
    }
    let hint = wide("Search: all words, accents optional");
    for id in [Id::TracksSearch, Id::QueueSearch] {
        unsafe {
            SendMessageW(
                controls[id as usize],
                EM_SETCUEBANNER,
                1,
                hint.as_ptr() as isize,
            )
        };
    }
    Ok(controls)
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
            info.ptMinTrackSize.x = scale(MIN_WIDTH, state.painter.dpi());
            info.ptMinTrackSize.y = scale(MIN_HEIGHT, state.painter.dpi());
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
        WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX | WM_CTLCOLORBTN | WM_CTLCOLORSTATIC => {
            let palette = state.painter.palette();
            let in_bar = state.child_rect(lparam as HWND).top >= state.surfaces.get()[5].top;
            let fill = if in_bar && message != WM_CTLCOLORLISTBOX {
                palette.bar_control
            } else {
                palette.card_control
            };
            unsafe {
                SetTextColor(wparam as HDC, palette.text.colorref());
                SetBkColor(wparam as HDC, fill.colorref());
                SetDCBrushColor(wparam as HDC, fill.colorref());
                return GetStockObject(DC_BRUSH) as isize;
            }
        }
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
        WM_COMMAND if wparam as u16 == Id::SavedPlaylists as u16 => {
            let combo = state[Id::SavedPlaylists];
            match (wparam >> 16) as u32 {
                CBN_SELENDOK => {
                    let row = unsafe { SendMessageW(combo, CB_GETCURSEL, 0, 0) };
                    let index = unsafe { SendMessageW(combo, CB_GETITEMDATA, row as usize, 0) };
                    if let Some(link) = state.saved_playlists.borrow().get(index as usize) {
                        let input = state[Id::Input];
                        let mut draft = get_text(input);
                        if !draft
                            .lines()
                            .filter_map(|line| parse_playlist(line).ok())
                            .any(|id| id == link.id)
                        {
                            if !draft.is_empty() && !draft.ends_with('\n') {
                                draft.push_str("\r\n");
                            }
                            draft.push_str(&link.id.provider_link());
                            set_text(input, &draft);
                        }
                    }
                }
                CBN_CLOSEUP => unsafe {
                    ShowWindow(combo, SW_HIDE);
                },
                _ => {}
            }
        }
        WM_COMMAND if wparam >> 16 == BN_CLICKED as usize => {
            if let Some(action) = state.command(wparam as u16) {
                (state.send)(action);
            }
        }
        WM_COMMAND if wparam >> 16 == EN_CHANGE as usize => {
            let id = wparam as u16;
            if id == Id::TracksSearch as u16 {
                (state.send)(UiAction::SearchTracks(get_text(state[Id::TracksSearch])));
            } else if id == Id::QueueSearch as u16 {
                (state.send)(UiAction::SearchQueue(get_text(state[Id::QueueSearch])));
            }
        }
        WM_NOTIFY if lparam != 0 => {
            let header = unsafe { &*(lparam as *const NMHDR) };
            if header.code == LVN_GETDISPINFOW {
                // The list view supplies NMLVDISPINFOW for this notification only.
                unsafe { state.display_row(&mut *(lparam as *mut NMLVDISPINFOW)) };
            } else if header.code == NM_CLICK {
                // Hit-test the click, since NM_CLICK fills iSubItem only in some list view versions.
                let click = unsafe { &*(lparam as *const NMITEMACTIVATE) };
                let mut hit: LVHITTESTINFO = unsafe { std::mem::zeroed() };
                hit.pt = click.ptAction;
                unsafe {
                    SendMessageW(
                        header.hwndFrom,
                        LVM_SUBITEMHITTEST,
                        0,
                        &mut hit as *mut _ as isize,
                    )
                };
                let action = match usize::try_from(hit.iItem) {
                    Ok(row) if header.hwndFrom == state[Id::Queue] && hit.iSubItem == 0 => {
                        Some(UiAction::ToggleFavouriteQueueRow(row))
                    }
                    Ok(row) if header.hwndFrom == state[Id::Queue] => {
                        Some(UiAction::PlayQueueRow(row))
                    }
                    Ok(row) if header.hwndFrom == state[Id::Tracks] && hit.iSubItem == 0 => {
                        Some(UiAction::ToggleFavouriteTrack(row))
                    }
                    _ => None,
                };
                if let Some(action) = action {
                    (state.send)(action);
                }
            }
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
    use windows_sys::Win32::{
        Graphics::{
            Dwm::{DwmGetWindowAttribute, DWMSBT_NONE, DWMWA_SYSTEMBACKDROP_TYPE},
            Gdi::{GetObjectW, GetSysColor, COLOR_WINDOW, COLOR_WINDOWTEXT, LOGFONTW},
        },
        UI::HiDpi::{AdjustWindowRectExForDpi, GetAwarenessFromDpiAwarenessContext},
        UI::HiDpi::{GetWindowDpiAwarenessContext, DPI_AWARENESS_PER_MONITOR_AWARE},
    };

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
        const PROBE: &str = "YOURANDY_TEST_START";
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
        if let Ok(start) = std::env::var(PROBE) {
            let ui = Ui::open(|_| {}).unwrap();
            let window = ui.state.window;
            pump(300);
            let (visible, iconic) =
                unsafe { (IsWindowVisible(window) != 0, IsIconic(window) != 0) };
            assert_eq!(
                (visible, iconic),
                match start.parse().unwrap() {
                    SW_HIDE => (false, false),
                    SW_SHOWMINNOACTIVE => (true, true),
                    _ => (true, false),
                }
            );
            // The taskbar restores the window without `Ui::show`.
            unsafe { ShowWindow(window, SW_SHOWNOACTIVATE) };
            let end = Instant::now() + Duration::from_secs(3);
            loop {
                pump(200);
                let blank = blank_controls(&ui);
                if blank.is_empty() {
                    return;
                }
                assert!(Instant::now() < end, "blank controls: {blank:?}");
            }
        }
        // Only the first ShowWindow of a process follows its launcher, so each start needs one.
        let failed: Vec<_> = [SW_SHOWNORMAL, SW_SHOWMINNOACTIVE, SW_HIDE]
            .into_iter()
            .filter_map(|start| {
                let output = Command::new(std::env::current_exe().unwrap())
                    .args(["--exact", "--nocapture"])
                    .arg("ui::tests::native_controls_draw_after_a_normal_minimised_or_hidden_start")
                    .env(PROBE, start.to_string())
                    .show_window(start as u16)
                    .output()
                    .unwrap();
                let log = String::from_utf8_lossy(&output.stderr).into_owned();
                (!output.status.success()).then_some((start, log))
            })
            .collect();
        assert!(failed.is_empty(), "{failed:#?}");
    }

    #[test]
    fn dpi_change_rescales_layout() {
        let ui = Ui::open(|_| {}).unwrap();
        for (dpi, input_left, input_top, font_height, min_width) in
            [(96, 20, 34, -13, 930), (144, 30, 51, -20, 1395)]
        {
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
            assert_eq!(limits.ptMinTrackSize.x, min_width);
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
        let combo = ui.state[Id::SavedPlaylists];
        assert_eq!(get_text(ui.state[Id::Input]), "PLone\r\nUnfinished draft");
        unsafe {
            for row in [0, 1] {
                SendMessageW(combo, CB_SETCURSEL, row, 0);
                SendMessageW(
                    ui.state.window,
                    WM_COMMAND,
                    ((CBN_SELENDOK as usize) << 16) | Id::SavedPlaylists as usize,
                    combo as isize,
                );
            }
            SendMessageW(combo, CB_SHOWDROPDOWN, 0, 0);
        }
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
            assert_eq!(get_text(ui.state[Id::VolumeLabel]), "Volume 36%");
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
            Id::RecordingsLabel,
            Id::Recordings,
            Id::VideoLabel,
            Id::Video,
            Id::ConfirmRecording,
            Id::RecordingFeedback,
        ] {
            assert_eq!(unsafe { IsWindowVisible(ui.state[id]) }, 0);
            assert!(ui.state.command(id as u16).is_none());
        }
    }

    #[test]
    fn bottom_controls_do_not_overlap_at_minimum_size_and_status_keeps_two_lines() {
        let ui = Ui::open(|_| {}).unwrap();
        let mut frame = RECT {
            left: 0,
            top: 0,
            right: MIN_CLIENT_WIDTH,
            bottom: MIN_CLIENT_HEIGHT,
        };
        let dpi = ui.state.painter.dpi();
        frame.right = scale(frame.right, dpi);
        frame.bottom = scale(frame.bottom, dpi);
        unsafe {
            AdjustWindowRectExForDpi(&mut frame, WS_OVERLAPPEDWINDOW, 0, 0, dpi);
            MoveWindow(
                ui.state.window,
                0,
                0,
                frame.right - frame.left,
                frame.bottom - frame.top,
                1,
            );
        }
        ui.state.layout();
        let rect = |id| {
            let mut rect: RECT = unsafe { std::mem::zeroed() };
            unsafe { GetWindowRect(ui.state[id], &mut rect) };
            rect
        };
        let status = rect(Id::Status);
        assert!(status.bottom - status.top >= scale(34, dpi));
        let ids = [
            Id::AddOpening,
            Id::MoveOpeningDown,
            Id::Title,
            Id::Favourite,
            Id::OpenYouTube,
            Id::VolumeLabel,
            Id::Volume,
            Id::Elapsed,
            Id::Progress,
            Id::Total,
            Id::Status,
            Id::Shuffle,
            Id::Exit,
        ];
        for (index, first) in ids.into_iter().enumerate() {
            for second in ids.into_iter().skip(index + 1) {
                let (a, b) = (rect(first), rect(second));
                let apart = a.right <= b.left
                    || b.right <= a.left
                    || a.bottom <= b.top
                    || b.bottom <= a.top;
                assert!(apart, "{} overlaps {}", first as usize, second as usize);
            }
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
        let mut notify = |column| unsafe {
            info.item.iSubItem = column;
            SendMessageW(
                ui.state.window,
                WM_NOTIFY,
                Id::Queue as usize,
                &mut info as *mut _ as isize,
            );
        };
        notify(1);
        assert_eq!(&label[..11], wide("Track 9999"));
        notify(0);
        assert_eq!(&label[..2], wide("♡"));

        let click = |column: i32| {
            let mut row: RECT = unsafe { std::mem::zeroed() };
            row.top = column;
            row.left = LVIR_LABEL as i32;
            unsafe {
                assert_ne!(
                    SendMessageW(queue, LVM_GETSUBITEMRECT, 2, &mut row as *mut _ as isize),
                    0
                );
                let point = (((row.top + row.bottom) / 2) << 16 | (row.left + 3)) as isize;
                // The list view can pump mouse-up itself while checking for a drag.
                PostMessageW(queue, WM_LBUTTONUP, 0, point);
                SendMessageW(queue, WM_LBUTTONDOWN, 1, point);
                let mut message = std::mem::zeroed();
                if PeekMessageW(&mut message, queue, WM_LBUTTONUP, WM_LBUTTONUP, PM_REMOVE) != 0 {
                    DispatchMessageW(&message);
                }
            }
        };
        click(1);
        assert_eq!(receive.try_recv(), Ok(UiAction::PlayQueueRow(2)));
        // The narrow first column is the heart.
        click(0);
        assert_eq!(receive.try_recv(), Ok(UiAction::ToggleFavouriteQueueRow(2)));

        ui.render(&ViewState {
            unavailable: Rows::new(2, |index| format!("Gone {index}")),
            can_next: true,
            ..ViewState::default()
        });
        let toggle = ui.state[Id::ToggleUnavailable];
        let visible = |id| unsafe { IsWindowVisible(ui.state[id]) } != 0;
        assert_eq!(get_text(toggle), "Show unavailable (2)");
        assert!(visible(Id::Queue) && !visible(Id::Unavailable));
        unsafe { SendMessageW(toggle, BM_CLICK, 0, 0) };
        assert!(!visible(Id::Queue) && visible(Id::Unavailable));
        assert_eq!(get_text(toggle), "Show play queue");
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
