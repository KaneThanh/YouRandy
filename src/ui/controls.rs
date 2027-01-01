//! Glass painting and motion for the native buttons, sliders and the toast.

use std::{
    ptr::{null, null_mut},
    time::{Duration, Instant},
};

use windows_sys::Win32::{
    Foundation::{HWND, POINT, RECT},
    Graphics::Gdi::{CreateRoundRectRgn, InvalidateRect, SetWindowRgn, HDC},
    UI::{
        Accessibility::NotifyWinEvent,
        Controls::{BST_CHECKED, TBM_GETCHANNELRECT, TBM_GETRANGEMAX, WM_MOUSELEAVE},
        Input::KeyboardAndMouse::{
            GetFocus, IsWindowEnabled, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT,
        },
        Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
        WindowsAndMessaging::*,
    },
};

use super::{
    get_text, lists,
    paint::{Icon, Type},
    set_text,
    theme::{self, scale, Color},
    Id, UiAction, WindowState, TBM_GETPOS,
};

#[derive(Clone, Copy, PartialEq)]
enum Look {
    /// The filled accent pill.
    Primary,
    /// The accent circle, with `GLOW` around it.
    Play,
    Quiet,
    Ghost,
    Transport(Icon),
    Icon(Icon),
    /// A small icon on a square.
    Small(Icon),
    Discord,
    Heart,
    Tab,
    /// The name at the left end and, after a colon, what a click does at the right end.
    Footer,
}

const LOOKS: [(Id, Look); 23] = [
    (Id::Discord, Look::Discord),
    (Id::Import, Look::Quiet),
    (Id::RecallLinks, Look::Quiet),
    (Id::ToggleUnavailable, Look::Footer),
    (Id::ToggleRecordings, Look::Quiet),
    (Id::ToggleRecorded, Look::Quiet),
    (Id::Suggestions, Look::Quiet),
    (Id::ConfirmRecording, Look::Quiet),
    (Id::RetryPlayback, Look::Quiet),
    (Id::PlayInOrder, Look::Quiet),
    (Id::Shuffle, Look::Primary),
    (Id::Resume, Look::Primary),
    (Id::Replay, Look::Ghost),
    (Id::Back, Look::Transport(Icon::Back)),
    (Id::PlayPause, Look::Play),
    (Id::Next, Look::Transport(Icon::Next)),
    (Id::OpenYouTube, Look::Icon(Icon::OpenExternal)),
    (Id::DismissStatus, Look::Icon(Icon::Cancel)),
    (Id::Favourite, Look::Heart),
    (Id::TracksTab, Look::Tab),
    (Id::OpeningTab, Look::Tab),
    (Id::QueueTab, Look::Tab),
    (Id::SearchQueue, Look::Small(Icon::Search)),
];

// Sizes are in 96-DPI units.
const PLAY_SIZE: i32 = 48;
/// The room around the play circle for its glow.
const GLOW: i32 = 8;
const RING: i32 = 2;
const RING_OFFSET: i32 = 2;
const THUMB: i32 = 12;
const TRACK_HEIGHT: i32 = 4;
const TOAST_RADIUS: i32 = 12;
pub(super) const TOAST_SLIDE: i32 = 16;
const TOAST_MIN: i32 = 44;
const TOAST_MAX: i32 = 160;
const RETRY_WIDTH: i32 = 124;
const DISMISS_WIDTH: i32 = 32;

// Far from the timer numbers that the native controls use themselves.
const MOTION_TIMER: usize = 0x5901;
const EXPIRE_TIMER: usize = 0x5902;
const FRAME_MS: u32 = 15;
const EXPIRE_MS: u32 = 4_000;
const HOVER: Duration = Duration::from_millis(120);
const PRESS: Duration = Duration::from_millis(80);
const POP: Duration = Duration::from_millis(150);
const SLIDE: Duration = Duration::from_millis(200);

/// A value that moves to `to` over `length`, or is there already without a `start`.
#[derive(Clone, Copy, Default)]
struct Fade {
    from: f32,
    to: f32,
    start: Option<Instant>,
    length: Duration,
}

impl Fade {
    fn value(self) -> f32 {
        match self.start.map(|start| start.elapsed()) {
            Some(elapsed) if elapsed < self.length => {
                let part = elapsed.as_secs_f32() / self.length.as_secs_f32();
                self.from + (self.to - self.from) * part
            }
            _ => self.to,
        }
    }

    fn moving(self) -> bool {
        self.start
            .is_some_and(|start| start.elapsed() < self.length)
    }
}

/// What a control shows beyond its native state.
#[derive(Clone, Copy, Default)]
pub(super) struct Visual {
    hover: Fade,
    press: Fade,
    /// The heart pop or the toast slide, from 0 to 1.
    once: Fade,
    /// The heart is filled, or the play button shows Pause.
    on: bool,
}

#[derive(Default, PartialEq)]
pub(super) struct Toast {
    text: String,
    error: bool,
    retry: bool,
}

impl Toast {
    fn shown(&self) -> bool {
        !self.text.is_empty() || self.retry
    }

    /// The space left and right of the text, in 96-DPI units.
    fn sides(&self) -> (i32, i32) {
        let button = match (self.retry, self.error) {
            (true, _) => RETRY_WIDTH,
            (false, true) => DISMISS_WIDTH,
            (false, false) => 0,
        };
        (if self.error { 30 } else { 16 }, button + 12)
    }
}

/// The track of a slider in its client coordinates. The middle of the thumb moves from its left
/// to its right edge; the space beside it holds the thumb and its focus ring.
fn track(slider: HWND, dpi: u32) -> RECT {
    let mut client: RECT = unsafe { std::mem::zeroed() };
    unsafe { GetClientRect(slider, &mut client) };
    let side = scale(THUMB / 2 + RING_OFFSET + RING, dpi);
    let height = scale(TRACK_HEIGHT, dpi);
    let top = (client.bottom - height) / 2;
    RECT {
        left: side,
        top,
        right: (client.right - side).max(side + 1),
        bottom: top + height,
    }
}

impl WindowState {
    /// The slider position under the pointer at `x`; `thumb_x` is the inverse.
    pub(super) fn slider_position(&self, slider: HWND, x: i32, max: u64) -> u64 {
        let track = track(slider, self.painter.dpi());
        let span = (track.right - track.left) as u64;
        let x = (x - track.left).clamp(0, span as i32) as u64;
        (x * max + span / 2) / span
    }

    fn thumb_x(&self, slider: HWND) -> i32 {
        let track = track(slider, self.painter.dpi());
        let span = (track.right - track.left) as i64;
        let (position, max) = unsafe {
            (
                SendMessageW(slider, TBM_GETPOS, 0, 0) as i64,
                SendMessageW(slider, TBM_GETRANGEMAX, 0, 0).max(1) as i64,
            )
        };
        track.left + ((position * span + max / 2) / max) as i32
    }

    /// Replaces the painting of every button, slider and the toast.
    pub(super) fn subclass_controls(&self) {
        let state = self as *const WindowState as usize;
        unsafe {
            for (id, _) in LOOKS {
                SetWindowSubclass(self[id], Some(button_proc), id as usize, state);
            }
            for id in [Id::Volume, Id::Progress] {
                SetWindowSubclass(self[id], Some(slider_proc), id as usize, state);
            }
            let toast = Id::Status as usize;
            SetWindowSubclass(self[Id::Status], Some(toast_proc), toast, state);
        }
    }

    fn animate(&self, id: usize, pick: fn(&mut Visual) -> &mut Fade, to: f32, length: Duration) {
        let control = self.controls[id];
        let mut visual = self.visuals[id].get();
        let fade = pick(&mut visual);
        if fade.to == to {
            return;
        }
        // Without a timer nothing would redraw the steps, so change at once.
        let animated = self.settings.get().animations
            && unsafe { SetTimer(control, MOTION_TIMER, FRAME_MS, None) } != 0;
        *fade = Fade {
            from: fade.value(),
            to,
            start: animated.then(Instant::now),
            length,
        };
        self.visuals[id].set(visual);
        unsafe { InvalidateRect(control, null(), 0) };
    }

    /// Plays the heart pop or the toast slide from its start.
    fn play_once(&self, id: Id, length: Duration) {
        let cell = &self.visuals[id as usize];
        cell.set(Visual {
            once: Fade::default(),
            ..cell.get()
        });
        self.animate(id as usize, |visual| &mut visual.once, 1.0, length);
    }

    fn tick(&self, id: usize) {
        let control = self.controls[id];
        let visual = self.visuals[id].get();
        if ![visual.hover, visual.press, visual.once]
            .into_iter()
            .any(Fade::moving)
        {
            unsafe { KillTimer(control, MOTION_TIMER) };
        }
        if id == Id::Status as usize {
            self.move_toast();
        } else {
            unsafe { InvalidateRect(control, null(), 0) };
        }
    }

    fn hover(&self, id: usize, inside: bool) {
        let entered = inside && self.visuals[id].get().hover.to == 0.0;
        let to = f32::from(u8::from(inside));
        self.animate(id, |visual| &mut visual.hover, to, HOVER);
        if entered {
            let mut track = TRACKMOUSEEVENT {
                cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: self.controls[id],
                dwHoverTime: 0,
            };
            unsafe { TrackMouseEvent(&mut track) };
        }
    }

    pub(super) fn update_loading_timer(&self) {
        let button = self[Id::PlayPause];
        if button.is_null() {
            return;
        }
        unsafe {
            if self.loading.get() && self.settings.get().animations {
                SetTimer(button, lists::SPIN_TIMER, lists::SPIN_FRAME_MS, None);
            } else {
                KillTimer(button, lists::SPIN_TIMER);
            }
        }
    }

    /// Switches the heart or the play button. `names` are the window texts for off and on.
    pub(super) fn set_on(&self, id: Id, on: bool, names: [&str; 2]) {
        set_text(self[id], names[usize::from(on)]);
        let cell = &self.visuals[id as usize];
        let visual = cell.get();
        if visual.on == on {
            return;
        }
        cell.set(Visual { on, ..visual });
        unsafe { InvalidateRect(self[id], null(), 0) };
        if on && matches!(id, Id::Favourite) {
            self.play_once(id, POP);
        }
    }

    /// Shows `text`: an error stays until dismissed, information for `EXPIRE_MS`. With `retry`
    /// the toast stays too, because it holds the only Retry playback button.
    pub(super) fn set_toast(&self, text: &str, error: bool, retry: bool) {
        let next = Toast {
            text: text.into(),
            error,
            retry,
        };
        if *self.toast.borrow() == next {
            return;
        }
        let shown = next.shown();
        let previous = self.toast.replace(next);
        let toast = self[Id::Status];
        set_text(toast, text);
        self.show(Id::RetryPlayback, retry);
        self.show(Id::DismissStatus, shown && error && !retry);
        unsafe {
            if shown && !error && !retry {
                SetTimer(toast, EXPIRE_TIMER, EXPIRE_MS, None);
            } else {
                KillTimer(toast, EXPIRE_TIMER);
            }
        }
        if shown {
            self.place_toast(self.toast_area.get());
        }
        if shown && !previous.shown() {
            self.play_once(Id::Status, SLIDE);
            self.move_toast();
        }
        self.show(Id::Status, shown);
        unsafe {
            InvalidateRect(toast, null(), 0);
            if !text.is_empty() && previous.text != text {
                // Screen readers read it without a focus change.
                NotifyWinEvent(EVENT_SYSTEM_ALERT, toast, OBJID_CLIENT, 0);
            }
        }
    }

    pub(super) fn dismiss_status(&self) -> UiAction {
        UiAction::DismissStatus(self.toast.borrow().text.clone())
    }

    /// Puts the toast at the bottom of `area` in client pixels, as high as its text needs, with its
    /// buttons at the right end.
    pub(super) fn place_toast(&self, mut area: RECT) {
        let px = |value| scale(value, self.painter.dpi());
        let width = area.right - area.left;
        let height = {
            let toast = self.toast.borrow();
            let (left, right) = toast.sides();
            let space = (width - px(left) - px(right)).max(1) as f32;
            let (_, text) = self.painter.measure(&toast.text, Type::Status, space);
            (text + px(12)).clamp(px(TOAST_MIN), px(TOAST_MAX))
        };
        area.top = area.bottom - height;
        self.toast_area.set(area);
        self.move_toast();
        let place = |id, button: i32| unsafe {
            let x = width - button - px(4);
            let size = px(TOAST_MIN) - 2 * px(4);
            MoveWindow(self[id], x, (height - size) / 2, button, size, 1);
        };
        let corner = 2 * px(TOAST_RADIUS);
        unsafe {
            SetWindowPos(
                self[Id::Status],
                null_mut(),
                0,
                0,
                width,
                height,
                SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
            // The toast is layered to float above the lists, so its corners cannot be translucent.
            // The window owns the region from here on.
            let region = CreateRoundRectRgn(0, 0, width + 1, height + 1, corner, corner);
            SetWindowRgn(self[Id::Status], region, 1);
            // STATIC keeps its old picture when the size changes.
            InvalidateRect(self[Id::Status], null(), 0);
        }
        place(Id::RetryPlayback, px(RETRY_WIDTH));
        place(Id::DismissStatus, px(DISMISS_WIDTH));
    }

    fn move_toast(&self) {
        let area = self.toast_area.get();
        let slide = self.visuals[Id::Status as usize].get().once;
        let left = slide.to - slide.value();
        let below = scale(TOAST_SLIDE, self.painter.dpi()) as f32 * left * left;
        unsafe {
            SetWindowPos(
                self[Id::Status],
                null_mut(),
                area.left,
                area.top + below.round() as i32,
                0,
                0,
                SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            )
        };
    }

    /// Answers WM_PAINT or WM_PRINTCLIENT: the surface behind `control`, then `draw` on it.
    fn paint_control(&self, id: usize, message: u32, wparam: usize, rect: RECT, draw: impl Fn()) {
        let printed = (message == WM_PRINTCLIENT).then_some(wparam as HDC);
        let origin = POINT {
            x: rect.left,
            y: rect.top,
        };
        let on_toast = [Id::Status, Id::RetryPlayback, Id::DismissStatus]
            .iter()
            .any(|part| *part as usize == id);
        self.painter.paint(self.controls[id], printed, origin, || {
            if on_toast {
                let fill = self.painter.palette().bar_control;
                self.painter.fill(rect, 0.0, fill);
            } else {
                self.draw_surface();
            }
            draw();
        });
    }

    fn focused(&self, control: HWND) -> bool {
        // Windows hides focus marks until the keyboard is used.
        unsafe {
            GetFocus() == control
                && SendMessageW(control, WM_QUERYUISTATE, 0, 0) as u32 & UISF_HIDEFOCUS == 0
        }
    }

    fn draw_button(&self, id: usize, message: u32, wparam: usize) {
        let look = LOOKS.iter().find(|(button, _)| *button as usize == id);
        let look = look.map_or(Look::Quiet, |(_, look)| *look);
        let button = self.controls[id];
        let painter = &self.painter;
        let palette = painter.palette();
        let high_contrast = self.settings.get().high_contrast;
        let px = |value| scale(value, painter.dpi());
        let visual = self.visuals[id].get();
        let (hover, press) = (visual.hover.value(), visual.press.value());
        let enabled = unsafe { IsWindowEnabled(button) } != 0;
        let saved_open = id == Id::RecallLinks as usize && self.saved_panel_open();
        let checked = saved_open
            || look == Look::Tab
                && unsafe { SendMessageW(button, BM_GETCHECK, 0, 0) } as u32 == BST_CHECKED;
        let focused = self.focused(button);
        let rect = self.child_rect(button);
        let text = get_text(button);
        let primary = matches!(look, Look::Primary | Look::Play);

        let (fill, ink) = if primary && enabled {
            let fill = palette.accent.mix(palette.accent_hover, hover);
            (fill, palette.on_accent)
        } else if primary {
            (palette.disabled_fill, palette.disabled)
        } else {
            let rest = match look {
                _ if checked => palette.selected,
                Look::Quiet => palette.quiet,
                Look::Footer => palette.footer,
                _ => palette.hover.faded(0.0),
            };
            let under_pointer = if checked { rest } else { palette.hover };
            let ink = match look {
                _ if !enabled => palette.disabled,
                _ if checked => palette.on_selected,
                Look::Discord if !high_contrast => palette.accent,
                Look::Heart if visual.on => palette.accent,
                Look::Heart | Look::Icon(_) | Look::Small(_) | Look::Tab | Look::Footer => {
                    palette.text_secondary
                }
                _ => palette.text,
            };
            let lit = match look {
                _ if !enabled || checked => ink,
                // The system highlight behind it has a text colour of its own.
                _ if high_contrast => palette.on_accent,
                Look::Discord => palette.accent_hover,
                Look::Heart if visual.on => ink,
                _ => palette.text,
            };
            (
                rest.mix(under_pointer, hover).mix(palette.selected, press),
                ink.mix(lit, hover.max(press)),
            )
        };

        let round = look == Look::Play;
        let mut body = rect;
        if round {
            let size = px(PLAY_SIZE);
            body.left = (rect.left + rect.right - size) / 2;
            body.top = (rect.top + rect.bottom - size) / 2;
            body.right = body.left + size;
            body.bottom = body.top + size;
        }
        // The ring keeps its distance from a filled shape, which shrinks where there is no room.
        let around = px(RING) + px(RING_OFFSET);
        let ring = if round { inset(body, -around) } else { body };
        if focused && primary && !round {
            body = inset(body, around);
        }
        if primary {
            let shrink = |length: i32| (length as f32 * 0.015 * press).round() as i32;
            let x = shrink(body.right - body.left);
            let y = shrink(body.bottom - body.top);
            body.left += x;
            body.right -= x;
            body.top += y;
            body.bottom -= y;
        }
        let radius = |rect: RECT| match look {
            Look::Tab => px(9) as f32,
            Look::Small(_) => px(8) as f32,
            Look::Footer => px(theme::RADIUS_CONTROL) as f32,
            _ => (rect.bottom - rect.top).min(rect.right - rect.left) as f32 / 2.0,
        };
        let icon = match look {
            Look::Play if visual.on => Some((Icon::Pause, 20)),
            Look::Play => Some((Icon::Play, 20)),
            Look::Transport(icon) => Some((icon, 20)),
            Look::Icon(icon) => Some((icon, 16)),
            Look::Small(icon) => Some((icon, 14)),
            Look::Heart => {
                let pop = 1.0 + 0.2 * (visual.once.value() * std::f32::consts::PI).sin();
                let icon = if visual.on {
                    Icon::HeartFilled
                } else {
                    Icon::Heart
                };
                Some((icon, (18.0 * pop).round() as i32))
            }
            _ => None,
        };

        self.paint_control(id, message, wparam, rect, || {
            if look == Look::Heart && !enabled {
                return;
            }
            if round && enabled && !high_contrast {
                // Layers that add up to the glow colour at the edge of the circle.
                let layers = px(GLOW);
                let alpha = 1.0 - (1.0 - theme::ACCENT_GLOW.alpha).powf(1.0 / layers as f32);
                let glow = theme::ACCENT.faded(alpha);
                for distance in 1..=layers {
                    let halo = inset(body, -distance);
                    painter.fill(halo, radius(halo), glow);
                }
            }
            if look != Look::Discord || high_contrast {
                painter.fill(body, radius(body), fill);
            }
            if high_contrast {
                let edge = if enabled {
                    palette.text
                } else {
                    palette.disabled
                };
                painter.ring(body, radius(body), px(1) as f32, edge);
            }
            match icon {
                _ if round && self.loading.get() => {
                    self.draw_spinner(inset(body, px(4)), px(2) as f32, ink, ink);
                    painter.text(
                        &format!("{}%", self.loading_percent.get()),
                        body,
                        Type::Button,
                        ink,
                    );
                }
                _ if look == Look::Discord => {
                    painter.discord(body, 21, ink);
                    if visual.on {
                        let dot = RECT {
                            left: body.right - px(11),
                            top: body.bottom - px(11),
                            right: body.right,
                            bottom: body.bottom,
                        };
                        painter.fill(dot, px(6) as f32, palette.accent);
                        painter.icon(Icon::Check, dot, 9, palette.on_accent);
                    }
                }
                Some((icon, size)) => painter.icon(icon, body, size, ink),
                None if look == Look::Footer => {
                    let (name, action) = text.split_once(": ").unwrap_or((&text, ""));
                    let middle = (rect.top + rect.bottom) / 2;
                    let dot = RECT {
                        left: rect.left + px(10),
                        top: middle - px(3),
                        right: rect.left + px(16),
                        bottom: middle + px(3),
                    };
                    let inside = RECT {
                        left: rect.left + px(24),
                        right: rect.right - px(10),
                        ..rect
                    };
                    if self.unavailable_count.get() > 0 {
                        painter.fill(dot, px(3) as f32, palette.danger);
                    }
                    painter.text(name, inside, Type::Label, ink);
                    painter.text(action, inside, Type::Meta, ink);
                }
                None => {
                    let style = if primary { Type::Primary } else { Type::Button };
                    painter.text(&text, rect, style, ink);
                }
            }
            if focused {
                painter.ring(ring, radius(ring), px(RING) as f32, palette.focus);
            }
        });
    }

    fn draw_slider(&self, id: usize, message: u32, wparam: usize) {
        let slider = self.controls[id];
        let painter = &self.painter;
        let palette = painter.palette();
        let px = |value| scale(value, painter.dpi());
        let rect = self.child_rect(slider);
        let mut track = track(slider, painter.dpi());
        track.left += rect.left;
        track.right += rect.left;
        track.top += rect.top;
        track.bottom += rect.top;
        let focused = self.focused(slider);
        // The thumb of the progress line shows only while someone may use it.
        let shown = if id == Id::Volume as usize || self.scrubbing.get() || focused {
            1.0
        } else {
            self.visuals[id].get().hover.value()
        };
        let enabled = unsafe { IsWindowEnabled(slider) } != 0;
        let high_contrast = self.settings.get().high_contrast;
        let shade = |color: Color| match (enabled, high_contrast) {
            (true, _) => color,
            (false, true) => palette.disabled,
            (false, false) => color.faded(0.4),
        };
        let x = rect.left + self.thumb_x(slider);
        let y = (track.top + track.bottom) / 2;
        let half = px(THUMB) / 2;
        let thumb = RECT {
            left: x - half,
            top: y - half,
            right: x + half,
            bottom: y + half,
        };
        self.paint_control(id, message, wparam, rect, || {
            let radius = (track.bottom - track.top) as f32 / 2.0;
            painter.fill(track, radius, shade(palette.track));
            painter.fill(RECT { right: x, ..track }, radius, shade(palette.accent));
            painter.fill(thumb, half as f32, shade(palette.text).faded(shown));
            if focused {
                let around = px(RING) + px(RING_OFFSET);
                let radius = (half + around) as f32;
                painter.ring(
                    inset(thumb, -around),
                    radius,
                    px(RING) as f32,
                    palette.focus,
                );
            }
        });
    }

    fn draw_toast(&self, message: u32, wparam: usize) {
        let painter = &self.painter;
        let palette = painter.palette();
        let px = |value| scale(value, painter.dpi());
        let rect = self.child_rect(self[Id::Status]);
        let toast = self.toast.borrow();
        let (left, right) = toast.sides();
        let text = RECT {
            left: rect.left + px(left),
            right: rect.right - px(right),
            ..rect
        };
        let middle = (rect.top + rect.bottom) / 2;
        let dot = RECT {
            left: rect.left + px(14),
            top: middle - px(3),
            right: rect.left + px(20),
            bottom: middle + px(3),
        };
        self.paint_control(Id::Status as usize, message, wparam, rect, || {
            let radius = px(TOAST_RADIUS) as f32;
            painter.ring(rect, radius, px(1) as f32, palette.bar_highlight);
            if toast.error {
                painter.fill(dot, px(3) as f32, palette.danger);
            }
            painter.text(&toast.text, text, Type::Status, palette.text);
        });
    }
}

fn inset(rect: RECT, by: i32) -> RECT {
    RECT {
        left: rect.left + by,
        top: rect.top + by,
        right: rect.right - by,
        bottom: rect.bottom - by,
    }
}

unsafe extern "system" fn button_proc(
    button: HWND,
    message: u32,
    wparam: usize,
    lparam: isize,
    id: usize,
    state: usize,
) -> isize {
    let state = unsafe { &*(state as *const WindowState) };
    match message {
        WM_PAINT | WM_PRINTCLIENT => {
            state.draw_button(id, message, wparam);
            return 0;
        }
        WM_ERASEBKGND => return 1,
        WM_TIMER if wparam == lists::SPIN_TIMER => {
            unsafe { InvalidateRect(button, null(), 0) };
            return 0;
        }
        WM_TIMER if wparam == MOTION_TIMER => {
            state.tick(id);
            return 0;
        }
        WM_MOUSEMOVE => state.hover(id, true),
        WM_MOUSELEAVE => state.hover(id, false),
        WM_LBUTTONDOWN => unsafe {
            SendMessageW(
                state.window,
                WM_CHANGEUISTATE,
                (UISF_HIDEFOCUS << 16 | UIS_SET) as usize,
                0,
            );
        },
        WM_ENABLE if wparam == 0 => state.hover(id, false),
        WM_NCDESTROY => unsafe {
            RemoveWindowSubclass(button, Some(button_proc), id);
        },
        _ => {}
    }
    let result = unsafe {
        if matches!(message, WM_SETTEXT | WM_ENABLE) {
            // BUTTON would paint the change itself, outside WM_PAINT.
            DefWindowProcW(button, message, wparam, lparam)
        } else {
            DefSubclassProc(button, message, wparam, lparam)
        }
    };
    match message {
        BM_SETSTATE => {
            let to = f32::from(u8::from(wparam != 0));
            state.animate(id, |visual| &mut visual.press, to, PRESS);
        }
        WM_SETTEXT | WM_ENABLE | WM_SETFOCUS | WM_KILLFOCUS | WM_UPDATEUISTATE | BM_SETCHECK => {
            unsafe { InvalidateRect(button, null(), 0) };
        }
        _ => {}
    }
    result
}

/// Paints a trackbar and defines its track. `volume_proc` and `progress_proc` handle the pointer.
unsafe extern "system" fn slider_proc(
    slider: HWND,
    message: u32,
    wparam: usize,
    lparam: isize,
    id: usize,
    state: usize,
) -> isize {
    let state = unsafe { &*(state as *const WindowState) };
    match message {
        WM_PAINT | WM_PRINTCLIENT => {
            if message == WM_PAINT {
                // The trackbar marks only the area of its own, differently sized thumb.
                unsafe { InvalidateRect(slider, null(), 0) };
            }
            state.draw_slider(id, message, wparam);
            return 0;
        }
        WM_ERASEBKGND => return 1,
        TBM_GETCHANNELRECT if lparam != 0 => {
            unsafe { *(lparam as *mut RECT) = track(slider, state.painter.dpi()) };
            return 0;
        }
        WM_TIMER if wparam == MOTION_TIMER => {
            state.tick(id);
            return 0;
        }
        WM_MOUSEMOVE => state.hover(id, true),
        WM_MOUSELEAVE => state.hover(id, false),
        WM_ENABLE if wparam == 0 => state.hover(id, false),
        WM_NCDESTROY => unsafe {
            RemoveWindowSubclass(slider, Some(slider_proc), id);
        },
        _ => {}
    }
    let result = unsafe { DefSubclassProc(slider, message, wparam, lparam) };
    if matches!(
        message,
        WM_ENABLE
            | WM_SETFOCUS
            | WM_KILLFOCUS
            | WM_UPDATEUISTATE
            | WM_LBUTTONDOWN
            | WM_LBUTTONUP
            | WM_CAPTURECHANGED
    ) {
        unsafe { InvalidateRect(slider, null(), 0) };
    }
    result
}

/// A STATIC control that holds the Retry playback and Dismiss buttons.
unsafe extern "system" fn toast_proc(
    toast: HWND,
    message: u32,
    wparam: usize,
    lparam: isize,
    id: usize,
    state: usize,
) -> isize {
    let state = unsafe { &*(state as *const WindowState) };
    match message {
        WM_PAINT | WM_PRINTCLIENT => state.draw_toast(message, wparam),
        WM_ERASEBKGND => return 1,
        // STATIC lets clicks through to whatever is below.
        WM_NCHITTEST => return HTCLIENT as isize,
        WM_COMMAND => return unsafe { SendMessageW(state.window, message, wparam, lparam) },
        WM_TIMER if wparam == MOTION_TIMER => state.tick(id),
        WM_TIMER if wparam == EXPIRE_TIMER => {
            unsafe { KillTimer(toast, EXPIRE_TIMER) };
            (state.send)(state.dismiss_status());
        }
        // STATIC would paint the new text itself, outside WM_PAINT.
        WM_SETTEXT => return unsafe { DefWindowProcW(toast, message, wparam, lparam) },
        _ => {
            if message == WM_NCDESTROY {
                unsafe { RemoveWindowSubclass(toast, Some(toast_proc), id) };
            }
            return unsafe { DefSubclassProc(toast, message, wparam, lparam) };
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::{
        paint::tests::Bitmap,
        tests::{press as click, resize, visible, with_recording_review},
        theme::Settings,
        Ui, ViewState, TABS,
    };
    use std::{cell::RefCell, rc::Rc};
    use windows_sys::Win32::{
        Graphics::Gdi::{
            BitBlt, GetDC, GetSysColor, GetUpdateRect, ReleaseDC, UpdateWindow, SRCCOPY,
        },
        Graphics::Gdi::{COLOR_HIGHLIGHT, COLOR_WINDOW},
        UI::Controls::{TBM_SETPOS, TBM_SETRANGEMAX},
        UI::Input::KeyboardAndMouse::{
            EnableWindow, SetFocus, VK_ESCAPE, VK_RETURN, VK_RIGHT, VK_SPACE, VK_TAB,
        },
    };

    const FOCUS: u32 = 0xff67e8f9;
    const ACCENT: u32 = 0xff22d3ee;
    const TEXT: u32 = 0xffe6fbff;

    fn open() -> (Ui, Rc<RefCell<Vec<UiAction>>>) {
        let sent = Rc::new(RefCell::new(Vec::new()));
        let log = Rc::clone(&sent);
        let ui = Ui::open(move |action| log.borrow_mut().push(action)).unwrap();
        settings(&ui, false, false);
        (ui, sent)
    }

    fn settings(ui: &Ui, high_contrast: bool, animations: bool) {
        ui.state.apply_settings(Settings {
            transparency: false,
            high_contrast,
            animations,
        });
    }

    /// Everything enabled, with a toast that can retry or be dismissed.
    fn model(can_retry_playback: bool) -> ViewState {
        ViewState {
            status: "Offline".into(),
            status_error: true,
            can_retry_playback,
            can_shuffle: true,
            can_resume: true,
            can_replay: true,
            can_next: true,
            can_back: true,
            can_play_pause: true,
            can_favourite: true,
            can_open_youtube: true,
            duration_ms: Some(200_000),
            seek_generation: Some(1),
            ..ViewState::default()
        }
    }

    fn picture(ui: &Ui, id: Id) -> (Bitmap, i32, i32) {
        let mut client: RECT = unsafe { std::mem::zeroed() };
        unsafe { GetClientRect(ui.state[id], &mut client) };
        let bitmap = Bitmap::new(client.right, client.bottom);
        unsafe { SendMessageW(ui.state[id], WM_PRINTCLIENT, bitmap.hdc as usize, 0) };
        (bitmap, client.right, client.bottom)
    }

    fn pixels(ui: &Ui, id: Id) -> Vec<u32> {
        let (bitmap, width, height) = picture(ui, id);
        (0..height)
            .flat_map(|y| (0..width).map(move |x| (x, y)))
            .map(|(x, y)| bitmap.pixel(x, y))
            .collect()
    }

    fn count(pixels: &[u32], color: u32) -> usize {
        pixels.iter().filter(|pixel| **pixel == color).count()
    }

    fn key(ui: &Ui, key: u16) {
        let mut message: windows::Win32::UI::WindowsAndMessaging::MSG = Default::default();
        message.hwnd.0 = unsafe { GetFocus() };
        if message.hwnd.0.is_null() {
            message.hwnd.0 = ui.state.window;
        }
        message.message = WM_KEYDOWN;
        message.wParam.0 = key as usize;
        assert!(crate::ui::navigate(&message));
    }

    fn timer(ui: &Ui, id: Id, timer: usize) -> bool {
        unsafe { KillTimer(ui.state[id], timer) != 0 }
    }

    #[test]
    fn tab_order_reaches_every_control() {
        let (mut ui, _) = open();
        let mut check = |width, tab: Id, centre: &[Id]| {
            resize(&ui, width, 700, 96);
            click(&ui, tab);
            for (retry, toast_button) in [(true, Id::RetryPlayback), (false, Id::DismissStatus)] {
                ui.render(&model(retry));
                let window = ui.state.window;
                let mut reached = Vec::new();
                let mut control = null_mut();
                loop {
                    control = unsafe { GetNextDlgTabItem(window, control, 0) };
                    if control.is_null() || reached.contains(&control) || reached.len() > 60 {
                        break;
                    }
                    reached.push(control);
                }
                let library = [
                    // Before the library, which is also after the bar.
                    toast_button,
                    Id::Input,
                    Id::Import,
                    Id::RecallLinks,
                    Id::Playlists,
                    Id::PlayInOrder,
                    Id::Shuffle,
                    Id::Resume,
                    // The arrow keys go on to the other tabs.
                    tab,
                    Id::Discord,
                ];
                let bar = [
                    Id::Back,
                    Id::PlayPause,
                    Id::Next,
                    Id::Favourite,
                    Id::OpenYouTube,
                    Id::Volume,
                    Id::Progress,
                ];
                let expected = library.iter().chain(centre).chain(&bar);
                let ids: Vec<_> = reached
                    .iter()
                    .map(|control| unsafe { GetDlgCtrlID(*control) })
                    .collect();
                assert_eq!(ids, expected.map(|id| *id as i32).collect::<Vec<_>>());
            }
        };
        let queue = [Id::SearchQueue, Id::Queue, Id::ToggleUnavailable];
        let tracks = [Id::TracksSearch, Id::Tracks];
        check(1080, Id::TracksTab, &[&tracks[..], &queue].concat());
        check(1080, Id::OpeningTab, &[&[Id::Opening][..], &queue].concat());
        check(900, Id::TracksTab, &tracks);
        check(900, Id::OpeningTab, &[Id::Opening]);
        check(900, Id::QueueTab, &queue);
    }

    #[test]
    fn tab_key_goes_round_past_a_visible_toast() {
        let (mut ui, _) = open();
        ui.render(&model(true));
        unsafe { SetFocus(ui.state[Id::Progress]) };
        for id in [Id::RetryPlayback, Id::Input, Id::Import] {
            key(&ui, VK_TAB);
            assert_eq!(unsafe { GetDlgCtrlID(GetFocus()) }, id as i32);
        }
    }

    #[test]
    fn buttons_have_names_and_send_their_action_once() {
        let (mut ui, sent) = open();
        ui.render(&model(true));
        let play = ui.state.child_rect(ui.state[Id::PlayInOrder]);
        let shuffle = ui.state.child_rect(ui.state[Id::Shuffle]);
        assert_eq!(play.top, shuffle.top);
        assert!(play.right < shuffle.left);
        for (id, name, action) in [
            (Id::Import, "Import", UiAction::Import("".into())),
            (Id::RecallLinks, "Saved links", UiAction::RecallLinks),
            (Id::PlayInOrder, "Play", UiAction::PlayInOrder),
            (Id::Shuffle, "Shuffle", UiAction::Shuffle),
            (Id::Resume, "Resume last session", UiAction::Resume),
            (Id::Back, "Back", UiAction::Back),
            (Id::PlayPause, "Play", UiAction::PlayPause),
            (Id::Next, "Next", UiAction::Next),
            (
                Id::Favourite,
                "Add to favourites",
                UiAction::ToggleFavourite,
            ),
            (
                Id::Discord,
                "Sign in to Discord and share music",
                UiAction::ToggleDiscord,
            ),
            (Id::OpenYouTube, "Open on YouTube", UiAction::OpenOnYouTube),
            (Id::RetryPlayback, "Retry playback", UiAction::RetryPlayback),
        ] {
            assert_eq!(get_text(ui.state[id]), name);
            click(&ui, id);
            assert_eq!(sent.take(), [action.clone()]);
            unsafe {
                SendMessageW(ui.state[id], WM_KEYDOWN, VK_SPACE as usize, 0);
                SendMessageW(ui.state[id], WM_KEYUP, VK_SPACE as usize, 0);
            }
            assert_eq!(sent.take(), [action]);
        }
        ui.render(&ViewState {
            favourite: true,
            play_requested: true,
            ..model(false)
        });
        assert_eq!(get_text(ui.state[Id::Favourite]), "Remove from favourites");
        assert_eq!(get_text(ui.state[Id::PlayPause]), "Pause");
        assert_eq!(get_text(ui.state[Id::DismissStatus]), "Dismiss");
        click(&ui, Id::DismissStatus);
        assert_eq!(sent.take(), [UiAction::DismissStatus("Offline".into())]);
    }

    #[test]
    fn saved_links_show_the_open_state_without_a_focus_border() {
        let (ui, _) = open();
        unsafe { SetFocus(ui.state[Id::Input]) };
        let closed = pixels(&ui, Id::RecallLinks);
        assert_eq!(count(&closed, FOCUS), 0);
        ui.show_saved_links(vec![crate::store::SavedPlaylist {
            id: crate::catalog::PlaylistId::YouTube("PLsaved".into()),
            details: None,
        }]);
        assert_eq!(unsafe { GetFocus() }, ui.state[Id::SavedPlaylists]);
        let opened = pixels(&ui, Id::RecallLinks);
        assert_ne!(closed, opened);
        let (bitmap, width, height) = picture(&ui, Id::RecallLinks);
        assert_ne!(bitmap.pixel(1, height / 2), FOCUS);
        assert_ne!(bitmap.pixel(width - 2, height / 2), FOCUS);
    }

    #[test]
    fn mouse_click_hides_the_keyboard_focus_border() {
        let (mut ui, sent) = open();
        ui.render(&ViewState::default());
        let button = ui.state[Id::Import];
        unsafe {
            SetFocus(button);
            SendMessageW(
                ui.state.window,
                WM_CHANGEUISTATE,
                (UISF_HIDEFOCUS << 16 | UIS_CLEAR) as usize,
                0,
            );
        }
        assert!(ui.state.focused(button));
        let point = 12 << 16 | 24;
        unsafe {
            SendMessageW(button, WM_LBUTTONDOWN, 1, point);
            SendMessageW(button, WM_LBUTTONUP, 0, point);
        }
        assert_eq!(sent.take(), [UiAction::Import(String::new())]);
        assert_eq!(unsafe { GetFocus() }, button);
        assert_eq!(count(&pixels(&ui, Id::Import), FOCUS), 0);
    }

    #[test]
    fn resume_uses_a_bright_fill_only_when_available() {
        let (mut ui, _) = open();
        ui.render(&ViewState::default());
        assert_eq!(count(&pixels(&ui, Id::Resume), ACCENT), 0);
        ui.render(&ViewState {
            can_resume: true,
            ..ViewState::default()
        });
        assert!(count(&pixels(&ui, Id::Resume), ACCENT) > 100);
    }

    #[test]
    fn reopening_loading_transport_restores_pause_action_and_animation_policy() {
        let pending = ViewState {
            loading: true,
            loading_percent: 75,
            play_requested: true,
            ..model(false)
        };
        for _ in 0..2 {
            let (mut ui, sent) = open();
            ui.render(&pending);
            let button = ui.state[Id::PlayPause];
            assert_eq!(get_text(button), "Loading 75%, Pause");
            assert!(!timer(&ui, Id::PlayPause, lists::SPIN_TIMER));
            settings(&ui, false, true);
            assert!(timer(&ui, Id::PlayPause, lists::SPIN_TIMER));
            click(&ui, Id::PlayPause);
            assert_eq!(sent.take(), [UiAction::PlayPause]);
            settings(&ui, false, true);
            ui.render(&model(true));
            assert_eq!(get_text(button), "Play");
            assert!(!timer(&ui, Id::PlayPause, lists::SPIN_TIMER));
            ui.render(&pending);
        }
    }

    #[test]
    fn slider_draws_its_thumb_where_the_pointer_is() {
        let (mut ui, sent) = open();
        for dpi in [96, 144] {
            ui.state.painter.set_dpi(dpi).unwrap();
            ui.state.layout();
            ui.render(&model(false));
            for id in [Id::Volume, Id::Progress] {
                let slider = ui.state[id];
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
                for x in [0, 1, width / 3, width / 2, width - 1, width] {
                    let x = channel.left + x;
                    let pointer = |message| unsafe {
                        SendMessageW(slider, message, 0, (10 << 16 | x) as isize)
                    };
                    pointer(WM_LBUTTONDOWN);
                    pointer(WM_MOUSEMOVE);
                    let (bitmap, _, _) = picture(&ui, id);
                    // Above the track there is only the thumb.
                    let y = channel.top - scale(2, dpi);
                    let drawn: Vec<_> = (0..channel.right + channel.left)
                        .filter(|x| bitmap.pixel(*x, y) == TEXT)
                        .collect();
                    let middle = (drawn[0] + drawn[drawn.len() - 1] + 1) as f32 / 2.0;
                    // A percent of the volume can be wider than a pixel.
                    let step = (width as f32 / 100.0 / 2.0).max(0.5) + 0.5;
                    assert!((middle - x as f32).abs() <= step, "{middle} for {x}");
                    pointer(WM_LBUTTONUP);
                    assert!(!ui.state.dragging.get() && !ui.state.scrubbing.get());
                }
            }
        }
        assert!(!sent.borrow().is_empty());
    }

    #[test]
    fn progress_shows_its_thumb_only_in_use() {
        let (mut ui, _) = open();
        ui.render(&ViewState {
            position_ms: 100_000,
            volume: 50,
            ..model(false)
        });
        let thumb = |id| count(&pixels(&ui, id), TEXT) > 60;
        let hide = |action| unsafe {
            let hide = (UISF_HIDEFOCUS << 16 | action) as usize;
            SendMessageW(ui.state.window, WM_CHANGEUISTATE, hide, 0);
        };
        let progress = ui.state[Id::Progress];
        hide(UIS_SET);
        assert!(thumb(Id::Volume) && !thumb(Id::Progress));
        unsafe {
            SendMessageW(progress, WM_MOUSEMOVE, 0, 0);
            assert!(thumb(Id::Progress));
            SendMessageW(progress, WM_MOUSELEAVE, 0, 0);
            assert!(!thumb(Id::Progress));
            SetFocus(progress);
        }
        assert!(!thumb(Id::Progress), "a click gives the focus too");
        hide(UIS_CLEAR);
        assert!(thumb(Id::Progress));
    }

    #[test]
    fn unavailable_toggle_marks_removed_tracks() {
        let (mut ui, _) = open();
        let mut danger = |count_of: usize| {
            ui.render(&ViewState {
                unavailable: crate::ui::Rows::new(count_of, |_| String::new()),
                ..model(false)
            });
            count(&pixels(&ui, Id::ToggleUnavailable), 0xffff6b81)
        };
        assert_eq!(danger(0), 0);
        assert!(danger(3) > 10);
    }

    #[test]
    fn volume_follows_the_pointer_until_release() {
        let (mut ui, sent) = open();
        ui.render(&ViewState {
            volume: 50,
            ..model(false)
        });
        let slider = ui.state[Id::Volume];
        let at = |percent: i32| {
            let track = track(slider, ui.state.painter.dpi());
            (track.left + (track.right - track.left) * percent / 100) as isize
        };
        unsafe {
            SendMessageW(slider, WM_LBUTTONDOWN, 1, at(20));
            SendMessageW(slider, WM_MOUSEMOVE, 1, at(70));
            SendMessageW(slider, WM_MOUSEMOVE, 1, at(70));
            // Far outside, where only a captured pointer is reported.
            SendMessageW(slider, WM_MOUSEMOVE, 1, -300i16 as u16 as isize);
            SendMessageW(slider, WM_LBUTTONUP, 0, at(0));
            SendMessageW(slider, WM_MOUSEMOVE, 0, at(90));
        }
        assert_eq!(sent.take(), [20, 70, 0].map(UiAction::SetVolume));
    }

    #[test]
    fn every_custom_control_shows_keyboard_focus() {
        let (mut ui, _) = open();
        let window = ui.state.window;
        resize(&ui, 900, 610, 96);
        let mut seen = std::collections::BTreeSet::new();
        for (retry, can_resume, tab, review) in [
            (true, true, Id::TracksTab, false),
            (false, false, Id::QueueTab, false),
            (false, false, Id::QueueTab, true),
        ] {
            ui.render(&with_recording_review(ViewState {
                can_resume,
                ..model(retry)
            }));
            click(&ui, tab);
            if review {
                click(&ui, Id::ToggleRecordings);
            }
            let ids = LOOKS.map(|(id, _)| id);
            for id in ids.into_iter().chain([Id::Volume, Id::Progress]) {
                let control = ui.state[id];
                // The focus selects a tab.
                if !visible(&ui, id) || TABS.contains(&id) && id != tab {
                    continue;
                }
                seen.insert(id as u16);
                unsafe {
                    SetFocus(control);
                    assert_eq!(GetFocus(), control);
                    let hide = (UISF_HIDEFOCUS << 16) as usize;
                    SendMessageW(window, WM_CHANGEUISTATE, hide | UIS_SET as usize, 0);
                    let hidden = count(&pixels(&ui, id), FOCUS);
                    SendMessageW(window, WM_CHANGEUISTATE, hide | UIS_CLEAR as usize, 0);
                    let shown = count(&pixels(&ui, id), FOCUS);
                    assert!(shown > hidden + 20, "{} {hidden} {shown}", id as u16);
                }
            }
        }
        assert_eq!(
            seen.len(),
            LOOKS.len() + 2 - 1,
            "all but one tab of the same look"
        );
    }

    #[test]
    fn keyboard_opens_recording_review_and_returns_to_the_queue() {
        let (mut ui, _) = open();
        let activate = || unsafe {
            let button = GetFocus();
            SendMessageW(button, WM_KEYDOWN, VK_SPACE as usize, 0);
            SendMessageW(button, WM_KEYUP, VK_SPACE as usize, 0);
        };
        for (width, tab) in [(900, Id::QueueTab), (1080, Id::TracksTab)] {
            resize(&ui, width, 610, 96);
            ui.render(&with_recording_review(model(true)));
            click(&ui, tab);
            unsafe { SetFocus(ui.state[Id::ToggleUnavailable]) };
            key(&ui, VK_TAB);
            assert_eq!(unsafe { GetFocus() }, ui.state[Id::ToggleRecordings]);
            activate();
            assert!(visible(&ui, Id::Recordings));
            assert_eq!(unsafe { GetFocus() }, ui.state[Id::Recordings]);
            for id in [
                Id::Suggestions,
                Id::Video,
                Id::ConfirmRecording,
                Id::ToggleRecordings,
            ] {
                key(&ui, VK_TAB);
                assert_eq!(unsafe { GetFocus() }, ui.state[id]);
            }
            activate();
            assert_eq!(unsafe { GetFocus() }, ui.state[Id::Queue]);
        }
    }

    #[test]
    fn tab_key_turns_the_focus_ring_on() {
        let (mut ui, _) = open();
        ui.render(&model(true));
        unsafe {
            SetFocus(ui.state.window);
            let hide = (UISF_HIDEFOCUS << 16 | UIS_SET) as usize;
            SendMessageW(ui.state.window, WM_CHANGEUISTATE, hide, 0);
        }
        key(&ui, VK_TAB);
        assert_eq!(unsafe { GetFocus() }, ui.state[Id::RetryPlayback]);
        assert!(ui.state.focused(ui.state[Id::RetryPlayback]));
    }

    /// Runs the commands that the dialog keys posted.
    fn run_commands(ui: &Ui) {
        unsafe {
            let mut message = std::mem::zeroed();
            let window = ui.state.window;
            while PeekMessageW(&mut message, window, WM_COMMAND, WM_COMMAND, PM_REMOVE) != 0 {
                DispatchMessageW(&message);
            }
        }
    }

    #[test]
    fn tab_from_the_links_shows_the_focus_and_enter_imports() {
        let (mut ui, sent) = open();
        ui.render(&ViewState::default());
        unsafe {
            SetFocus(ui.state[Id::Input]);
            let hide = (UISF_HIDEFOCUS << 16 | UIS_SET) as usize;
            SendMessageW(ui.state.window, WM_CHANGEUISTATE, hide, 0);
        }
        key(&ui, VK_TAB);
        assert_eq!(unsafe { GetFocus() }, ui.state[Id::Import]);
        assert!(ui.state.focused(ui.state[Id::Import]));
        key(&ui, VK_RETURN);
        run_commands(&ui);
        assert_eq!(sent.take(), [UiAction::Import(String::new())]);
    }

    #[test]
    fn progress_that_cannot_seek_any_more_gives_the_focus_away() {
        let (mut ui, _) = open();
        ui.render(&model(false));
        unsafe { SetFocus(ui.state[Id::Progress]) };
        ui.set_progress(0, None, None);
        assert_eq!(unsafe { GetFocus() }, ui.state.window);
    }

    #[test]
    fn toast_grows_until_its_text_fits() {
        let (mut ui, _) = open();
        resize(&ui, 1080, 700, 96);
        let long = "Could not save playback: database or disk is full. Choose Retry to save, or \
                    Exit again to keep the last successful checkpoint.";
        let mut place = |status: &str| {
            ui.render(&ViewState {
                status: status.into(),
                ..model(true)
            });
            ui.state.child_rect(ui.state[Id::Status])
        };
        let short = place("Offline");
        assert_eq!(short.bottom - short.top, 44);
        let tall = place(long);
        assert_eq!((tall.left, tall.right), (short.left, short.right));
        assert_eq!(tall.bottom, short.bottom, "it grows upwards");
        // A line of this size is 16 high.
        assert!(
            tall.bottom - tall.top >= 3 * 16 + 12,
            "{}",
            tall.bottom - tall.top
        );
        assert_eq!(place("Offline").top, short.top);
    }

    #[test]
    fn escape_and_enter_in_a_field_start_nothing() {
        let (ui, sent) = open();
        for id in [Id::TracksSearch, Id::Input] {
            unsafe { SetFocus(ui.state[id]) };
            key(&ui, VK_ESCAPE);
            key(&ui, VK_RETURN);
            run_commands(&ui);
            assert_eq!(sent.take(), []);
        }
    }

    #[test]
    fn heart_is_filled_outlined_or_hidden() {
        let (mut ui, _) = open();
        let mut heart = |favourite, can_favourite| {
            ui.render(&ViewState {
                favourite,
                can_favourite,
                ..model(false)
            });
            pixels(&ui, Id::Favourite)
        };
        let on = heart(true, true);
        assert!(count(&on, ACCENT) > 40);
        let off = heart(false, true);
        assert_eq!(count(&off, ACCENT), 0);
        let none = heart(false, false);
        assert!(none.iter().all(|pixel| *pixel == none[0]));
        assert!(off != none);
    }

    #[test]
    fn play_is_a_glowing_circle() {
        let (mut ui, _) = open();
        ui.render(&model(false));
        let px = |value| scale(value, ui.state.painter.dpi());
        let size = px(PLAY_SIZE + 2 * GLOW);
        let place = ui.state.child_rect(ui.state[Id::PlayPause]);
        assert_eq!(
            (place.right - place.left, place.bottom - place.top),
            (size, size)
        );
        let glow = || {
            let (bitmap, _, _) = picture(&ui, Id::PlayPause);
            assert_eq!(bitmap.pixel(px(GLOW + 6), size / 2), ACCENT);
            let blue = |x| bitmap.pixel(x, size / 2) & 0xff;
            (blue(0), blue(px(GLOW / 2)), blue(px(GLOW) - 2))
        };
        let (outer, middle, inner) = glow();
        assert!(outer < middle && middle < inner && inner < 0xee);
    }

    #[test]
    fn information_expires_and_errors_wait_for_the_user() {
        let (mut ui, sent) = open();
        assert!(!visible(&ui, Id::Status));
        let information = ViewState {
            status: "Queue finished".into(),
            ..ViewState::default()
        };
        ui.render(&information);
        assert!(visible(&ui, Id::Status));
        assert!(!visible(&ui, Id::DismissStatus) && !visible(&ui, Id::RetryPlayback));
        assert_eq!(get_text(ui.state[Id::Status]), "Queue finished");
        unsafe { SendMessageW(ui.state[Id::Status], WM_TIMER, EXPIRE_TIMER, 0) };
        assert_eq!(
            sent.take(),
            [UiAction::DismissStatus("Queue finished".into())]
        );
        assert!(!timer(&ui, Id::Status, EXPIRE_TIMER), "it runs once");
        // An unrelated render does not start it again.
        ui.render(&information);
        assert!(!timer(&ui, Id::Status, EXPIRE_TIMER));
        ui.render(&ViewState::default());
        assert!(!visible(&ui, Id::Status));
        ui.render(&information);
        assert!(visible(&ui, Id::Status));

        ui.render(&model(false));
        assert!(!timer(&ui, Id::Status, EXPIRE_TIMER));
        assert!(visible(&ui, Id::DismissStatus) && !visible(&ui, Id::RetryPlayback));
        assert!(count(&pixels(&ui, Id::Status), 0xffff6b81) > 10);

        ui.render(&model(true));
        assert!(!visible(&ui, Id::DismissStatus) && visible(&ui, Id::RetryPlayback));
        unsafe { UpdateWindow(ui.state[Id::Status]) };
        let mut area = ui.state.toast_area.get();
        area.right -= 100;
        ui.state.place_toast(area);
        let mut stale: RECT = unsafe { std::mem::zeroed() };
        unsafe { GetUpdateRect(ui.state[Id::Status], &mut stale, 0) };
        assert_eq!((stale.left, stale.right), (0, area.right - area.left));
        // The keyboard focus does not stay in the hidden toast.
        unsafe { SetFocus(ui.state[Id::RetryPlayback]) };
        ui.render(&ViewState::default());
        assert!(!visible(&ui, Id::Status));
        assert_eq!(unsafe { GetFocus() }, ui.state.window);
    }

    #[test]
    fn motion_stops_its_timer_and_is_instant_without_animations() {
        let (mut ui, _) = open();
        let on = ViewState {
            favourite: true,
            ..model(false)
        };
        let enter = |ui: &Ui, id, message| unsafe { SendMessageW(ui.state[id], message, 0, 0) };
        let hover = |ui: &Ui, id: Id| ui.state.visuals[id as usize].get().hover.value();
        let moving = [Id::Shuffle, Id::Volume, Id::Favourite, Id::Status];

        ui.render(&on);
        for id in [Id::Shuffle, Id::Volume] {
            enter(&ui, id, WM_MOUSEMOVE);
            assert_eq!(hover(&ui, id), 1.0);
            enter(&ui, id, WM_MOUSELEAVE);
            assert_eq!(hover(&ui, id), 0.0);
        }
        for id in moving {
            assert!(!timer(&ui, id, MOTION_TIMER));
        }

        ui.render(&ViewState::default());
        settings(&ui, false, true);
        ui.render(&on);
        for id in [Id::Shuffle, Id::Volume] {
            enter(&ui, id, WM_MOUSEMOVE);
            assert!(hover(&ui, id) < 1.0);
        }
        let top = |ui: &Ui| ui.state.child_rect(ui.state[Id::Status]).top;
        assert!(top(&ui) > ui.state.toast_area.get().top);
        std::thread::sleep(SLIDE);
        for id in moving {
            // The last step also stops the timer.
            unsafe { SendMessageW(ui.state[id], WM_TIMER, MOTION_TIMER, 0) };
            assert!(!timer(&ui, id, MOTION_TIMER));
        }
        assert_eq!(hover(&ui, Id::Shuffle), 1.0);
        assert_eq!(top(&ui), ui.state.toast_area.get().top);
    }

    #[test]
    fn discord_icon_tracks_link_status_in_the_centre_header() {
        let (ui, _) = open();
        let rect = ui.state.child_rect(ui.state[Id::Discord]);
        let tabs = ui.state.tab_strip.get();
        assert!(rect.left > tabs.right);
        assert_eq!(rect.top, tabs.top);
        assert_eq!(rect.bottom, tabs.bottom);
        let off = pixels(&ui, Id::Discord);
        assert!(off.contains(&ACCENT));
        assert!(!off.contains(&0xff5865f2));
        unsafe { SendMessageW(ui.state[Id::Discord], WM_MOUSEMOVE, 0, 0) };
        let hovered = pixels(&ui, Id::Discord);
        assert!(hovered.contains(&(0xff000000 | theme::ACCENT_STRONG.rgb)));
        let edge = (rect.right - rect.left) as usize * 3 + 18;
        assert_eq!(hovered[edge], off[edge]);
        unsafe { SendMessageW(ui.state[Id::Discord], WM_MOUSELEAVE, 0, 0) };
        ui.discord(false, true, None);
        assert_eq!(get_text(ui.state[Id::Discord]), "Cancel Discord sign-in");
        ui.discord(true, false, None);
        assert!(off != pixels(&ui, Id::Discord));
        assert_eq!(
            get_text(ui.state[Id::Discord]),
            "Stop sharing and disconnect Discord"
        );
        ui.discord(true, false, Some(false));
        assert!(get_text(ui.state[Id::Discord]).starts_with("Waiting for Discord"));
        ui.discord(true, false, Some(true));
        assert!(get_text(ui.state[Id::Discord]).starts_with("Discord Desktop accepted"));
    }

    #[test]
    fn tabs_select_by_click_and_arrow_keys() {
        let (ui, _) = open();
        let selected = |id| unsafe { SendMessageW(ui.state[id], BM_GETCHECK, 0, 0) } == 1;
        let middle_left = |id| {
            let (bitmap, _, height) = picture(&ui, id);
            bitmap.pixel(4, height / 2)
        };
        click(&ui, Id::TracksTab);
        assert!(selected(Id::TracksTab) && !selected(Id::OpeningTab));
        let (on, off) = (middle_left(Id::TracksTab), middle_left(Id::OpeningTab));
        assert!(on != off);
        unsafe { SetFocus(ui.state[Id::TracksTab]) };
        key(&ui, VK_RIGHT);
        assert!(!selected(Id::TracksTab) && selected(Id::OpeningTab));
        assert_eq!(unsafe { GetFocus() }, ui.state[Id::OpeningTab]);
        assert!(visible(&ui, Id::Opening) && !visible(&ui, Id::Tracks));
        // The group has no other members, until the window is narrow.
        key(&ui, VK_RIGHT);
        assert!(selected(Id::TracksTab));
        resize(&ui, 900, 610, 96);
        for id in [Id::OpeningTab, Id::QueueTab, Id::TracksTab] {
            key(&ui, VK_RIGHT);
            assert!(selected(id) && unsafe { GetFocus() } == ui.state[id]);
        }
    }

    #[test]
    fn high_contrast_controls_use_system_colours() {
        let (mut ui, _) = open();
        settings(&ui, true, false);
        ui.render(&model(false));
        let system = |index| 0xff000000 | unsafe { GetSysColor(index) }.swap_bytes() >> 8;
        let highlight = system(COLOR_HIGHLIGHT);
        let at = |id, x| {
            let (bitmap, _, height) = picture(&ui, id);
            bitmap.pixel(x, height / 2)
        };
        assert_eq!(at(Id::Shuffle, 10), highlight);
        assert_eq!(at(Id::Import, 10), system(COLOR_WINDOW));
        unsafe { SendMessageW(ui.state[Id::Import], WM_MOUSEMOVE, 0, 0) };
        assert_eq!(at(Id::Import, 10), highlight);
        for id in [Id::Import, Id::Shuffle, Id::Favourite, Id::Volume] {
            let drawn = pixels(&ui, id);
            assert_eq!(count(&drawn, ACCENT) + count(&drawn, FOCUS), 0);
        }
    }

    #[test]
    fn native_classes_draw_nothing_outside_wm_paint() {
        let (mut ui, _) = open();
        ui.render(&model(false));
        let on_window = |id| {
            let mut client: RECT = unsafe { std::mem::zeroed() };
            unsafe {
                GetClientRect(ui.state[id], &mut client);
                let bitmap = Bitmap::new(client.right, client.bottom);
                let hdc = GetDC(ui.state[id]);
                let (width, height) = (client.right, client.bottom);
                BitBlt(bitmap.hdc, 0, 0, width, height, hdc, 0, 0, SRCCOPY);
                ReleaseDC(ui.state[id], hdc);
                (0..width * height)
                    .map(|at| bitmap.pixel(at % width, at / width))
                    .collect::<Vec<_>>()
            }
        };
        let text = crate::windows_host::wide("Other");
        for (id, messages) in [
            (
                Id::Import,
                &[
                    (BM_SETSTATE, 1, 0),
                    (BM_SETSTATE, 0, 0),
                    (BM_SETSTYLE, BS_DEFPUSHBUTTON as usize, 1),
                    (WM_SETTEXT, 0, text.as_ptr() as isize),
                    (
                        WM_UPDATEUISTATE,
                        (UISF_HIDEFOCUS << 16 | UIS_CLEAR) as usize,
                        0,
                    ),
                ][..],
            ),
            (Id::TracksTab, &[(BM_SETSTATE, 1, 0), (BM_SETCHECK, 1, 0)]),
            (Id::Volume, &[(TBM_SETPOS, 1, 80), (TBM_SETRANGEMAX, 1, 90)]),
        ] {
            let control = ui.state[id];
            let check = |what: &str, change: &dyn Fn()| {
                unsafe { UpdateWindow(control) };
                let before = on_window(id);
                assert!(before.iter().any(|pixel| *pixel != before[0]));
                change();
                let changed = on_window(id);
                unsafe {
                    InvalidateRect(control, null(), 0);
                    UpdateWindow(control);
                }
                // A trackbar asks for WM_PAINT at once.
                let own = changed == before || changed == on_window(id);
                assert!(own, "{} after {what}", id as u16);
            };
            for (message, wparam, lparam) in messages {
                check(&format!("{message:#x}"), &|| unsafe {
                    SendMessageW(control, *message, *wparam, *lparam);
                });
            }
            check("focus", &|| unsafe {
                SetFocus(control);
            });
            check("focus loss", &|| unsafe {
                SetFocus(ui.state.window);
            });
            check("disable", &|| unsafe {
                EnableWindow(control, 0);
            });
        }
    }
}
