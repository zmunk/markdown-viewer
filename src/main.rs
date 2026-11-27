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

#[cfg(target_os = "linux")]
mod linux_chrome;
mod markdown;
#[cfg(target_os = "windows")]
mod window_menu;

#[derive(Clone, Copy, PartialEq, Eq)]
enum FontChoice {
    Monospace,
    JetBrainsMono,
    IbmPlexSans,
    Libron,
}

impl FontChoice {
    const ALL: [Self; 4] = [
        Self::Monospace,
        Self::JetBrainsMono,
        Self::IbmPlexSans,
        Self::Libron,
    ];

    fn family(self) -> &'static str {
        match self {
            Self::Monospace => "monospace",
            Self::JetBrainsMono => "JetBrains Mono",
            Self::IbmPlexSans => "IBM Plex Sans",
            Self::Libron => "Libron H",
        }
    }

    fn menu_label(self, active: Self, installed_fonts: InstalledFonts) -> String {
        let label = if self == Self::Monospace {
            "Monospace"
        } else {
            self.family()
        };
        if self == active {
            format!("✓ {label}")
        } else if !installed_fonts.contains(self) {
            format!("{label} (not installed)")
        } else {
            label.to_owned()
        }
    }
}

#[derive(Clone, Copy)]
struct InstalledFonts([bool; FontChoice::ALL.len()]);

impl InstalledFonts {
    fn from_names(names: &[String]) -> Self {
        Self(FontChoice::ALL.map(|font| {
            font == FontChoice::Monospace
                || names
                    .iter()
                    .any(|name| name.eq_ignore_ascii_case(font.family()))
        }))
    }

    fn contains(self, font: FontChoice) -> bool {
        self.0[font as usize]
    }

    fn startup_font(self) -> FontChoice {
        if self.contains(FontChoice::IbmPlexSans) {
            FontChoice::IbmPlexSans
        } else {
            FontChoice::Monospace
        }
    }

    fn navigate(self, from: FontChoice, backwards: bool) -> FontChoice {
        let count = FontChoice::ALL.len();
        let step = if backwards { count - 1 } else { 1 };
        (1..count)
            .map(|offset| FontChoice::ALL[(from as usize + offset * step) % count])
            .find(|&font| self.contains(font))
            .unwrap_or(from)
    }
}

#[cfg(target_os = "macos")]
gpui::actions!(viewer, [Quit, ToggleMinimap]);

#[cfg(target_os = "macos")]
fn set_view_menu(cx: &App, minimap_enabled: bool) {
    let label = if minimap_enabled {
        "Hide Minimap"
    } else {
        "Show Minimap"
    };
    cx.set_menus(vec![
        gpui::Menu {
            name: "Markdown Viewer".into(),
            items: vec![gpui::MenuItem::action("Quit Markdown Viewer", Quit)],
        },
        gpui::Menu {
            name: "View".into(),
            items: vec![gpui::MenuItem::action(label, ToggleMinimap)],
        },
    ]);
}

const RELOAD_DELAY: Duration = Duration::from_millis(150);
const LINE_HEIGHT: f32 = 21.0;
const TABLE_ROW_HEIGHT: f32 = 30.0;
const DOCUMENT_PADDING: f32 = 200.0;
const DOCUMENT_TOP_PADDING: f32 = 24.0;
const MINIMAP_WIDTH: f32 = 80.0;
const MINIMAP_TOP_INSET: f32 = 12.0;
const MINIMAP_RIGHT_INSET: f32 = 12.0;
const CONTROL_SIZE: f32 = 28.0;
const CONTROL_INSET: f32 = 10.0;
const CONTROL_GAP: f32 = 6.0;
const MINIMAP_BOTTOM_INSET: f32 = CONTROL_INSET + CONTROL_SIZE + CONTROL_GAP;
const FONT_BUTTON_RIGHT: f32 = CONTROL_INSET + CONTROL_SIZE + CONTROL_GAP;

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
    font: FontChoice,
    installed_fonts: InstalledFonts,
    font_menu_open: bool,
    #[cfg(target_os = "linux")]
    title_drag_origin: Option<Point<Pixels>>,
    #[cfg(target_os = "windows")]
    native_menu_test: bool,
    #[cfg(target_os = "windows")]
    native_menu_attached: bool,
    selection: Option<(usize, usize)>,
    selection_anchor: Option<usize>,
    dragging_minimap: bool,
    minimap_grab: f32,
    minimap_metrics: (f32, f32, f32),
}

struct ControlTooltip(&'static str);

impl Render for ControlTooltip {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl gpui::IntoElement {
        div()
            .rounded_md()
            .bg(rgb(0x243447))
            .text_color(rgb(0xffffff))
            .text_size(px(12.0))
            .px_2()
            .py_1()
            .child(self.0)
    }
}

fn floating_button(
    id: &'static str,
    right: f32,
    active: bool,
    tooltip: &'static str,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .absolute()
        .bottom(px(CONTROL_INSET))
        .right(px(right))
        .size(px(CONTROL_SIZE))
        .occlude()
        .flex()
        .items_center()
        .justify_center()
        .rounded_md()
        .border_1()
        .border_color(rgb(0xd0dae5))
        .bg(rgb(if active { 0xe8f0fa } else { 0xffffff }))
        .shadow_sm()
        .cursor_pointer()
        .hover(|style| style.bg(rgb(0xdce9f7)))
        .tooltip(move |_, cx| cx.new(|_| ControlTooltip(tooltip)).into())
}

struct TextSegment {
    range: Range<usize>,
    layout: TextLayout,
}

impl TextSegment {
    fn index_for_position(&self, position: Point<Pixels>) -> usize {
        let index = self
            .layout
            .index_for_position(position)
            .unwrap_or_else(|i| i);
        self.range.start + index.min(self.range.len())
    }
}

enum SelectionRow {
    Line(TextSegment),
    Table(Vec<TextSegment>),
}

impl SelectionRow {
    fn bottom(&self) -> Pixels {
        match self {
            Self::Line(text) => text.layout.bounds().bottom(),
            Self::Table(cells) => {
                cells[0].layout.bounds().bottom() + px((TABLE_ROW_HEIGHT - LINE_HEIGHT) / 2.0)
            }
        }
    }

    fn index_for_position(&self, mut position: Point<Pixels>) -> usize {
        match self {
            Self::Line(text) => text.index_for_position(position),
            Self::Table(cells) => {
                let col = cells.partition_point(|cell| cell.layout.bounds().right() <= position.x);
                if let Some(cell) = cells.get(col) {
                    let bounds = cell.layout.bounds();
                    position.y = position.y.clamp(bounds.top(), bounds.bottom());
                    cell.index_for_position(position)
                } else {
                    cells.last().unwrap().range.end
                }
            }
        }
    }
}

fn display_path(path: &Path) -> String {
    let home = std::env::var_os("HOME");
    display_path_with_home(path, home.as_deref().map(Path::new))
}

fn display_path_with_home(path: &Path, home: Option<&Path>) -> String {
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
    if let Some(home) = home.filter(|home| home.is_absolute() && home.parent().is_some())
        && let Ok(relative) = path.strip_prefix(home)
    {
        return if relative.as_os_str().is_empty() {
            "~".to_owned()
        } else {
            Path::new("~").join(relative).to_string_lossy().into_owned()
        };
    }
    original.into_owned()
}

impl MarkdownViewer {
    fn new(path: PathBuf, installed_fonts: InstalledFonts, cx: &mut Context<Self>) -> Self {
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
            font: installed_fonts.startup_font(),
            installed_fonts,
            font_menu_open: false,
            #[cfg(target_os = "linux")]
            title_drag_origin: None,
            #[cfg(target_os = "windows")]
            native_menu_test: window_menu::test_enabled(),
            #[cfg(target_os = "windows")]
            native_menu_attached: false,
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

    fn toggle_minimap(&mut self, _window: &Window, cx: &mut Context<Self>) {
        self.minimap_enabled = !self.minimap_enabled;
        self.dragging_minimap = false;
        #[cfg(target_os = "macos")]
        set_view_menu(cx, self.minimap_enabled);
        #[cfg(target_os = "windows")]
        if self.native_menu_test
            && let Err(error) = window_menu::update_check(_window, self.minimap_enabled)
        {
            eprintln!("Native menu checkmark: {error}");
        }
        cx.notify();
    }

    fn set_font(&mut self, font: FontChoice, _window: &Window, cx: &mut Context<Self>) {
        if !self.installed_fonts.contains(font) {
            return;
        }
        self.font = font;
        self.font_menu_open = false;
        cx.notify();
    }

    fn uses_native_menu(&self) -> bool {
        #[cfg(target_os = "windows")]
        {
            self.native_menu_attached
        }
        #[cfg(not(target_os = "windows"))]
        {
            cfg!(target_os = "macos")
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

    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = event.keystroke.key.as_str();
        let command = event.keystroke.modifiers.control || event.keystroke.modifiers.platform;
        if !self.uses_native_menu() && event.keystroke.modifiers.alt && key == "f" {
            self.toggle_font_menu(cx);
        } else if self.font_menu_open {
            let choice = self.font;
            match key {
                "escape" => {
                    self.font_menu_open = false;
                    cx.notify();
                }
                "up" | "down" => {
                    self.font = self.installed_fonts.navigate(choice, key == "up");
                    cx.notify();
                }
                "enter" => self.set_font(choice, window, cx),
                _ => {}
            }
        } else if command && key.eq_ignore_ascii_case("a") {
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

    fn toggle_font_menu(&mut self, cx: &mut Context<Self>) {
        self.font_menu_open = !self.font_menu_open;
        cx.notify();
    }

    fn select_position(&mut self, layouts: &[SelectionRow], position: Point<Pixels>, extend: bool) {
        let row = layouts.partition_point(|layout| layout.bottom() <= position.y);
        let index = layouts.get(row).map_or(self.document.text.len(), |layout| {
            layout.index_for_position(position)
        });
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

    fn minimap_y(&self, y: f32) -> f32 {
        y - f32::from(self.scroll.bounds().origin.y) - MINIMAP_TOP_INSET
    }

    fn scroll_minimap(&mut self, y: f32) {
        let (height, max_offset, _) = self.scroll_metrics();
        let track_height = minimap_track_height(height);
        let travel = track_height - thumb_height(track_height, height, max_offset);
        if travel > 0.0 {
            let fraction = ((self.minimap_y(y) - self.minimap_grab) / travel).clamp(0.0, 1.0);
            self.scroll
                .set_offset(point(px(0.0), px(-fraction * max_offset)));
        }
    }
}

fn minimap_track_height(viewport_height: f32) -> f32 {
    (viewport_height - MINIMAP_TOP_INSET - MINIMAP_BOTTOM_INSET).max(0.0)
}

fn thumb_height(track_height: f32, viewport_height: f32, max_offset: f32) -> f32 {
    (track_height * viewport_height / (viewport_height + max_offset))
        .clamp(12.0_f32.min(track_height), track_height)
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

fn render_table(
    id: usize,
    table: &markdown::Table,
    document: &markdown::Document,
    selection: &Range<usize>,
    layouts: &mut Vec<SelectionRow>,
) -> gpui::Stateful<gpui::Div> {
    let grid_color = rgb(0xd5dbe3);
    let mut grid = div()
        .flex()
        .flex_shrink_0()
        .border_1()
        .border_color(grid_color);
    let mut cell_layouts: Vec<_> = table
        .rows
        .iter()
        .map(|_| Vec::with_capacity(table.alignments.len()))
        .collect();
    // Let each column take the width of its widest shaped cell, including font fallback.
    for (col, alignment) in table.alignments.iter().enumerate() {
        let mut column = div().flex().flex_col().flex_shrink_0();
        if col + 1 < table.alignments.len() {
            column = column.border_r_1().border_color(grid_color);
        }
        for (row, ranges) in table.rows.iter().enumerate() {
            let range = ranges[col].clone();
            let source = if range.is_empty() {
                " "
            } else {
                &document.text[range.clone()]
            };
            let highlights = line_highlights(&range, &document.highlights, selection);
            let text = StyledText::new(source.to_owned()).with_highlights(highlights);
            cell_layouts[row].push(TextSegment {
                range,
                layout: text.layout().clone(),
            });
            let mut cell = div()
                .flex()
                .items_center()
                .h(px(TABLE_ROW_HEIGHT))
                .px(px(10.0))
                .whitespace_nowrap();
            cell = match alignment {
                markdown::Alignment::Left => cell.justify_start(),
                markdown::Alignment::Center => cell.justify_center(),
                markdown::Alignment::Right => cell.justify_end(),
            };
            if row + 1 < table.rows.len() {
                cell = cell.border_b_1().border_color(grid_color);
            }
            if row == 0 {
                cell = cell.bg(rgb(0xeaf0f6));
            } else if row % 2 == 0 {
                cell = cell.bg(rgb(0xf7f9fb));
            }
            column = column.child(cell.child(text));
        }
        grid = grid.child(column);
    }
    layouts.extend(cell_layouts.into_iter().map(SelectionRow::Table));
    let mut scroll = div()
        .id(("table", id))
        .w_full()
        .flex()
        .overflow_x_scroll()
        .child(grid);
    scroll.style().restrict_scroll_to_axis = Some(true);
    scroll
}

impl Render for MarkdownViewer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl gpui::IntoElement {
        let selection = self.selection.map_or(0..0, |(a, b)| a.min(b)..a.max(b));
        let mut layouts = Vec::with_capacity(self.document.lines.len());
        let (height, max_offset, offset) = self.scroll_metrics();
        let track_height = minimap_track_height(height);
        let show_minimap = self.minimap_enabled && max_offset > 0.0 && track_height > 12.0;
        let width = f32::from(window.viewport_size().width);
        // Keep room for text and tables in narrow windows.
        let padding = ((width - MINIMAP_WIDTH - MINIMAP_RIGHT_INSET - 360.0) / 2.0)
            .clamp(20.0, DOCUMENT_PADDING);
        let mut rows = div()
            .w_full()
            .flex()
            .flex_col()
            .px(px(padding))
            .pt(px(DOCUMENT_TOP_PADDING))
            .pb(px(80.0));
        let mut lines = self.document.lines.iter();
        while let Some(line) = lines.next() {
            if let markdown::LineKind::Table(id) = line.kind {
                let table = &self.document.tables[id];
                rows = rows.child(render_table(
                    id,
                    table,
                    &self.document,
                    &selection,
                    &mut layouts,
                ));
                for _ in 1..table.rows.len() {
                    lines.next();
                }
                continue;
            }
            let source = &self.document.text[line.range.clone()];
            let (source, range) = if source.is_empty() {
                // Give blank lines a line box and a visible selection when their newline is selected.
                (" ", line.range.start..line.range.start + 1)
            } else {
                (source, line.range.clone())
            };
            let highlights = line_highlights(&range, &self.document.highlights, &selection);
            let text = StyledText::new(source.to_owned()).with_highlights(highlights);
            layouts.push(SelectionRow::Line(TextSegment {
                range: line.range.clone(),
                layout: text.layout().clone(),
            }));
            let mut row = div().w_full();
            match line.kind {
                markdown::LineKind::Heading(level) => {
                    let size = [30.0, 26.0, 22.0, 19.0, 17.0, 15.0][level - 1];
                    row = row
                        .text_size(px(size))
                        .line_height(px(size + 8.0))
                        .font_weight(FontWeight::BOLD);
                }
                markdown::LineKind::Code => row = row.px(px(8.0)).bg(rgb(0xe8e8e8)),
                markdown::LineKind::Text => {}
                markdown::LineKind::Table(_) => unreachable!(),
            }
            rows = rows.child(row.child(text));
        }
        let drag_layouts = Rc::new(layouts);
        let click_layouts = drag_layouts.clone();
        let focus = self.focus.clone();
        let mut body = div()
            .flex()
            .flex_row()
            .flex_1()
            .min_h(px(0.0))
            .overflow_hidden();
        let mut contents = div()
            .id("document-scroll")
            .flex_1()
            .min_w(px(0.0))
            .h_full()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .bg(rgb(0xffffff))
            .font_family(self.font.family())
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
        contents.style().restrict_scroll_to_axis = Some(true);
        body = body.child(contents);
        if show_minimap {
            let thumb_height = thumb_height(track_height, height, max_offset);
            let thumb_top = (offset / max_offset).clamp(0.0, 1.0) * (track_height - thumb_height);
            let mut map = div()
                .id("minimap")
                .relative()
                .w(px(MINIMAP_WIDTH))
                .flex_shrink_0()
                .mt(px(MINIMAP_TOP_INSET))
                .mb(px(MINIMAP_BOTTOM_INSET))
                .mr(px(MINIMAP_RIGHT_INSET))
                .flex()
                .flex_col()
                .overflow_hidden()
                .bg(rgb(0xebebeb))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |viewer, event: &MouseDownEvent, _window, cx| {
                        viewer.dragging_minimap = true;
                        let relative = viewer.minimap_y(f32::from(event.position.y));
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
            let row_height = track_height / self.document.lines.len().max(1) as f32;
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
        for error in [&self.error, &self.watch_error].into_iter().flatten() {
            header = header.child(div().text_color(rgb(0xbb3333)).child(error.clone()));
        }
        let viewer = div()
            .id("viewer")
            .track_focus(&focus)
            .on_key_down(cx.listener(Self::on_key))
            .relative()
            .flex()
            .flex_col()
            .size_full()
            .bg(rgb(0xfaf9f6));
        #[cfg(target_os = "macos")]
        let viewer = viewer.on_action(cx.listener(|viewer, _: &ToggleMinimap, window, cx| {
            viewer.toggle_minimap(window, cx);
        }));
        let mut viewer = viewer;
        let (label, icon_color, icon_background) = if self.minimap_enabled {
            ("Hide minimap", 0x245b91, 0x7da5cb)
        } else {
            ("Show minimap", 0x52647a, 0xdce2ea)
        };
        let minimap_button =
            floating_button("minimap-toggle", CONTROL_INSET, self.minimap_enabled, label)
                .on_click(cx.listener(|viewer, _, window, cx| {
                    viewer.focus.focus(window);
                    viewer.toggle_minimap(window, cx);
                }))
                .child(
                    div()
                        .flex()
                        .overflow_hidden()
                        .w(px(16.0))
                        .h(px(13.0))
                        .rounded_sm()
                        .border_1()
                        .border_color(rgb(icon_color))
                        .child(div().flex_1().bg(rgb(0xffffff)))
                        .child(div().w(px(4.0)).bg(rgb(icon_background))),
                );
        viewer = viewer.child(header).child(body).child(minimap_button);
        if self.font_menu_open {
            let selected = self.font;
            let mut menu = div()
                .absolute()
                .bottom(px(FONT_BUTTON_RIGHT))
                .right(px(FONT_BUTTON_RIGHT))
                .occlude()
                .bg(rgb(0xffffff))
                .border_1()
                .border_color(rgb(0xd0dae5))
                .shadow_sm();
            for choice in FontChoice::ALL {
                let mut item = div()
                    .id(choice.family())
                    .px_2()
                    .py_1()
                    .child(choice.menu_label(self.font, self.installed_fonts));
                if self.installed_fonts.contains(choice) {
                    if selected == choice {
                        item = item.bg(rgb(0xe4e8ef));
                    }
                    item = item
                        .hover(|style| style.bg(rgb(0xe4e8ef)))
                        .on_click(cx.listener(move |viewer, _, window, cx| {
                            viewer.set_font(choice, window, cx);
                        }));
                } else {
                    item = item.text_color(rgb(0x777777));
                }
                menu = menu.child(item);
            }
            viewer = viewer.child(
                div()
                    .absolute()
                    .inset_0()
                    .child(
                        div()
                            .id("view-menu-backdrop")
                            .absolute()
                            .inset_0()
                            .occlude()
                            .on_click(cx.listener(|viewer, _, _, cx| {
                                viewer.font_menu_open = false;
                                cx.notify();
                            })),
                    )
                    .child(menu),
            );
        }
        let font_button_open = self.font_menu_open;
        let viewer = viewer.child(
            floating_button(
                "font-toggle",
                FONT_BUTTON_RIGHT,
                font_button_open,
                "Choose font",
            )
            .on_click(cx.listener(|viewer, _, window, cx| {
                viewer.focus.focus(window);
                viewer.toggle_font_menu(cx);
            }))
            .text_color(rgb(if font_button_open { 0x245b91 } else { 0x52647a }))
            .text_size(px(13.0))
            .font_weight(FontWeight::BOLD)
            .child("Aa"),
        );
        #[cfg(target_os = "linux")]
        let viewer = linux_chrome::wrap(viewer, self.path.as_deref(), window, cx);
        viewer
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
        let installed_fonts = InstalledFonts::from_names(&cx.text_system().all_font_names());
        #[cfg(target_os = "macos")]
        {
            cx.on_action(|_: &Quit, cx| cx.quit());
            set_view_menu(cx, true);
        }
        let options = WindowOptions {
            #[cfg(target_os = "linux")]
            window_decorations: Some(gpui::WindowDecorations::Client),
            ..WindowOptions::default()
        };
        if let Err(error) = cx.open_window(options, |window, cx| {
            let fallback_title = display_path(&path);
            let view = cx.new(|cx| MarkdownViewer::new(path, installed_fonts, cx));
            let viewer = view.read(cx);
            let title = viewer
                .path
                .as_deref()
                .map(display_path)
                .unwrap_or(fallback_title);
            window.set_window_title(&title);
            #[cfg(target_os = "linux")]
            {
                window.set_app_id("markdown-viewer");
                linux_chrome::set_window_icon();
            }
            viewer.focus.focus(window);
            #[cfg(target_os = "windows")]
            if viewer.native_menu_test {
                window_menu::log_layout(window, "before attachment");
                match window_menu::install(window, viewer.minimap_enabled) {
                    Ok(events) => {
                        let weak = view.downgrade();
                        window
                            .spawn(cx, async move |cx| {
                                while let Ok(event) = events.recv().await {
                                    let result = cx.update(|window, cx| match event {
                                        window_menu::Event::ToggleMinimap => {
                                            let _ = weak.update(cx, |viewer, cx| {
                                                viewer.toggle_minimap(window, cx);
                                            });
                                        }
                                        window_menu::Event::Attached => {
                                            let _ = weak.update(cx, |viewer, cx| {
                                                viewer.native_menu_attached = true;
                                                cx.notify();
                                            });
                                        }
                                        window_menu::Event::Layout(stage) => {
                                            window_menu::log_layout(window, stage);
                                        }
                                        window_menu::Event::Diagnostic(api, result) => {
                                            eprintln!("Native menu {api}: {result:?}");
                                        }
                                    });
                                    if result.is_err() {
                                        break;
                                    }
                                }
                            })
                            .detach();
                    }
                    Err(error) => eprintln!("Cannot schedule native menu attachment: {error}"),
                }
            }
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

    #[cfg(unix)]
    #[test]
    fn abbreviates_home_directory_in_display_paths() {
        let home = Some(Path::new("/home/ibrahim"));
        assert_eq!(
            display_path_with_home(Path::new("/home/ibrahim"), home),
            "~"
        );
        assert_eq!(
            display_path_with_home(Path::new("/home/ibrahim/docs/file.md"), home),
            "~/docs/file.md"
        );
        assert_eq!(
            display_path_with_home(Path::new("/home/ibrahim2/file.md"), home),
            "/home/ibrahim2/file.md"
        );
    }

    #[test]
    fn formats_wsl_paths() {
        assert_eq!(
            display_path(Path::new(r"\\wsl.localhost\Ubuntu\home\user\file.md")),
            "(wsl) ~/file.md"
        );
        assert_eq!(
            display_path_with_home(Path::new("/tmp/file.md"), None),
            "/tmp/file.md"
        );
    }
}
