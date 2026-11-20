use std::{io, ptr};

use async_channel::{Receiver, Sender};
use gpui::Window;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, WPARAM},
    UI::{
        Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
        WindowsAndMessaging::{
            AppendMenuW, CheckMenuItem, CreateMenu, CreatePopupMenu, DestroyMenu, DrawMenuBar,
            GWL_EXSTYLE, GetClientRect, GetMenu, GetMenuBarInfo, GetSubMenu, GetWindowLongW, HMENU,
            MENUBARINFO, MF_BYCOMMAND, MF_CHECKED, MF_POPUP, MF_STRING, MF_UNCHECKED, OBJID_MENU,
            PostMessageW, SetMenu, WM_ACTIVATE, WM_APP, WM_COMMAND, WM_NCDESTROY, WM_SIZE,
            WS_EX_NOREDIRECTIONBITMAP,
        },
    },
};

const MINIMAP: usize = 101;
const SUBCLASS_ID: usize = 1;
const ATTACH_MENU: u32 = WM_APP + 101;

pub enum Event {
    ToggleMinimap,
    Attached,
    Layout(&'static str),
    Diagnostic(&'static str, io::Result<()>),
}

struct MenuState {
    events: Sender<Event>,
    minimap_enabled: bool,
    draw_menu_bar: bool,
}

pub fn test_enabled() -> bool {
    env_flag("MARKDOWN_VIEWER_NATIVE_MENU_TEST")
}

fn env_flag(name: &str) -> bool {
    std::env::var(name).is_ok_and(|value| value == "1" || value == "true")
}

fn hwnd(window: &Window) -> io::Result<HWND> {
    let handle = HasWindowHandle::window_handle(window).map_err(io::Error::other)?;
    match handle.as_raw() {
        RawWindowHandle::Win32(handle) => Ok(handle.hwnd.get() as HWND),
        _ => Err(io::Error::other("expected a Win32 window")),
    }
}

pub fn install(window: &Window, minimap_enabled: bool) -> io::Result<Receiver<Event>> {
    let hwnd = hwnd(window)?;
    let (events, receiver) = async_channel::unbounded();
    let state = Box::into_raw(Box::new(MenuState {
        events,
        minimap_enabled,
        draw_menu_bar: env_flag("MARKDOWN_VIEWER_DRAW_MENU_BAR"),
    }));
    unsafe {
        if SetWindowSubclass(hwnd, Some(menu_proc), SUBCLASS_ID, state as usize) == 0 {
            let error = io::Error::last_os_error();
            drop(Box::from_raw(state));
            return Err(error);
        }
        // SetMenu can synchronously deliver WM_SIZE. Wait until GPUI's launch
        // callback has returned and released the app borrow before attaching.
        if PostMessageW(hwnd, ATTACH_MENU, 0, 0) == 0 {
            let error = io::Error::last_os_error();
            if RemoveWindowSubclass(hwnd, Some(menu_proc), SUBCLASS_ID) != 0 {
                drop(Box::from_raw(state));
            }
            return Err(error);
        }
    }
    Ok(receiver)
}

pub fn update_check(window: &Window, enabled: bool) -> io::Result<()> {
    let hwnd = hwnd(window)?;
    unsafe { check_item(view_menu(hwnd), MINIMAP, enabled) }
}

pub fn log_layout(window: &Window, stage: &str) {
    let Ok(hwnd) = hwnd(window) else { return };
    let (no_redirection, client, attached, menu_bounds) = unsafe {
        let style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
        let mut rect = std::mem::zeroed();
        let client = (GetClientRect(hwnd, &mut rect) != 0)
            .then_some((rect.right - rect.left, rect.bottom - rect.top));
        let attached = GetMenu(hwnd);
        let mut info: MENUBARINFO = std::mem::zeroed();
        info.cbSize = std::mem::size_of::<MENUBARINFO>() as u32;
        let menu_bounds = (GetMenuBarInfo(hwnd, OBJID_MENU, 0, &mut info) != 0).then_some((
            info.rcBar.left,
            info.rcBar.top,
            info.rcBar.right,
            info.rcBar.bottom,
        ));
        (
            style & WS_EX_NOREDIRECTIONBITMAP != 0,
            client,
            attached,
            menu_bounds,
        )
    };
    eprintln!(
        "Native menu {stage}: no_redirection={no_redirection}, client_px={client:?}, \
         GetMenu={attached:p}, bar_bounds_px={menu_bounds:?}, viewport={:?}, scale={}",
        window.viewport_size(),
        window.scale_factor(),
    );
}

unsafe fn attach(hwnd: HWND, enabled: bool) -> io::Result<()> {
    let view_label: Vec<_> = "&Font\0".encode_utf16().collect();
    let item_label: Vec<_> = "&Minimap\0".encode_utf16().collect();
    unsafe {
        if !GetMenu(hwnd).is_null() {
            return Err(io::Error::other("window already has a menu"));
        }
        let bar = CreateMenu();
        if bar.is_null() {
            return Err(io::Error::last_os_error());
        }
        let view = CreatePopupMenu();
        let check = if enabled { MF_CHECKED } else { MF_UNCHECKED };
        if view.is_null()
            || AppendMenuW(view, MF_STRING | check, MINIMAP, item_label.as_ptr()) == 0
            || AppendMenuW(bar, MF_POPUP, view as usize, view_label.as_ptr()) == 0
        {
            let error = io::Error::last_os_error();
            if !view.is_null() {
                DestroyMenu(view);
            }
            DestroyMenu(bar);
            return Err(error);
        }
        if SetMenu(hwnd, bar) == 0 {
            let error = io::Error::last_os_error();
            DestroyMenu(bar); // Also destroys its popup.
            return Err(error);
        }
        // The attached menu is destroyed with the window.
        if GetMenu(hwnd) != bar {
            return Err(io::Error::other("GetMenu did not return the attached menu"));
        }
    }
    Ok(())
}

unsafe fn view_menu(hwnd: HWND) -> HMENU {
    unsafe {
        let bar = GetMenu(hwnd);
        if bar.is_null() {
            ptr::null_mut()
        } else {
            GetSubMenu(bar, 0)
        }
    }
}

unsafe fn check_item(popup: HMENU, item: usize, checked: bool) -> io::Result<()> {
    if popup.is_null() {
        return Err(io::Error::other("Font popup unavailable"));
    }
    let flags = MF_BYCOMMAND | if checked { MF_CHECKED } else { MF_UNCHECKED };
    if unsafe { CheckMenuItem(popup, item as u32, flags) } == u32::MAX {
        return Err(io::Error::other(format!(
            "CheckMenuItem could not find item {item}"
        )));
    }
    Ok(())
}

unsafe extern "system" fn menu_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    subclass_id: usize,
    data: usize,
) -> LRESULT {
    unsafe {
        let state = data as *mut MenuState;
        match message {
            ATTACH_MENU => {
                // Don't hold references to subclass data across Win32 calls that
                // can dispatch messages synchronously.
                let events = (*state).events.clone();
                let enabled = (*state).minimap_enabled;
                let redraw = (*state).draw_menu_bar;
                let result = attach(hwnd, enabled);
                let attached = result.is_ok();
                let _ = events.try_send(Event::Diagnostic("SetMenu / GetMenu", result));
                if attached && redraw {
                    let result = if DrawMenuBar(hwnd) != 0 {
                        Ok(())
                    } else {
                        Err(io::Error::last_os_error())
                    };
                    let _ = events.try_send(Event::Diagnostic("DrawMenuBar", result));
                }
                if attached {
                    let _ = events.try_send(Event::Attached);
                }
                let _ = events.try_send(Event::Layout("after attachment attempt"));
                return 0;
            }
            WM_COMMAND if wparam == MINIMAP && lparam == 0 => {
                let _ = (*state).events.try_send(Event::ToggleMinimap);
                return 0;
            }
            WM_SIZE | WM_ACTIVATE => {
                let events = (*state).events.clone();
                let result = DefSubclassProc(hwnd, message, wparam, lparam);
                let stage = if message == WM_SIZE {
                    "WM_SIZE"
                } else {
                    "WM_ACTIVATE"
                };
                let _ = events.try_send(Event::Layout(stage));
                return result;
            }
            WM_NCDESTROY => {
                RemoveWindowSubclass(hwnd, Some(menu_proc), subclass_id);
                let result = DefSubclassProc(hwnd, message, wparam, lparam);
                drop(Box::from_raw(state));
                return result;
            }
            _ => {}
        }
        DefSubclassProc(hwnd, message, wparam, lparam)
    }
}
