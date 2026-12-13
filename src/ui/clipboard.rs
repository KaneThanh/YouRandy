use std::{mem::size_of_val, ptr::null};

use windows_sys::{
    core::w,
    Win32::{
        Foundation::{GlobalFree, HWND, POINT},
        System::{
            DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData},
            Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE},
            Ole::CF_UNICODETEXT,
        },
        UI::WindowsAndMessaging::{
            AppendMenuW, CreatePopupMenu, DestroyMenu, MessageBoxW, TrackPopupMenu, MB_ICONWARNING,
            MF_STRING, TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON,
        },
    },
};

pub(super) fn copy_title_menu(owner: HWND, point: POINT, title: &str) {
    if title.is_empty() {
        return;
    }
    let chosen = unsafe {
        let menu = CreatePopupMenu();
        if menu.is_null() {
            return;
        }
        let chosen = AppendMenuW(menu, MF_STRING, 1, w!("Copy track name")) != 0
            && TrackPopupMenu(
                menu,
                TPM_NONOTIFY | TPM_RETURNCMD | TPM_RIGHTBUTTON,
                point.x,
                point.y,
                0,
                owner,
                null(),
            ) == 1;
        DestroyMenu(menu);
        chosen
    };
    if chosen {
        copy_title(owner, title);
    }
}

pub(super) fn copy_title(owner: HWND, title: &str) {
    if title.is_empty() {
        return;
    }
    let text = crate::windows_host::wide(title);
    // Win32 takes ownership of the movable allocation only on success.
    let copied = unsafe {
        let memory = GlobalAlloc(GMEM_MOVEABLE, size_of_val(text.as_slice()));
        if memory.is_null() {
            false
        } else {
            let data = GlobalLock(memory).cast::<u16>();
            let copied = if data.is_null() {
                false
            } else {
                data.copy_from_nonoverlapping(text.as_ptr(), text.len());
                GlobalUnlock(memory);
                if OpenClipboard(owner) == 0 {
                    false
                } else {
                    let copied = EmptyClipboard() != 0
                        && !SetClipboardData(CF_UNICODETEXT as u32, memory).is_null();
                    CloseClipboard();
                    copied
                }
            };
            if !copied {
                GlobalFree(memory);
            }
            copied
        }
    };
    if !copied {
        unsafe {
            MessageBoxW(
                owner,
                w!("Could not copy the track name. Try again."),
                w!("YouRandy"),
                MB_ICONWARNING,
            );
        }
    }
}
