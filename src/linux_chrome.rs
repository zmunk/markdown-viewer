use std::{path::Path, time::Duration};

use gpui::{
    AppContext, Context, CursorStyle, Div, InteractiveElement, IntoElement, MouseButton,
    MouseDownEvent, MouseMoveEvent, ParentElement, ResizeEdge, Stateful,
    StatefulInteractiveElement, Styled, Window, div, px, rgb,
};
use x11rb::{
    connection::Connection,
    protocol::xproto::{self, ConnectionExt as _},
    wrapper::ConnectionExt as _,
    xcb_ffi::XCBConnection,
};

use crate::{ControlTooltip, MarkdownViewer, display_path};

include!(concat!(env!("OUT_DIR"), "/net_wm_icon.rs"));

const TITLE_HEIGHT: f32 = 28.0;
const RESIZE_WIDTH: f32 = 4.0;

/// How long we're willing to retry finding our own window in the X11
/// window tree before giving up (see `force_window_chrome`).
const FIND_WINDOW_TIMEOUT: Duration = Duration::from_millis(1000);
const FIND_WINDOW_POLL_INTERVAL: Duration = Duration::from_millis(20);

/// Force the window manager to stop drawing its own title bar, and set our
/// taskbar/alt-tab icon.
///
/// Decorations: `window.request_decorations(WindowDecorations::Client)` is
/// not reliable here: GPUI's X11 backend only honors client-side
/// decorations when the compositor also advertises the GTK
/// `_GTK_FRAME_EXTENTS` hint (see `check_gtk_frame_extents_supported` in
/// gpui's x11 client). WSLg's bundled Weston XWM never advertises that
/// atom, so GPUI silently falls back to server-side decorations and
/// `window.window_decorations()` always reports `Decorations::Server`, even
/// though Weston (and essentially every other X11 window manager) still
/// honors the much older `_MOTIF_WM_HINTS` property.
///
/// Icon: GPUI 0.2.2 never sets `_NET_WM_ICON` on Linux at all, so without
/// this the taskbar/alt-tab switcher shows a generic fallback icon.
///
/// We'd normally set both of these over GPUI's own XCB connection via
/// `raw-window-handle`, but gpui 0.2.2's `X11Window` leaves
/// `HasWindowHandle`/`HasDisplayHandle` as `unimplemented!()` stubs. Instead,
/// we open a second, independent XCB connection and locate our own
/// top-level window by walking the window tree and matching `_NET_WM_PID`
/// against our own PID (which GPUI sets on every window it creates; see
/// `find_window_by_pid`). Since the window manager may not have processed
/// our `MapRequest` yet when this runs, we retry briefly until our window
/// appears.
///
/// Setting the decoration hint alone is not enough: Weston's XWM only
/// re-reads window properties and redraws its decoration frame when it
/// notices a `WM_NAME`/`_NET_WM_NAME` change, so we also re-send the window
/// title as a nudge. That nudge, and the hint change it depends on, must
/// happen on this *same* connection and in this order: the X server applies
/// requests from one connection strictly in the order they were sent, so by
/// the time the title change reaches Weston, our Motif hint change is
/// guaranteed to have already landed. Doing the nudge over GPUI's own
/// (separate) connection instead would race it, since nothing orders two
/// independent connections' requests relative to each other.
pub(super) fn force_window_chrome(title: &str) {
    if let Err(error) = try_force_window_chrome(title) {
        eprintln!("linux_chrome: failed to set window decorations/icon: {error}");
    }
}

fn try_force_window_chrome(title: &str) -> Result<(), Box<dyn std::error::Error>> {
    let (conn, screen_num) = XCBConnection::connect(None)?;
    let root = conn.setup().roots[screen_num].root;
    let pid = std::process::id();

    let net_wm_pid = conn.intern_atom(false, b"_NET_WM_PID")?.reply()?.atom;
    let motif_hints = conn.intern_atom(false, b"_MOTIF_WM_HINTS")?.reply()?.atom;
    let net_wm_name = conn.intern_atom(false, b"_NET_WM_NAME")?.reply()?.atom;
    let utf8_string = conn.intern_atom(false, b"UTF8_STRING")?.reply()?.atom;
    let net_wm_icon = conn.intern_atom(false, b"_NET_WM_ICON")?.reply()?.atom;

    let deadline = std::time::Instant::now() + FIND_WINDOW_TIMEOUT;
    let window_id = loop {
        if let Some(window_id) = find_window_by_pid(&conn, net_wm_pid, root, pid)? {
            break window_id;
        }
        if std::time::Instant::now() >= deadline {
            return Err("timed out waiting to find our own window in the X11 window tree".into());
        }
        std::thread::sleep(FIND_WINDOW_POLL_INTERVAL);
    };

    conn.change_property32(
        xproto::PropMode::REPLACE,
        window_id,
        net_wm_icon,
        xproto::AtomEnum::CARDINAL,
        NET_WM_ICON,
    )?
    .check()?;

    // Layout per Motif's `MwmHints`: [flags, functions, decorations, input_mode, status].
    // `1 << 1` is `MWM_HINTS_DECORATIONS`; `decorations: 0` requests no frame at all.
    let hints: [u32; 5] = [1 << 1, 0, 0, 0, 0];
    conn.change_property32(
        xproto::PropMode::REPLACE,
        window_id,
        motif_hints,
        motif_hints,
        &hints,
    )?
    .check()?;

    // Re-send the title on this same connection, strictly after the hint
    // change above, as the nudge described in `force_window_chrome`'s doc
    // comment.
    conn.change_property8(
        xproto::PropMode::REPLACE,
        window_id,
        xproto::AtomEnum::WM_NAME,
        xproto::AtomEnum::STRING,
        title.as_bytes(),
    )?
    .check()?;
    conn.change_property8(
        xproto::PropMode::REPLACE,
        window_id,
        net_wm_name,
        utf8_string,
        title.as_bytes(),
    )?
    .check()?;
    conn.flush()?;
    Ok(())
}

/// Recursively search the window tree rooted at `start` (depth-limited,
/// breadth-first) for a window whose `_NET_WM_PID` matches `pid`.
///
/// WSLg's bundled Weston XWM does not maintain `_NET_CLIENT_LIST` (it is not
/// in the atom list Weston advertises via `_NET_SUPPORTED`), so we cannot
/// just read the root window's client list. Instead we walk `QueryTree`
/// ourselves. Window managers that reparent clients into decoration "frame"
/// windows (Weston included) put our actual client window — the one with
/// `_NET_WM_PID` set by GPUI — one or two levels below the root, inside the
/// frame, so a shallow search suffices.
fn find_window_by_pid(
    conn: &XCBConnection,
    net_wm_pid: xproto::Atom,
    start: xproto::Window,
    pid: u32,
) -> Result<Option<xproto::Window>, Box<dyn std::error::Error>> {
    const MAX_DEPTH: u32 = 4;

    let mut frontier = vec![start];
    for _ in 0..MAX_DEPTH {
        let mut next_frontier = Vec::new();
        for window in frontier {
            let children = conn.query_tree(window)?.reply()?.children;
            for child in children {
                let has_matching_pid = conn
                    .get_property(false, child, net_wm_pid, xproto::AtomEnum::CARDINAL, 0, 1)?
                    .reply()
                    .ok()
                    .and_then(|reply| reply.value32().and_then(|mut values| values.next()))
                    == Some(pid);
                if has_matching_pid {
                    return Ok(Some(child));
                }
                next_frontier.push(child);
            }
        }
        frontier = next_frontier;
        if frontier.is_empty() {
            break;
        }
    }
    Ok(None)
}

pub(super) fn wrap(
    viewer: Stateful<Div>,
    path: Option<&Path>,
    window: &Window,
    cx: &mut Context<MarkdownViewer>,
) -> Div {
    let frame = div().relative().size_full().flex().flex_col();
    let viewer = viewer.flex_1().min_h(px(0.0));
    if window.is_fullscreen() {
        return frame.child(viewer);
    }

    let title = path.map_or_else(|| "Markdown Viewer".to_owned(), display_path);
    let frame = frame.child(title_bar(title, window, cx)).child(viewer);
    if window.is_maximized() {
        frame
    } else {
        frame.children(resize_handles())
    }
}

fn title_bar(title: String, window: &Window, cx: &mut Context<MarkdownViewer>) -> Div {
    let controls = window.window_controls();
    let mut title_area = div()
        .flex_1()
        .min_w(px(0.0))
        .h_full()
        .flex()
        .items_center()
        .px(px(10.0))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |viewer, event: &MouseDownEvent, window, _| {
                if controls.maximize && event.click_count == 2 {
                    viewer.title_drag_origin = None;
                    window.zoom_window();
                } else {
                    viewer.title_drag_origin = Some(event.position);
                }
            }),
        )
        .on_mouse_move(cx.listener(|viewer, event: &MouseMoveEvent, window, _| {
            if let Some(origin) = viewer.title_drag_origin
                && event.dragging()
                && (f32::from(event.position.x - origin.x).abs() >= 3.0
                    || f32::from(event.position.y - origin.y).abs() >= 3.0)
            {
                viewer.title_drag_origin = None;
                window.start_window_move();
            }
        }))
        .on_mouse_up(
            MouseButton::Left,
            cx.listener(|viewer, _, _, _| viewer.title_drag_origin = None),
        )
        .on_mouse_up_out(
            MouseButton::Left,
            cx.listener(|viewer, _, _, _| viewer.title_drag_origin = None),
        )
        .child(div().min_w(px(0.0)).truncate().child(title));
    if controls.window_menu {
        title_area = title_area.on_mouse_down(MouseButton::Right, |event, window, _| {
            window.show_window_menu(event.position);
        });
    }

    let mut bar = div()
        .h(px(TITLE_HEIGHT))
        .flex_shrink_0()
        .flex()
        .items_center()
        .bg(rgb(0xf5f6f7))
        .border_b_1()
        .border_color(rgb(0xdde1e5))
        .text_color(rgb(0x364251))
        .text_size(px(12.0))
        .child(title_area);
    if controls.minimize {
        bar = bar.child(button("minimize", "Minimize", "−", |window| {
            window.minimize_window();
        }));
    }
    if controls.maximize {
        let (label, maximized) = if window.is_maximized() {
            ("Restore", true)
        } else {
            ("Maximize", false)
        };
        bar = bar.child(button(
            "maximize",
            label,
            maximize_icon(maximized),
            |window| window.zoom_window(),
        ));
    }
    bar.child(button("close", "Close", "×", Window::remove_window))
}

/// Draws the maximize/restore glyph as simple bordered squares, rather than
/// relying on a Unicode character: the available square-ish glyphs (`□`,
/// `❐`, ...) render with a noticeably different weight/size than the plain
/// `−` and `×` text glyphs used for minimize/close in most fonts, so a
/// drawn icon keeps all three visually consistent.
fn maximize_icon(maximized: bool) -> impl IntoElement {
    const SIZE: f32 = 9.0;
    const OFFSET: f32 = 3.0;
    let stroke = rgb(0x364251);
    if maximized {
        div()
            .relative()
            .size(px(SIZE + OFFSET))
            .child(
                div()
                    .absolute()
                    .top(px(0.0))
                    .right(px(0.0))
                    .size(px(SIZE))
                    .border_1()
                    .border_color(stroke),
            )
            .child(
                div()
                    .absolute()
                    .bottom(px(0.0))
                    .left(px(0.0))
                    .size(px(SIZE))
                    .bg(rgb(0xf5f6f7))
                    .border_1()
                    .border_color(stroke),
            )
    } else {
        div().size(px(SIZE)).border_1().border_color(stroke)
    }
}

fn button(
    id: &'static str,
    label: &'static str,
    icon: impl IntoElement,
    action: impl Fn(&mut Window) + 'static,
) -> Stateful<Div> {
    div()
        .id(id)
        .w(px(32.0))
        .h_full()
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(15.0))
        .hover(|style| style.bg(rgb(0xe3e7eb)))
        .tooltip(move |_, cx| cx.new(|_| ControlTooltip(label)).into())
        .on_click(move |_, window, _| action(window))
        .child(icon)
}

/// Edge/corner resize grips. We no longer have a reliable `Tiling` state
/// (see `force_window_chrome`'s doc comment: GPUI believes decorations are
/// server-side, so `window.window_decorations()` never yields
/// `Decorations::Client`), so all edges are always shown except while
/// maximized (handled by the caller).
fn resize_handles() -> impl Iterator<Item = Div> {
    use CursorStyle::{
        ResizeLeftRight, ResizeUpDown, ResizeUpLeftDownRight, ResizeUpRightDownLeft,
    };
    use ResizeEdge::*;

    [
        (TopLeft, -1, -1, ResizeUpLeftDownRight),
        (Top, 0, -1, ResizeUpDown),
        (TopRight, 1, -1, ResizeUpRightDownLeft),
        (Left, -1, 0, ResizeLeftRight),
        (Right, 1, 0, ResizeLeftRight),
        (BottomLeft, -1, 1, ResizeUpRightDownLeft),
        (Bottom, 0, 1, ResizeUpDown),
        (BottomRight, 1, 1, ResizeUpLeftDownRight),
    ]
    .into_iter()
    .map(move |(edge, x, y, cursor)| {
        let grip = px(RESIZE_WIDTH);
        let zero = px(0.0);
        let handle = div().absolute().occlude();
        let handle = match x {
            -1 => handle.left(zero).w(grip),
            1 => handle.right(zero).w(grip),
            _ => handle.left(grip).right(grip),
        };
        let mut handle = match y {
            -1 => handle.top(zero).h(grip),
            1 => handle.bottom(zero).h(grip),
            _ => handle.top(grip).bottom(grip),
        };
        handle.style().mouse_cursor = Some(cursor);
        handle.on_mouse_down(MouseButton::Left, move |_, window, cx| {
            cx.stop_propagation();
            window.start_window_resize(edge);
        })
    })
}
