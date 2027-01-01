use std::{
    cell::{Cell, OnceCell},
    ffi::c_void,
    ops::ControlFlow,
    ptr::{null, null_mut},
    rc::Rc,
    time::Instant,
};

use windows::{
    core::{w, Error, HSTRING},
    Foundation::{EventRegistrationToken, TypedEventHandler},
    Media::{
        MediaPlaybackStatus, MediaPlaybackType, SystemMediaTransportControls,
        SystemMediaTransportControlsButton, SystemMediaTransportControlsButtonPressedEventArgs,
    },
    Win32::{
        Foundation::{HINSTANCE, HWND, LPARAM, WPARAM},
        System::WinRT::{
            ISystemMediaTransportControlsInterop, RoGetActivationFactory, RoInitialize,
            RoUninitialize, RO_INIT_SINGLETHREADED,
        },
        UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, DispatchMessageW, GetMessageW, IsWindow, PostMessageW,
            SetForegroundWindow, TranslateMessage, CW_USEDEFAULT, MSG, WINDOW_EX_STYLE, WM_APP,
            WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_OVERLAPPEDWINDOW, WS_POPUP, WS_VISIBLE,
        },
    },
};
use windows_sys::{
    core::w as raw_w,
    Win32::{
        Foundation::{
            CloseHandle, GetLastError, SetLastError, BOOLEAN, ERROR_ALREADY_EXISTS,
            ERROR_CLASS_ALREADY_EXISTS, HANDLE, HWND as RawHwnd, INVALID_HANDLE_VALUE, POINT,
        },
        Security::{GetLengthSid, GetTokenInformation, TokenUser, TOKEN_QUERY, TOKEN_USER},
        System::{
            LibraryLoader::GetModuleHandleW,
            Threading::{
                CreateEventW, CreateMutexW, GetCurrentProcess, OpenProcessToken,
                RegisterWaitForSingleObject, SetEvent, UnregisterWaitEx, INFINITE,
                WT_EXECUTEDEFAULT,
            },
        },
        UI::{
            Shell::{
                Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_SHOWTIP, NIF_TIP, NIM_ADD,
                NIM_DELETE, NIM_SETFOCUS, NIM_SETVERSION, NIN_SELECT, NOTIFYICONDATAW,
                NOTIFYICON_VERSION_4,
            },
            WindowsAndMessaging::{
                AllowSetForegroundWindow, AppendMenuW, CreatePopupMenu, DefWindowProcW,
                DestroyMenu, FindWindowW, GetCursorPos, GetSystemMetrics, GetWindowLongPtrW,
                GetWindowThreadProcessId, KillTimer, LoadImageW, RegisterClassW,
                RegisterWindowMessageW, SetTimer, SetWindowLongPtrW, SetWindowTextW,
                TrackPopupMenu, GWLP_USERDATA, IMAGE_ICON, LR_SHARED, MF_BYCOMMAND, MF_CHECKED,
                MF_GRAYED, MF_SEPARATOR, MF_STRING, SM_CXSMICON, TPM_NONOTIFY, TPM_RETURNCMD,
                TPM_RIGHTBUTTON, WM_CLOSE, WM_CONTEXTMENU, WM_NULL, WM_TIMER, WNDCLASSW,
            },
        },
    },
};

pub type HostError = Error;

/// The number of the icon that build.rs embeds from assets/yourandy.ico.
const APP_ICON: usize = 1;

/// The icon of the app at `size` pixels, from the images in yourandy.exe. Windows owns it, and it
/// stays valid for the whole run. Null when the file has no icon, as in a build without one.
pub fn app_icon(size: i32) -> windows_sys::Win32::UI::WindowsAndMessaging::HICON {
    unsafe {
        let module = GetModuleHandleW(null());
        LoadImageW(
            module,
            APP_ICON as *const u16,
            IMAGE_ICON,
            size,
            size,
            LR_SHARED,
        ) as _
    }
}
const WM_WAKE: u32 = WM_APP + 1;
const WM_TRAY: u32 = WM_APP + 2;
const WM_REOPEN: u32 = WM_APP + 3;
const DEADLINE_TIMER: usize = 1;
const TRAY_ICON: u32 = 1;
const NIN_KEYSELECT: u32 = NIN_SELECT | 1;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MediaCommand {
    Play,
    Pause,
    Next,
    Back,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TrayCommand {
    Discord,
    Open,
    PlayPause,
    Next,
    Back,
    Exit,
}

pub struct SingleInstance {
    window_name: Vec<u16>,
    handles: Rc<InstanceHandles>,
}

struct InstanceHandles {
    _mutex: KernelHandle,
    reopen: KernelHandle,
}

impl SingleInstance {
    /// Acquire before opening storage or media controls. An existing instance receives Open.
    pub fn acquire() -> Result<Option<Self>, HostError> {
        Self::acquire_named(&format!("Global\\YouRandy-{}", user_sid()?))
    }

    fn acquire_named(name: &str) -> Result<Option<Self>, HostError> {
        let window_name = wide(name);
        let event_name = wide(&format!("{name}-reopen"));
        // Create the event first so the first Open signal is retained even during startup.
        let reopen = KernelHandle::new(unsafe { CreateEventW(null(), 0, 0, event_name.as_ptr()) })?;
        let mutex = unsafe {
            SetLastError(0);
            CreateMutexW(null(), 0, window_name.as_ptr())
        };
        let already_running = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
        let mutex = KernelHandle::new(mutex)?;
        if already_running {
            unsafe {
                let primary = FindWindowW(raw_w!("YouRandy.Host"), window_name.as_ptr());
                if !primary.is_null() {
                    let mut pid = 0;
                    GetWindowThreadProcessId(primary, &mut pid);
                    if pid != 0 {
                        AllowSetForegroundWindow(pid);
                    }
                }
                if SetEvent(reopen.0) == 0 {
                    return Err(Error::from_win32());
                }
            }
            return Ok(None);
        }
        Ok(Some(Self {
            window_name,
            handles: Rc::new(InstanceHandles {
                _mutex: mutex,
                reopen,
            }),
        }))
    }
}

pub struct WindowsHost {
    anchor: HWND,
    visible: Cell<HWND>,
    transport: SystemMediaTransportControls,
    subscription: Cell<Option<EventRegistrationToken>>,
    state: Box<AnchorState>,
    deadline: Cell<Option<Instant>>,
    _apartment: Apartment,
}

#[derive(Default)]
struct AnchorState {
    tray: OnceCell<Tray>,
    woke: Cell<bool>,
}

impl WindowsHost {
    pub fn new() -> Result<Self, HostError> {
        let apartment = Apartment::new()?;
        let state = Box::<AnchorState>::default();
        let anchor = create_anchor(&state)?;
        let transport = get_transport(anchor);
        let transport = match transport {
            Ok(transport) => transport,
            Err(error) => {
                let _ = unsafe { DestroyWindow(anchor) };
                return Err(error);
            }
        };
        Ok(Self {
            anchor,
            visible: Cell::new(HWND::default()),
            transport,
            subscription: Cell::new(None),
            state,
            deadline: Cell::new(None),
            _apartment: apartment,
        })
    }

    pub(crate) fn set_discord(&self, enabled: bool) {
        if let Some(tray) = self.state.tray.get() {
            tray.discord.set(enabled);
        }
    }

    pub fn attach_tray(
        &self,
        instance: &SingleInstance,
        send: impl Fn(TrayCommand) + 'static,
    ) -> Result<(), HostError> {
        if self.state.tray.get().is_none() {
            let tray = Tray::new(self.anchor.0, instance, send)?;
            let _ = self.state.tray.set(tray);
            if let Some(tray) = self.state.tray.get() {
                tray.install();
            }
        }
        Ok(())
    }

    /// The first successful registration owns the callback until the host shuts down.
    pub fn attach_transport(
        &self,
        send: impl Fn(MediaCommand) + Send + Sync + 'static,
    ) -> Result<(), HostError> {
        attach_once(&self.subscription, || {
            let handler = TypedEventHandler::<
                SystemMediaTransportControls,
                SystemMediaTransportControlsButtonPressedEventArgs,
            >::new(move |_, args| {
                if let Some(args) = args {
                    if let Some(command) = media_command(args.Button()?) {
                        send(command);
                    }
                }
                Ok(())
            });
            self.transport.ButtonPressed(&handler)
        })
    }

    pub fn publish(
        &self,
        title: &str,
        playing: bool,
        can_next: bool,
        can_back: bool,
    ) -> Result<(), HostError> {
        let display = self.transport.DisplayUpdater()?;
        display.SetType(MediaPlaybackType::Music)?;
        display.MusicProperties()?.SetTitle(&HSTRING::from(title))?;
        display.Update()?;
        self.transport.SetIsPlayEnabled(true)?;
        self.transport.SetIsPauseEnabled(true)?;
        self.transport.SetIsNextEnabled(can_next)?;
        self.transport.SetIsPreviousEnabled(can_back)?;
        let status = if playing {
            MediaPlaybackStatus::Playing
        } else {
            MediaPlaybackStatus::Paused
        };
        self.transport.SetPlaybackStatus(status)?;
        if let Some(tray) = self.state.tray.get() {
            tray.status.set(TrayStatus {
                active: true,
                can_next,
                can_back,
            });
        }
        self.transport.SetIsEnabled(true)
    }

    pub fn clear_transport(&self) -> Result<(), HostError> {
        if let Some(tray) = self.state.tray.get() {
            tray.status.set(TrayStatus::default());
        }
        self.transport
            .SetPlaybackStatus(MediaPlaybackStatus::Stopped)?;
        self.transport.SetIsEnabled(false)
    }

    pub fn show_probe_window(&self) -> Result<HWND, HostError> {
        if self.visible_window_exists() {
            let window = self.visible.get();
            let _ = unsafe { SetForegroundWindow(window) };
            return Ok(window);
        }
        let window = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("STATIC"),
                w!("YouRandy playback probe"),
                WS_OVERLAPPEDWINDOW | WS_VISIBLE,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                480,
                160,
                None,
                None,
                None,
                None,
            )
        }?;
        self.visible.set(window);
        Ok(window)
    }

    pub fn visible_window_exists(&self) -> bool {
        unsafe { IsWindow(self.visible.get()).as_bool() }
    }

    pub fn close_probe_window(&self) {
        if self.visible_window_exists() {
            let _ = unsafe { DestroyWindow(self.visible.get()) };
        }
        self.visible.set(HWND::default());
    }

    /// The notifier can wake the UI thread from SMTC, libmpv or a source worker.
    /// Its owners must finish sending before this host is dropped.
    pub fn wakeup(&self) -> impl Fn() + Copy + Send + Sync + 'static {
        let window = self.anchor.0 as usize;
        move || {
            let _ =
                unsafe { PostMessageW(HWND(window as *mut c_void), WM_WAKE, WPARAM(0), LPARAM(0)) };
        }
    }

    pub fn schedule(&self, deadline: Option<Instant>) -> Result<(), HostError> {
        if deadline == self.deadline.get() {
            return Ok(());
        }
        let window = self.anchor.0;
        if let Some(deadline) = deadline {
            let remaining = deadline.saturating_duration_since(Instant::now());
            let millis = remaining.as_nanos().div_ceil(1_000_000);
            let millis = millis.clamp(1, i32::MAX as u128) as u32;
            if unsafe { SetTimer(window, DEADLINE_TIMER, millis, None) } == 0 {
                return Err(Error::from_win32());
            }
        } else {
            unsafe { KillTimer(window, DEADLINE_TIMER) };
        }
        self.deadline.set(deadline);
        Ok(())
    }

    pub fn run<T>(
        &self,
        mut on_wake: impl FnMut() -> ControlFlow<T>,
    ) -> Result<Option<T>, HostError> {
        let mut message = MSG::default();
        loop {
            if self.state.woke.replace(false) {
                if self.deadline.get().is_some_and(|at| at <= Instant::now()) {
                    self.schedule(None)?;
                }
                if let ControlFlow::Break(value) = on_wake() {
                    return Ok(Some(value));
                }
            }
            let status = unsafe { GetMessageW(&mut message, None, 0, 0) }.0;
            match status {
                -1 => return Err(Error::from_win32()),
                0 => return Ok(None),
                _ if crate::ui::navigate(&message) => {}
                _ => unsafe {
                    let _ = TranslateMessage(&message);
                    DispatchMessageW(&message);
                },
            }
        }
    }
}

impl Drop for WindowsHost {
    fn drop(&mut self) {
        unsafe { SetWindowLongPtrW(self.anchor.0, GWLP_USERDATA, 0) };
        self.state.tray.take();
        let _ = self.schedule(None);
        if let Some(token) = self.subscription.take() {
            let _ = self.transport.RemoveButtonPressed(token);
        }
        let _ = self.clear_transport();
        self.close_probe_window();
        let _ = unsafe { DestroyWindow(self.anchor) };
    }
}

#[derive(Clone, Copy, Default)]
struct TrayStatus {
    active: bool,
    can_next: bool,
    can_back: bool,
}

struct Tray {
    icon: NOTIFYICONDATAW,
    taskbar_created: u32,
    wait: HANDLE,
    _instance: Rc<InstanceHandles>,
    discord: Cell<bool>,
    status: Cell<TrayStatus>,
    send: Box<dyn Fn(TrayCommand)>,
}

impl Tray {
    fn new(
        window: RawHwnd,
        instance: &SingleInstance,
        send: impl Fn(TrayCommand) + 'static,
    ) -> Result<Self, HostError> {
        let mut icon: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
        icon.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
        icon.hWnd = window;
        icon.uID = TRAY_ICON;
        icon.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP;
        icon.uCallbackMessage = WM_TRAY;
        icon.hIcon = app_icon(unsafe { GetSystemMetrics(SM_CXSMICON) });
        icon.Anonymous.uVersion = NOTIFYICON_VERSION_4;
        let tooltip = wide("YouRandy");
        icon.szTip[..tooltip.len()].copy_from_slice(&tooltip);

        let mut wait = null_mut();
        let taskbar_created = unsafe { RegisterWindowMessageW(raw_w!("TaskbarCreated")) };
        unsafe {
            if SetWindowTextW(window, instance.window_name.as_ptr()) == 0
                || RegisterWaitForSingleObject(
                    &mut wait,
                    instance.handles.reopen.0,
                    Some(reopen_window),
                    window,
                    INFINITE,
                    WT_EXECUTEDEFAULT,
                ) == 0
            {
                return Err(Error::from_win32());
            }
        }
        Ok(Self {
            icon,
            taskbar_created,
            wait,
            _instance: Rc::clone(&instance.handles),
            discord: Cell::default(),
            status: Cell::default(),
            send: Box::new(send),
        })
    }

    fn install(&self) {
        unsafe {
            if Shell_NotifyIconW(NIM_ADD, &self.icon) != 0 {
                Shell_NotifyIconW(NIM_SETVERSION, &self.icon);
            }
        }
    }

    fn menu(&self) {
        const ITEMS: [(TrayCommand, &str); 6] = [
            (TrayCommand::Open, "Open YouRandy"),
            (TrayCommand::PlayPause, "Play / Pause"),
            (TrayCommand::Back, "Back"),
            (TrayCommand::Next, "Next"),
            (TrayCommand::Discord, "Share music on Discord"),
            (TrayCommand::Exit, "Exit"),
        ];
        let status = self.status.get();
        let enabled = [
            true,
            status.active,
            status.can_back,
            status.can_next,
            true,
            true,
        ];
        unsafe {
            let menu = CreatePopupMenu();
            if menu.is_null() {
                return;
            }
            for (index, (command, label)) in ITEMS.iter().enumerate() {
                if index == 1 || index == 4 {
                    AppendMenuW(menu, MF_SEPARATOR, 0, null());
                }
                let mut flags = MF_STRING | if enabled[index] { 0 } else { MF_GRAYED };
                if *command == TrayCommand::Discord && self.discord.get() {
                    flags |= MF_CHECKED;
                }
                AppendMenuW(menu, MF_BYCOMMAND | flags, index + 1, wide(label).as_ptr());
            }
            let window = self.icon.hWnd;
            let mut point = POINT { x: 0, y: 0 };
            GetCursorPos(&mut point);
            let _ = SetForegroundWindow(HWND(window));
            let selected = TrackPopupMenu(
                menu,
                TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON,
                point.x,
                point.y,
                0,
                window,
                null(),
            );
            DestroyMenu(menu);
            let _ = PostMessageW(HWND(window), WM_NULL, WPARAM(0), LPARAM(0));
            if let Some((command, _)) = ITEMS.get((selected as usize).wrapping_sub(1)) {
                (self.send)(*command);
            } else {
                Shell_NotifyIconW(NIM_SETFOCUS, &self.icon);
            }
        }
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        unsafe {
            UnregisterWaitEx(self.wait, INVALID_HANDLE_VALUE);
            Shell_NotifyIconW(NIM_DELETE, &self.icon);
        }
    }
}

unsafe extern "system" fn reopen_window(window: *mut c_void, _: BOOLEAN) {
    let _ = unsafe { PostMessageW(HWND(window), WM_REOPEN, WPARAM(0), LPARAM(0)) };
}

fn create_anchor(state: &AnchorState) -> Result<HWND, HostError> {
    let mut class: WNDCLASSW = unsafe { std::mem::zeroed() };
    class.hInstance = unsafe { GetModuleHandleW(null()) };
    class.lpszClassName = raw_w!("YouRandy.Host");
    class.lpfnWndProc = Some(anchor_proc);
    if unsafe { RegisterClassW(&class) } == 0
        && unsafe { GetLastError() } != ERROR_CLASS_ALREADY_EXISTS
    {
        return Err(Error::from_win32());
    }
    // A window with neither a parent nor an owner remains a top-level HWND.
    let anchor = unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            w!("YouRandy.Host"),
            w!("YouRandy"),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            HINSTANCE(class.hInstance),
            None,
        )
    }?;
    unsafe {
        SetWindowLongPtrW(
            anchor.0,
            GWLP_USERDATA,
            (state as *const AnchorState) as isize,
        )
    };
    Ok(anchor)
}

unsafe extern "system" fn anchor_proc(
    window: RawHwnd,
    message: u32,
    wparam: usize,
    lparam: isize,
) -> isize {
    if message == WM_CLOSE {
        return 0;
    }
    let state = unsafe { GetWindowLongPtrW(window, GWLP_USERDATA) as *const AnchorState };
    let state = unsafe { state.as_ref() };
    if let Some(state) = state {
        if message == WM_WAKE || (message == WM_TIMER && wparam == DEADLINE_TIMER) {
            // Windows can dispatch this message inside a menu or window drag loop.
            state.woke.set(true);
            return 0;
        }
    }
    if let Some(tray) = state.and_then(|state| state.tray.get()) {
        match message {
            WM_REOPEN => (tray.send)(TrayCommand::Open),
            WM_TRAY => match lparam as u32 & 0xffff {
                NIN_SELECT | NIN_KEYSELECT => (tray.send)(TrayCommand::Open),
                WM_CONTEXTMENU => tray.menu(),
                _ => (),
            },
            registered if registered == tray.taskbar_created => tray.install(),
            _ => return unsafe { DefWindowProcW(window, message, wparam, lparam) },
        }
        return 0;
    }
    unsafe { DefWindowProcW(window, message, wparam, lparam) }
}

fn user_sid() -> Result<String, HostError> {
    let mut token = null_mut();
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return Err(Error::from_win32());
    }
    let token = KernelHandle(token);
    let mut len = 0;
    unsafe { GetTokenInformation(token.0, TokenUser, null_mut(), 0, &mut len) };
    if len == 0 {
        return Err(Error::from_win32());
    }
    let mut info = vec![0usize; (len as usize).div_ceil(size_of::<usize>())];
    if unsafe { GetTokenInformation(token.0, TokenUser, info.as_mut_ptr().cast(), len, &mut len) }
        == 0
    {
        return Err(Error::from_win32());
    }
    let user = unsafe { &*info.as_ptr().cast::<TOKEN_USER>() };
    let sid = user.User.Sid;
    let bytes = unsafe { std::slice::from_raw_parts(sid.cast::<u8>(), GetLengthSid(sid) as usize) };
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

struct KernelHandle(HANDLE);

impl KernelHandle {
    fn new(handle: HANDLE) -> Result<Self, HostError> {
        if handle.is_null() {
            return Err(Error::from_win32());
        }
        Ok(Self(handle))
    }
}

impl Drop for KernelHandle {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.0) };
    }
}

pub(crate) fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(std::iter::once(0)).collect()
}

fn get_transport(window: HWND) -> Result<SystemMediaTransportControls, HostError> {
    let factory: ISystemMediaTransportControlsInterop = unsafe {
        RoGetActivationFactory(&HSTRING::from("Windows.Media.SystemMediaTransportControls"))
    }?;
    unsafe { factory.GetForWindow(window) }
}

fn media_command(button: SystemMediaTransportControlsButton) -> Option<MediaCommand> {
    let command = match button {
        SystemMediaTransportControlsButton::Play => MediaCommand::Play,
        SystemMediaTransportControlsButton::Pause => MediaCommand::Pause,
        SystemMediaTransportControlsButton::Next => MediaCommand::Next,
        SystemMediaTransportControlsButton::Previous => MediaCommand::Back,
        _ => return None,
    };
    Some(command)
}

fn attach_once<T: Copy, E>(
    token: &Cell<Option<T>>,
    register: impl FnOnce() -> Result<T, E>,
) -> Result<(), E> {
    if token.get().is_none() {
        token.set(Some(register()?));
    }
    Ok(())
}

struct Apartment;

impl Apartment {
    fn new() -> Result<Self, HostError> {
        unsafe { RoInitialize(RO_INIT_SINGLETHREADED) }?;
        Ok(Self)
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { RoUninitialize() };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hidden_window_retains_wakeup_dispatched_by_a_nested_loop() {
        use windows_sys::Win32::UI::WindowsAndMessaging::SendMessageW;

        let state = AnchorState::default();
        let window = create_anchor(&state).unwrap();
        unsafe { SendMessageW(window.0, WM_WAKE, 0, 0) };
        let pending = state.woke.replace(false);
        unsafe { DestroyWindow(window) }.unwrap();
        assert!(pending);
    }

    #[test]
    fn second_instance_signals_primary_and_releases_name_on_exit() {
        use windows_sys::Win32::{
            Foundation::WAIT_OBJECT_0, System::Threading::WaitForSingleObject,
        };

        let name = format!("Local\\YouRandy-test-{}", std::process::id());
        let primary = SingleInstance::acquire_named(&name).unwrap().unwrap();
        assert!(SingleInstance::acquire_named(&name).unwrap().is_none());
        assert_eq!(
            unsafe { WaitForSingleObject(primary.handles.reopen.0, 500) },
            WAIT_OBJECT_0
        );
        drop(primary);
        assert!(SingleInstance::acquire_named(&name).unwrap().is_some());
    }

    #[test]
    fn repeated_registration_dispatches_one_command_to_the_first_callback() {
        let mut callbacks =
            Vec::<fn(SystemMediaTransportControlsButton) -> Option<MediaCommand>>::new();
        let token = Cell::new(None);
        for _ in 0..2 {
            attach_once(&token, || {
                callbacks.push(media_command);
                Ok::<_, ()>(callbacks.len())
            })
            .unwrap();
        }
        let commands: Vec<_> = callbacks
            .iter()
            .filter_map(|callback| callback(SystemMediaTransportControlsButton::Next))
            .collect();
        assert_eq!(commands, [MediaCommand::Next]);
    }
}
