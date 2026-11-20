use std::sync::mpsc::{self, Receiver, Sender};

use gpui::Window;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, WPARAM},
    UI::{
        Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
        WindowsAndMessaging::{
            AppendMenuW, CheckMenuItem, CreateMenu, CreatePopupMenu, DestroyMenu, GetMenu,
            GetMenuState, GetSubMenu, MF_BYCOMMAND, MF_CHECKED, MF_POPUP, MF_STRING, MF_UNCHECKED,
            SetMenu, WM_COMMAND, WM_NCDESTROY,
        },
    },
};

const MINIMAP: usize = 101;
const SUBCLASS_ID: usize = 1;

pub fn install(window: &Window) -> Option<Receiver<()>> {
    let RawWindowHandle::Win32(handle) = window.window_handle().ok()?.as_raw() else {
        return None;
    };
    let hwnd = handle.hwnd.get() as HWND;
    let (sender, receiver) = mpsc::channel();
    let view_label: Vec<_> = "&View\0".encode_utf16().collect();
    let item_label: Vec<_> = "&Minimap\0".encode_utf16().collect();

    // GPUI creates this HWND on the current thread. Win32 owns the menu tree once
    // SetMenu succeeds; the subclass owns the sender until WM_NCDESTROY.
    unsafe {
        let bar = CreateMenu();
        if bar.is_null() {
            return None;
        }
        let view = CreatePopupMenu();
        if view.is_null()
            || AppendMenuW(view, MF_STRING | MF_CHECKED, MINIMAP, item_label.as_ptr()) == 0
            || AppendMenuW(bar, MF_POPUP, view as usize, view_label.as_ptr()) == 0
        {
            if !view.is_null() {
                DestroyMenu(view);
            }
            DestroyMenu(bar);
            return None;
        }

        let sender = Box::into_raw(Box::new(sender));
        if SetWindowSubclass(hwnd, Some(menu_proc), SUBCLASS_ID, sender as usize) == 0 {
            drop(Box::from_raw(sender));
            DestroyMenu(bar);
            return None;
        }
        if SetMenu(hwnd, bar) == 0 {
            RemoveWindowSubclass(hwnd, Some(menu_proc), SUBCLASS_ID);
            drop(Box::from_raw(sender));
            DestroyMenu(bar);
            return None;
        }
    }
    Some(receiver)
}

unsafe extern "system" fn menu_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    subclass_id: usize,
    data: usize,
) -> LRESULT {
    // The data pointer belongs to this subclass and survives until destruction.
    unsafe {
        let sender = data as *mut Sender<()>;
        match message {
            WM_COMMAND if wparam == MINIMAP && lparam == 0 => {
                if (*sender).send(()).is_ok() {
                    let view = GetSubMenu(GetMenu(hwnd), 0);
                    let state = GetMenuState(view, MINIMAP as u32, MF_BYCOMMAND);
                    if state != u32::MAX {
                        let check = if state & MF_CHECKED == 0 {
                            MF_CHECKED
                        } else {
                            MF_UNCHECKED
                        };
                        CheckMenuItem(view, MINIMAP as u32, MF_BYCOMMAND | check);
                    }
                }
                return 0;
            }
            WM_NCDESTROY => {
                RemoveWindowSubclass(hwnd, Some(menu_proc), subclass_id);
                drop(Box::from_raw(sender));
            }
            _ => {}
        }
        DefSubclassProc(hwnd, message, wparam, lparam)
    }
}
