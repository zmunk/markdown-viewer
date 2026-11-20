use std::{
    ops::Range,
    path::{Path, PathBuf},
    rc::Rc,
    sync::mpsc::{self, Receiver},
    time::{Duration, Instant},
};

use gpui::{
    App, AppContext, Application, ClipboardItem, Context, FocusHandle, FontWeight, HighlightStyle,
    InteractiveElement, KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, ParentElement,
    Pixels, Point, Render, ScrollHandle, StatefulInteractiveElement, Styled, StyledText,
    TextLayout, Window, WindowOptions, div, point, px, rgb,
};
use notify::{RecommendedWatcher, RecursiveMode, Watcher};

mod markdown;

const RELOAD_DELAY: Duration = Duration::from_millis(150);
const LINE_HEIGHT: f32 = 21.0;
const DOCUMENT_PADDING: f32 = 20.0;
const MINIMAP_WIDTH: f32 = 80.0;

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
    minimap_metrics: (f32, f32, f32),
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
            minimap_metrics: (0.0, 0.0, 0.0),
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
                self.selection_anchor = None;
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
        let metrics = self.scroll_metrics();
        if self.minimap_enabled && metrics != self.minimap_metrics {
            self.minimap_metrics = metrics;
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

    fn select_position(&mut self, layouts: &[TextLayout], position: Point<Pixels>, extend: bool) {
        let row = layouts.partition_point(|layout| layout.bounds().bottom() <= position.y);
        let index = match (layouts.get(row), self.document.lines.get(row)) {
            (Some(layout), Some(line)) => {
                let index = layout
                    .index_for_position(position)
                    .unwrap_or_else(|index| index);
                line.range.start + index.min(line.range.len())
            }
            _ => self.document.text.len(),
        };
        if !extend {
            self.selection_anchor = Some(index);
        }
        if let Some(anchor) = self.selection_anchor {
            self.selection = Some((anchor, index));
        }
    }

    fn scroll_metrics(&self) -> (f32, f32, f32) {
        (
            f32::from(self.scroll.bounds().size.height).max(1.0),
            f32::from(self.scroll.max_offset().height),
            -f32::from(self.scroll.offset().y),
        )
    }

    fn scroll_minimap(&mut self, y: f32) {
        let (height, max_offset, _) = self.scroll_metrics();
        let travel = (height - thumb_height(height, max_offset)).max(1.0);
        let top = f32::from(self.scroll.bounds().origin.y);
        let fraction = ((y - top - self.minimap_grab) / travel).clamp(0.0, 1.0);
        self.scroll
            .set_offset(point(px(0.0), px(-fraction * max_offset)));
    }
}

fn thumb_height(height: f32, max_offset: f32) -> f32 {
    (height * height / (height + max_offset)).clamp(12.0_f32.min(height), height)
}

// Keep syntax colors and weights while replacing the background inside the selection.
fn line_highlights(
    range: &Range<usize>,
    highlights: &[(Range<usize>, HighlightStyle)],
    selection: &Range<usize>,
) -> Vec<(Range<usize>, HighlightStyle)> {
    let mut runs = Vec::new();
    let mut push = |start: usize, end: usize, style: Option<HighlightStyle>| {
        let local = |index| index - range.start;
        let lo = start.max(selection.start);
        let hi = end.min(selection.end);
        if lo < hi {
            let mut selected = style.unwrap_or_default();
            selected.background_color = Some(rgb(0xb8d6ff).into());
            if let Some(style) = style.filter(|_| start < lo) {
                runs.push((local(start)..local(lo), style));
            }
            runs.push((local(lo)..local(hi), selected));
            if let Some(style) = style.filter(|_| hi < end) {
                runs.push((local(hi)..local(end), style));
            }
        } else if let Some(style) = style.filter(|_| start < end) {
            runs.push((local(start)..local(end), style));
        }
    };
    let mut cursor = range.start;
    let first = highlights.partition_point(|(highlight, _)| highlight.end <= cursor);
    for (highlight, style) in &highlights[first..] {
        if highlight.start >= range.end {
            break;
        }
        let start = highlight.start.max(range.start);
        let end = highlight.end.min(range.end);
        push(cursor, start, None);
        push(start, end, Some(*style));
        cursor = end;
    }
    push(cursor, range.end, None);
    runs
}

impl Render for MarkdownViewer {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl gpui::IntoElement {
        let selection = self.selection.map_or(0..0, |(a, b)| a.min(b)..a.max(b));
        let mut layouts = Vec::with_capacity(self.document.lines.len());
        let mut rows = div().w_full().flex().flex_col().px(px(DOCUMENT_PADDING));
        for line in &self.document.lines {
            let source = &self.document.text[line.range.clone()];
            let (source, range) = if source.is_empty() {
                // Give blank lines a line box and a visible selection when their newline is selected.
                (" ", line.range.start..line.range.start + 1)
            } else {
                (source, line.range.clone())
            };
            let highlights = line_highlights(&range, &self.document.highlights, &selection);
            let text = StyledText::new(source.to_owned()).with_highlights(highlights);
            layouts.push(text.layout().clone());
            let mut row = div().w_full();
            match line.kind {
                markdown::LineKind::Heading(level) => {
                    let size = [30.0, 26.0, 22.0, 19.0, 17.0, 15.0][level - 1];
                    row = row
                        .text_size(px(size))
                        .line_height(px(size + 8.0))
                        .font_weight(FontWeight::BOLD);
                }
                markdown::LineKind::Code => row = row.bg(rgb(0xe8e8e8)),
                markdown::LineKind::Text => {}
            }
            rows = rows.child(row.child(text));
        }
        let drag_layouts = Rc::new(layouts);
        let click_layouts = drag_layouts.clone();
        let focus = self.focus.clone();
        let (height, max_offset, offset) = self.scroll_metrics();
        let show_minimap = self.minimap_enabled && max_offset > 0.0;
        let mut body = div()
            .flex()
            .flex_row()
            .flex_1()
            .min_h(px(0.0))
            .overflow_hidden();
        let contents = div()
            .id("document-scroll")
            .flex_1()
            .min_w(px(0.0))
            .h_full()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .bg(rgb(0xffffff))
            .font_family("monospace")
            .text_size(px(14.0))
            .line_height(px(LINE_HEIGHT))
            .whitespace_normal()
            .cursor_text()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |viewer, event: &MouseDownEvent, window, cx| {
                    viewer.focus.focus(window);
                    viewer.select_position(&click_layouts, event.position, false);
                    cx.notify();
                }),
            )
            .on_mouse_move(
                cx.listener(move |viewer, event: &MouseMoveEvent, _window, cx| {
                    if event.dragging() && viewer.selection_anchor.is_some() {
                        viewer.select_position(&drag_layouts, event.position, true);
                        cx.notify();
                    }
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|viewer, _, _, _| viewer.selection_anchor = None),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|viewer, _, _, _| viewer.selection_anchor = None),
            )
            .child(rows);
        body = body.child(contents);
        if show_minimap {
            let thumb_height = thumb_height(height, max_offset);
            let thumb_top = (offset / max_offset).clamp(0.0, 1.0) * (height - thumb_height);
            let mut map = div()
                .id("minimap")
                .relative()
                .w(px(MINIMAP_WIDTH))
                .flex_shrink_0()
                .h_full()
                .flex()
                .flex_col()
                .bg(rgb(0xebebeb))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |viewer, event: &MouseDownEvent, _window, cx| {
                        viewer.dragging_minimap = true;
                        let top = f32::from(viewer.scroll.bounds().origin.y);
                        let relative = f32::from(event.position.y) - top;
                        viewer.minimap_grab =
                            if relative >= thumb_top && relative <= thumb_top + thumb_height {
                                relative - thumb_top
                            } else {
                                thumb_height / 2.0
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
                )
                .on_mouse_up_out(
                    MouseButton::Left,
                    cx.listener(|viewer, _, _, _| viewer.dragging_minimap = false),
                );
            let row_height = height / self.document.lines.len().max(1) as f32;
            for (index, line) in self.document.lines.iter().enumerate() {
                if line.range.is_empty() {
                    continue;
                }
                let len = self.document.text[line.range.clone()].chars().count();
                let bar_width = (len as f32 * 0.85).clamp(2.0, MINIMAP_WIDTH);
                map = map.child(
                    div()
                        .absolute()
                        .top(px(index as f32 * row_height))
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
                    .w(px(MINIMAP_WIDTH))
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
            let fallback_title = display_path(&path);
            let view = cx.new(|cx| MarkdownViewer::new(path, cx));
            let viewer = view.read(cx);
            let title = viewer
                .path
                .as_deref()
                .map(display_path)
                .unwrap_or(fallback_title);
            window.set_window_title(&title);
            #[cfg(target_os = "linux")]
            window.set_app_id("markdown-viewer");
            viewer.focus.focus(window);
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
    fn selection_merges_with_inline_styles() {
        let bold = HighlightStyle {
            font_weight: Some(FontWeight::BOLD),
            ..Default::default()
        };
        let runs = line_highlights(&(5..12), &[(7..10, bold)], &(6..9));
        let summary: Vec<_> = runs
            .iter()
            .map(|(range, style)| {
                (
                    range.clone(),
                    style.font_weight.is_some(),
                    style.background_color.is_some(),
                )
            })
            .collect();
        assert_eq!(
            summary,
            vec![(1..2, false, true), (2..4, true, true), (4..5, true, false)]
        );
    }

    #[test]
    fn formats_wsl_paths() {
        assert_eq!(
            display_path(Path::new(r"\\wsl.localhost\Ubuntu\home\user\file.md")),
            "(wsl) ~/file.md"
        );
        assert_eq!(display_path(Path::new("/tmp/file.md")), "/tmp/file.md");
    }
}
