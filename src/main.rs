#![cfg_attr(windows, windows_subsystem = "windows")]

fn main() {
    if let Err(error) = yourandy::desktop::run_app() {
        let message = windows::core::HSTRING::from(error.to_string());
        unsafe {
            windows::Win32::UI::WindowsAndMessaging::MessageBoxW(
                None,
                &message,
                windows::core::w!("YouRandy"),
                windows::Win32::UI::WindowsAndMessaging::MB_OK
                    | windows::Win32::UI::WindowsAndMessaging::MB_ICONERROR,
            )
        };
        std::process::exit(1);
    }
}
