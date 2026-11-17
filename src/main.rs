use std::{
    path::{Path, PathBuf},
    sync::mpsc::{self, Receiver},
    time::{Duration, Instant},
};

use gpui::{
    App, AppContext, Application, ClipboardItem, Context, FocusHandle, InteractiveElement,
    KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, ParentElement, Render, ScrollHandle,
    StatefulInteractiveElement, Styled, StyledText, Window, WindowOptions, div, point, px, rgb,
};
use notify::{RecommendedWatcher, RecursiveMode, Watcher};

mod markdown;

const RELOAD_DELAY: Duration = Duration::from_millis(150);
const LINE_HEIGHT: f32 = 21.0;

struct MarkdownViewer {
    path: Option<PathBuf>,
    document: markdown::Document,
    error: Option<String>,
    watch_error: Option<String>,
    watcher: Option<RecommendedWatcher>,
    events: Option<Receiver<notify::Result<notify::Event>>>,
    reload_at: Option<Instant>,
    scroll: ScrollHandle,
    focus: FocusHandle,
    minimap_enabled: bool,
    selection: Option<(usize, usize)>,
    selection_anchor: Option<usize>,
    dragging_minimap: bool,
    minimap_grab: f32,
}

fn display_path(path: &Path) -> String {
    let original = path.to_string_lossy();
    let normalized = original.replace('\\', "/");
    let unc = normalized
        .strip_prefix("//?/UNC/")
        .or_else(|| normalized.strip_prefix("//"));
    if let Some((server, rest)) = unc.and_then(|unc| unc.split_once('/')) {
        if server.eq_ignore_ascii_case("wsl.localhost") || server.eq_ignore_ascii_case("wsl$") {
            if let Some((_, linux_path)) = rest.split_once('/') {
                if let Some(home) = linux_path.strip_prefix("home/") {
                    let (user, relative) = home.split_once('/').unwrap_or((home, ""));
                    if !user.is_empty() {
                        return if relative.is_empty() {
                            "(wsl) ~".to_owned()
                        } else {
                            format!("(wsl) ~/{relative}")
                        };
                    }
                }
                return format!("(wsl) /{linux_path}");
            }
        }
    }
    original.into_owned()
}

impl MarkdownViewer {
    fn new(path: PathBuf, cx: &mut Context<Self>) -> Self {
        let mut viewer = Self {
            path: None,
            document: markdown::Document::default(),
            error: None,
            watch_error: None,
            watcher: None,
            events: None,
            reload_at: None,
            scroll: ScrollHandle::new(),
            focus: cx.focus_handle(),
            minimap_enabled: true,
            selection: None,
            selection_anchor: None,
            dragging_minimap: false,
            minimap_grab: 0.0,
        };
        viewer.open(path);
        // The watcher callback only sends events; GPUI is updated on its own thread.
        cx.spawn(async move |weak, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(75))
                    .await;
                if weak
                    .update(cx, |viewer, cx| viewer.process_events(cx))
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        viewer
    }

    fn open(&mut self, path: PathBuf) {
        let path = match path.canonicalize() {
            Ok(path) => path,
            Err(error) => {
                self.error = Some(format!("Cannot open {}: {error}", path.display()));
                return;
            }
        };
        let (sender, receiver) = mpsc::channel();
        let watcher = notify::recommended_watcher(move |event| {
            let _ = sender.send(event);
        })
        .and_then(|mut watcher| {
            watcher.watch(
                path.parent().expect("file has a parent"),
                RecursiveMode::NonRecursive,
            )?;
            Ok(watcher)
        });
        match watcher {
            Ok(watcher) => {
                self.watcher = Some(watcher);
                self.events = Some(receiver);
                self.watch_error = None;
            }
            Err(error) => {
                self.watcher = None;
                self.events = None;
                self.watch_error = Some(format!("Auto-refresh unavailable: {error}"));
            }
        }
        self.path = Some(path);
        self.reload();
        self.scroll.set_offset(point(px(0.0), px(0.0)));
    }

    fn reload(&mut self) {
        let Some(path) = &self.path else { return };
        match std::fs::read_to_string(path) {
            Ok(text) => {
                self.document = markdown::layout(&text);
                self.selection = None;
                self.error = None;
            }
            Err(error) => self.error = Some(format!("Cannot read {}: {error}", path.display())),
        }
    }

    fn process_events(&mut self, cx: &mut Context<Self>) {
        let mut changed = false;
        if let Some(events) = &self.events {
            while let Ok(event) = events.try_recv() {
                match event {
                    Ok(event) => {
                        if matches!(event.kind, notify::EventKind::Access(_)) {
                            continue;
                        }
                        if event.need_rescan()
                            || event.paths.is_empty()
                            || event
                                .paths
                                .iter()
                                .any(|path| Some(path) == self.path.as_ref())
                        {
                            self.reload_at = Some(Instant::now() + RELOAD_DELAY);
                        }
                    }
                    Err(error) => {
                        self.watch_error = Some(format!("File watcher error: {error}"));
                        changed = true;
                    }
                }
            }
        }
        if self
            .reload_at
            .is_some_and(|deadline| Instant::now() >= deadline)
        {
            self.reload_at = None;
            self.reload();
            changed = true;
        }
        if changed {
            cx.notify();
        }
    }

    fn on_key(&mut self, event: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let key = event.keystroke.key.as_str();
        let command = event.keystroke.modifiers.control || event.keystroke.modifiers.platform;
        if command && key.eq_ignore_ascii_case("a") {
            self.selection = Some((0, self.document.text.len()));
            cx.notify();
        } else if command && key.eq_ignore_ascii_case("c") {
            if let Some((a, b)) = self.selection {
                let (start, end) = (a.min(b), a.max(b));
                if let Some(text) = self.document.text.get(start..end) {
                    cx.write_to_clipboard(ClipboardItem::new_string(text.to_owned()));
                }
            }
        }
    }

    fn select_position(&mut self, position: gpui::Point<gpui::Pixels>, extend: bool) {
        let bounds = self.scroll.bounds();
        let offset = self.scroll.offset();
        let x = ((f32::from(position.x - bounds.origin.x - offset.x)) / 8.4).max(0.0) as usize;
        let y =
            ((f32::from(position.y - bounds.origin.y - offset.y)) / LINE_HEIGHT).max(0.0) as usize;
        let mut index = 0;
        for line in self.document.text.split_inclusive('\n').take(y) {
            index += line.len();
        }
        if let Some(line) = self.document.text.get(index..) {
            let line = line.split('\n').next().unwrap_or("");
            index += line
                .char_indices()
                .nth(x)
                .map_or(line.len(), |(byte, _)| byte);
        }
        if !extend {
            self.selection_anchor = Some(index);
        }
        self.selection = Some((self.selection_anchor.unwrap_or(index), index));
    }

    fn scroll_minimap(&mut self, y: f32) {
        let bounds = self.scroll.bounds();
        let height = f32::from(bounds.size.height).max(1.0);
        let content = (self.document.lines.len().max(1) as f32 * LINE_HEIGHT).max(height);
        let max_offset = content - height;
        let thumb = (height * height / content).clamp(12.0_f32.min(height), height);
        let travel = (height - thumb).max(1.0);
        let fraction =
            ((y - f32::from(bounds.origin.y) - self.minimap_grab) / travel).clamp(0.0, 1.0);
        let offset = self.scroll.offset();
        self.scroll
            .set_offset(point(offset.x, px(-fraction * max_offset)));
    }
}

impl Render for MarkdownViewer {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl gpui::IntoElement {
        let highlights = self.document.highlights.clone();
        let text = StyledText::new(self.document.text.clone()).with_highlights(highlights);
        let scroll = self.scroll.clone();
        let focus = self.focus.clone();
        let show_minimap = self.minimap_enabled
            && self.document.lines.len() as f32 * LINE_HEIGHT
                > f32::from(scroll.bounds().size.height).max(1.0);
        let mut body = div().flex().flex_row().flex_1().overflow_hidden();
        let contents = div()
            .id("document-scroll")
            .flex_1()
            .h_full()
            .overflow_scroll()
            .track_scroll(&scroll)
            .bg(rgb(0xffffff))
            .font_family("monospace")
            .text_size(px(14.0))
            .line_height(px(LINE_HEIGHT))
            .whitespace_nowrap()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|viewer, event: &MouseDownEvent, window, cx| {
                    viewer.focus.focus(window);
                    viewer.select_position(event.position, false);
                    cx.notify();
                }),
            )
            .on_mouse_move(cx.listener(|viewer, event: &MouseMoveEvent, _window, cx| {
                if event.dragging() {
                    viewer.select_position(event.position, true);
                    cx.notify();
                }
            }))
            .child(text);
        body = body.child(contents);
        if show_minimap {
            let height = f32::from(scroll.bounds().size.height).max(1.0);
            let content = (self.document.lines.len().max(1) as f32 * LINE_HEIGHT).max(height);
            let thumb_height = (height * height / content).clamp(12.0_f32.min(height), height);
            let thumb_top = (-f32::from(scroll.offset().y) / (content - height).max(1.0))
                * (height - thumb_height);
            let mut map = div()
                .id("minimap")
                .relative()
                .w(px(80.0))
                .h_full()
                .flex()
                .flex_col()
                .bg(rgb(0xebebeb))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |viewer, event: &MouseDownEvent, _window, cx| {
                        viewer.dragging_minimap = true;
                        let top = f32::from(viewer.scroll.bounds().origin.y);
                        let offset = -f32::from(viewer.scroll.offset().y);
                        let content =
                            (viewer.document.lines.len().max(1) as f32 * LINE_HEIGHT).max(height);
                        let thumb = (height * height / content).clamp(12.0_f32.min(height), height);
                        let thumb_top = offset / (content - height).max(1.0) * (height - thumb);
                        let relative = f32::from(event.position.y) - top;
                        viewer.minimap_grab =
                            if relative >= thumb_top && relative <= thumb_top + thumb {
                                relative - thumb_top
                            } else {
                                thumb / 2.0
                            };
                        viewer.scroll_minimap(f32::from(event.position.y));
                        cx.notify();
                    }),
                )
                .on_mouse_move(cx.listener(|viewer, event: &MouseMoveEvent, _window, cx| {
                    if viewer.dragging_minimap && event.dragging() {
                        viewer.scroll_minimap(f32::from(event.position.y));
                        cx.notify();
                    }
                }))
                .on_mouse_up(
                    MouseButton::Left,
                    cx.listener(|viewer, _, _, _| {
                        viewer.dragging_minimap = false;
                    }),
                );
            let row_fraction = (height / content).min(1.0);
            for (index, line) in self.document.lines.iter().enumerate() {
                if line.is_empty() {
                    continue;
                }
                let bar_width = (line.chars().count() as f32 * 0.85).clamp(2.0, 80.0);
                map = map.child(
                    div()
                        .absolute()
                        .top(px(index as f32 * LINE_HEIGHT * row_fraction))
                        .left(px(0.0))
                        .w(px(bar_width))
                        .h(px(2.0))
                        .bg(rgb(0xaaaaaa)),
                );
            }
            map = map.child(
                div()
                    .absolute()
                    .top(px(thumb_top))
                    .left(px(0.0))
                    .w(px(80.0))
                    .h(px(thumb_height))
                    .bg(gpui::rgba(0x466eaa55)),
            );
            body = body.child(map);
        }
        let mut header = div()
            .flex()
            .flex_col()
            .bg(rgb(0xffffff))
            .text_size(px(12.0));
        if let Some(path) = &self.path {
            header = header.child(div().text_color(rgb(0x777777)).child(display_path(path)));
        }
        for error in [&self.error, &self.watch_error].into_iter().flatten() {
            header = header.child(div().text_color(rgb(0xbb3333)).child(error.clone()));
        }
        div()
            .id("viewer")
            .track_focus(&focus)
            .on_key_down(cx.listener(Self::on_key))
            .flex()
            .flex_col()
            .size_full()
            .bg(rgb(0xfaf9f6))
            .child(
                div().h(px(32.0)).flex().items_center().child(
                    div()
                        .id("toggle-minimap")
                        .px_2()
                        .on_click(cx.listener(|viewer, _, _, cx| {
                            viewer.minimap_enabled = !viewer.minimap_enabled;
                            cx.notify();
                        }))
                        .child(if self.minimap_enabled {
                            "View · Minimap ✓"
                        } else {
                            "View · Minimap"
                        }),
                ),
            )
            .child(header)
            .child(body)
    }
}

fn main() {
    let mut args = std::env::args_os().skip(1);
    let path = match (args.next(), args.next()) {
        (Some(path), None) => PathBuf::from(path),
        _ => {
            eprintln!("Usage: markdown-viewer <file.md>");
            std::process::exit(2);
        }
    };
    Application::new().run(move |cx: &mut App| {
        if let Err(error) = cx.open_window(WindowOptions::default(), |window, cx| {
            window.set_window_title("Markdown Viewer");
            let view = cx.new(|cx| MarkdownViewer::new(path, cx));
            view.read(cx).focus.focus(window);
            view
        }) {
            eprintln!("Cannot open window: {error}");
            cx.quit();
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn formats_wsl_paths() {
        assert_eq!(
            display_path(Path::new(r"\\wsl.localhost\Ubuntu\home\user\file.md")),
            "(wsl) ~/file.md"
        );
        assert_eq!(display_path(Path::new("/tmp/file.md")), "/tmp/file.md");
    }
}
