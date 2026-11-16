use std::{
    path::PathBuf,
    sync::mpsc::{self, Receiver},
    time::{Duration, Instant},
};

use eframe::egui;
use notify::{RecommendedWatcher, RecursiveMode, Watcher};

mod markdown;
#[cfg(test)]
use markdown::layout as markdown_layout;

const RELOAD_DELAY: Duration = Duration::from_millis(150);

#[derive(Default)]
struct MarkdownViewer {
    path: Option<PathBuf>,
    text: String,
    error: Option<String>,
    watch_error: Option<String>,
    watcher: Option<RecommendedWatcher>,
    events: Option<Receiver<notify::Result<notify::Event>>>,
    reload_at: Option<Instant>,
    reset_scroll: bool,
    minimap_scroll: Option<f32>,
    minimap_enabled: bool,
    layout_cache: Option<LayoutCache>,
}

struct LayoutCache {
    font: egui::FontId,
    color: egui::Color32,
    job: egui::text::LayoutJob,
    code_rows: Vec<usize>,
    galley: std::sync::Arc<egui::Galley>,
}

fn display_path(path: &std::path::Path) -> String {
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

fn heading_level(line: &str) -> Option<usize> {
    let line = line.trim_end_matches(['\r', '\n']);
    let spaces = line.len() - line.trim_start_matches(' ').len();
    if spaces > 3 {
        return None;
    }
    let line = &line[spaces..];
    let level = line.bytes().take_while(|&byte| byte == b'#').count();
    ((1..=6).contains(&level)
        && (line.len() == level || matches!(line.as_bytes()[level], b' ' | b'\t')))
    .then_some(level)
}

fn minimap(
    ui: &mut egui::Ui,
    rect: egui::Rect,
    galley: &egui::Galley,
    viewport: f32,
    offset: f32,
) -> Option<f32> {
    let response = ui.interact(
        rect,
        ui.scope_id().with("minimap"),
        egui::Sense::click_and_drag(),
    );
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 2.0, egui::Color32::from_gray(235));
    // Use the displayed rows, including empty rows and variable heading heights.
    // Scale width independently so long lines cannot squash the map vertically.
    let y_scale = rect.height() / galley.size().y.max(1.0);
    let x_scale = y_scale.min(0.15);
    let color = egui::Color32::from_gray(170);
    for row in &galley.rows {
        let row_rect = row.rect();
        let bar = egui::Rect::from_center_size(
            egui::pos2(
                rect.left() + row_rect.width() * x_scale * 0.5,
                rect.top() + row_rect.center().y * y_scale,
            ),
            egui::vec2(
                row_rect.width() * x_scale,
                row_rect.height() * y_scale * 0.6,
            ),
        );
        // Empty rows leave their proportional gap; long rows stop at the map edge.
        if bar.is_positive() {
            painter.rect_filled(bar.intersect(rect), 0.0, color);
        }
    }
    let max_offset = (galley.size().y - viewport).max(0.0);
    let thumb_height = (rect.height() * viewport / galley.size().y)
        .clamp(12.0_f32.min(rect.height()), rect.height());
    let travel = rect.height() - thumb_height;
    let thumb_top = rect.top() + travel * offset / max_offset.max(1.0);
    let thumb = egui::Rect::from_min_size(
        egui::pos2(rect.left(), thumb_top),
        egui::vec2(rect.width(), thumb_height),
    );
    painter.rect_filled(
        thumb,
        2.0,
        egui::Color32::from_rgba_unmultiplied(70, 110, 170, 65),
    );
    // Keep the pointer's grab position when dragging the viewport indicator.
    let grab_id = response.id.with("grab");
    if response.is_pointer_button_down_on() {
        if let Some(pointer) = response.interact_pointer_pos() {
            let grab = ui.ctx().data_mut(|data| {
                *data.get_temp_mut_or_insert_with(grab_id, || {
                    if thumb.contains(pointer) {
                        pointer.y - thumb.top()
                    } else {
                        thumb_height / 2.0
                    }
                })
            });
            return Some(
                ((pointer.y - rect.top() - grab) / travel.max(1.0)).clamp(0.0, 1.0) * max_offset,
            );
        }
    } else {
        ui.ctx().data_mut(|data| data.remove::<f32>(grab_id));
    }
    None
}

impl MarkdownViewer {
    fn open(&mut self, path: PathBuf, ctx: &egui::Context) {
        let path = match path.canonicalize() {
            Ok(path) => path,
            Err(error) => {
                self.error = Some(format!("Cannot open {}: {error}", path.display()));
                return;
            }
        };

        // Watch the directory, not the file: editors often replace files on save.
        let (sender, receiver) = mpsc::channel();
        let repaint = ctx.clone();
        let watcher = notify::recommended_watcher(move |event| {
            let _ = sender.send(event);
            repaint.request_repaint();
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

        self.reload_at = None;
        self.path = Some(path);
        self.reload();
        self.reset_scroll = true;
    }

    fn reload(&mut self) {
        let Some(path) = &self.path else { return };
        match std::fs::read_to_string(path) {
            Ok(text) => {
                self.text = text;
                self.layout_cache = None;
                self.error = None;
            }
            Err(error) => {
                self.error = Some(format!("Cannot read {}: {error}", path.display()));
            }
        }
    }

    fn process_events(&mut self, ctx: &egui::Context) {
        if let Some(events) = &self.events {
            while let Ok(event) = events.try_recv() {
                match event {
                    Ok(event) => {
                        // Ignore read/access notifications to avoid reloading in a loop.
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
                    }
                }
            }
        }

        if let Some(deadline) = self.reload_at {
            if Instant::now() >= deadline {
                self.reload_at = None;
                self.reload();
            } else {
                ctx.request_repaint_after(deadline.saturating_duration_since(Instant::now()));
            }
        }
    }
}

impl eframe::App for MarkdownViewer {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.process_events(&ctx);

        egui::Panel::top("menu").show_inside(ui, |ui| {
            egui::containers::menu::MenuBar::new().ui(ui, |ui| {
                ui.menu_button("View", |ui| {
                    if ui.checkbox(&mut self.minimap_enabled, "Minimap").clicked() {
                        ui.close();
                    }
                });
            });
        });

        egui::Frame::new()
            .fill(egui::Color32::WHITE)
            .show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                if let Some(path) = &self.path {
                    ui.colored_label(egui::Color32::from_gray(110), display_path(path));
                }
                for error in [&self.error, &self.watch_error].into_iter().flatten() {
                    ui.colored_label(egui::Color32::LIGHT_RED, error);
                }
            });

        egui::CentralPanel::default().show(ui, |ui| {
            if self.path.is_none() {
                return;
            }
            let font = egui::TextStyle::Monospace.resolve(ui.style());
            let color = ui.visuals().text_color();
            let needs_rebuild = match &self.layout_cache {
                Some(cache) => cache.font != font || cache.color != color,
                None => true,
            };
            if needs_rebuild {
                let (job, code_rows) =
                    markdown::layout_with_code_rows(&self.text, font.clone(), color);
                let galley = ui.fonts_mut(|fonts| fonts.layout_job(job.clone()));
                self.layout_cache = Some(LayoutCache {
                    font,
                    color,
                    job,
                    code_rows,
                    galley,
                });
            }
            let cache = self.layout_cache.as_ref().unwrap();
            let job = &cache.job;
            let code_rows = &cache.code_rows;
            let galley = cache.galley.clone();
            let available = ui.available_rect_before_wrap();
            let show_minimap = self.minimap_enabled && galley.size().y > available.height();
            let mut content_rect = available;
            if show_minimap {
                content_rect.max.x -= 88.0;
            }
            let mut scroll = egui::ScrollArea::both().auto_shrink([false, false]);
            if show_minimap {
                scroll = scroll
                    .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden);
            }
            if let Some(offset) = self.minimap_scroll.take() {
                scroll = scroll.vertical_scroll_offset(offset);
            }
            if self.reset_scroll {
                scroll = scroll.scroll_offset(egui::Vec2::ZERO);
                self.reset_scroll = false;
            }
            let output = ui
                .scope_builder(egui::UiBuilder::new().max_rect(content_rect), |ui| {
                    scroll.show_viewport(ui, |ui, viewport| {
                        let origin = ui.next_widget_position();
                        let width = content_rect.width().max(galley.size().x);
                        // Only paint code-block backgrounds for rows that are actually
                        // visible; the document can contain far more code rows than fit
                        // on screen, and painting all of them every frame is a major
                        // source of scroll lag.
                        for &index in code_rows {
                            if let Some(row) = galley.rows.get(index) {
                                let row_rect = row.rect();
                                if !viewport.intersects(row_rect) {
                                    continue;
                                }
                                ui.painter().rect_filled(
                                    egui::Rect::from_min_max(
                                        origin + egui::vec2(0.0, row_rect.top()),
                                        origin + egui::vec2(width, row_rect.bottom()),
                                    ),
                                    0.0,
                                    egui::Color32::from_gray(232),
                                );
                            }
                        }
                        // An immutable buffer keeps selection/copy without allowing edits.
                        let mut text = job.text.as_str();
                        let mut layouter =
                            |_ui: &egui::Ui, _text: &dyn egui::TextBuffer, _width: f32| {
                                galley.clone()
                            };
                        ui.add(
                            egui::TextEdit::multiline(&mut text)
                                .font(egui::TextStyle::Monospace)
                                .frame(egui::Frame::NONE)
                                .margin(egui::Vec2::ZERO)
                                .desired_rows(1)
                                .desired_width(f32::INFINITY)
                                .layouter(&mut layouter),
                        );
                    })
                })
                .inner;
            if show_minimap {
                let map_rect = egui::Rect::from_min_max(
                    egui::pos2(content_rect.right() + 8.0, available.top()),
                    available.right_bottom(),
                );
                if let Some(offset) = minimap(
                    ui,
                    map_rect,
                    &galley,
                    output.inner_rect.height(),
                    output.state.clamped_offset().y,
                ) {
                    self.minimap_scroll = Some(offset);
                    ui.ctx().request_repaint();
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::{display_path, egui, heading_level, markdown_layout, minimap};
    use std::path::Path;

    #[test]
    fn minimap_uses_displayed_row_geometry() {
        let ctx = egui::Context::default();
        let text = format!(
            "# Title\n\n## Subtitle\nbody\nbody\n```\n# code\n{}\n```\n",
            "x".repeat(1000)
        );
        let map = egui::Rect::from_min_size(egui::pos2(20.0, 20.0), egui::vec2(80.0, 200.0));
        let mut expected = Vec::new();
        let mut color = egui::Color32::BLACK;
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            egui::CentralPanel::default().show(ui, |ui| {
                color = egui::Color32::from_gray(170);
                let job = markdown_layout(&text, egui::FontId::monospace(14.0), color);
                let galley = ui.fonts_mut(|fonts| fonts.layout_job(job));
                let scale = map.height() / galley.size().y;
                for row in &galley.rows {
                    let row = row.rect();
                    if row.width() > 0.0 {
                        expected.push(
                            egui::Rect::from_center_size(
                                egui::pos2(
                                    map.left() + row.width() * scale.min(0.15) * 0.5,
                                    map.top() + row.center().y * scale,
                                ),
                                egui::vec2(
                                    row.width() * scale.min(0.15),
                                    row.height() * scale * 0.6,
                                ),
                            )
                            .intersect(map),
                        );
                    }
                }
                assert_eq!(galley.rows.len(), 8); // Includes blank and trailing rows.
                assert!(galley.rows[0].rect().height() > galley.rows[3].rect().height());
                minimap(ui, map, &galley, 100.0, 0.0);
            });
        });
        // Headless tests intentionally discard texture uploads.
        output.textures_delta.clear();
        let bars: Vec<_> = output
            .shapes
            .iter()
            .filter_map(|shape| {
                if let egui::Shape::Rect(rect) = &shape.shape {
                    (rect.fill == color).then_some(rect.rect)
                } else {
                    None
                }
            })
            .collect();
        assert_eq!(bars, expected);
        assert_eq!(bars.len(), 6); // No missing body or fenced-code rows.
        assert!(bars.iter().any(|bar| bar.right() == map.right()));
    }

    #[test]
    fn minimap_navigation_preserves_grab_offset() {
        let ctx = egui::Context::default();
        let map = egui::Rect::from_min_size(egui::pos2(20.0, 20.0), egui::vec2(80.0, 200.0));
        let text = "body\n".repeat(100);
        let mut height = 0.0;
        let mut frame = |events, offset| {
            let mut requested = None;
            let mut output = ctx.run_ui(
                egui::RawInput {
                    events,
                    ..Default::default()
                },
                |ui| {
                    egui::CentralPanel::default().show(ui, |ui| {
                        let job = markdown_layout(
                            &text,
                            egui::FontId::monospace(14.0),
                            egui::Color32::BLACK,
                        );
                        let galley = ui.fonts_mut(|fonts| fonts.layout_job(job));
                        height = galley.size().y;
                        requested = minimap(ui, map, &galley, 100.0, offset);
                    });
                },
            );
            // No renderer consumes texture uploads in this headless test.
            output.textures_delta.clear();
            (requested, height)
        };
        let (_, height) = frame(Vec::new(), 0.0);
        let max_offset = height - 100.0;
        let thumb_height = (map.height() * 100.0 / height).clamp(12.0, map.height());
        let travel = map.height() - thumb_height;
        let grab = 3.0;
        let pointer = egui::pos2(map.center().x, map.top() + grab);
        let press = |pos, pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        let (requested, _) = frame(
            vec![egui::Event::PointerMoved(pointer), press(pointer, true)],
            0.0,
        );
        assert!(requested.unwrap().abs() < 0.01);
        for fraction in [0.5, 1.0, 0.0] {
            let pointer = egui::pos2(map.center().x, map.top() + travel * fraction + grab);
            let (requested, _) = frame(
                vec![egui::Event::PointerMoved(pointer)],
                max_offset * fraction,
            );
            assert!((requested.unwrap() - max_offset * fraction).abs() < 0.01);
        }
        frame(vec![press(pointer, false)], 0.0);
        let pointer = map.center();
        let (requested, _) = frame(
            vec![egui::Event::PointerMoved(pointer), press(pointer, true)],
            0.0,
        );
        assert!((requested.unwrap() - max_offset * 0.5).abs() < 0.01);
    }

    #[test]
    fn recognizes_atx_headings() {
        for level in 1..=6 {
            assert_eq!(
                heading_level(&format!("{} title\n", "#".repeat(level))),
                Some(level)
            );
        }
        assert_eq!(heading_level("   ## title"), Some(2));
        assert_eq!(heading_level("#"), Some(1));
        for line in ["#hashtag", "####### title", "    # code", "ordinary text"] {
            assert_eq!(heading_level(line), None);
        }
    }

    #[test]
    fn scales_headings_but_not_fenced_code() {
        let text = "# One\n## Two\n### Three\n#### Four\n##### Five\n###### Six\nbody\n```md\n# code\n```\n~~~\n# also code\n~~~\n";
        let job = markdown_layout(text, egui::FontId::monospace(14.0), egui::Color32::BLACK);
        assert_eq!(
            job.text,
            "One\nTwo\nThree\nFour\nFive\nSix\nbody\n# code\n# also code\n"
        );
        let mut sizes: Vec<_> = job
            .sections
            .iter()
            .map(|section| section.format.font_id.size)
            .collect();
        sizes.dedup();
        assert!(sizes[..7].windows(2).all(|pair| pair[0] > pair[1]));
        assert!(sizes[7..].iter().all(|&size| size == 14.0));
    }

    #[test]
    fn hides_heading_markers_only() {
        let text = "   ## Heading ##\n# C#\n#\n#hashtag\n    # code\n";
        let job = markdown_layout(text, egui::FontId::monospace(14.0), egui::Color32::BLACK);
        assert_eq!(job.text, "Heading\nC#\n\n#hashtag\n# code\n");
    }

    #[test]
    fn formats_wsl_paths() {
        for path in [
            r"\\?\UNC\wsl.localhost\Ubuntu\home\ibrahim\development\file.md",
            r"\\wsl.localhost\Ubuntu\home\ibrahim\development\file.md",
            r"\\wsl$\Ubuntu\home\ibrahim\development\file.md",
        ] {
            assert_eq!(display_path(Path::new(path)), "(wsl) ~/development/file.md");
        }
        assert_eq!(
            display_path(Path::new(r"\\wsl.localhost\Ubuntu\etc\hosts")),
            "(wsl) /etc/hosts"
        );
        assert_eq!(
            display_path(Path::new(r"\\wsl.localhost\Ubuntu\home\ibrahim")),
            "(wsl) ~"
        );
    }

    #[test]
    fn preserves_other_paths() {
        for path in [
            r"C:\notes\file.md",
            r"\\server\share\file.md",
            "/tmp/file.md",
        ] {
            assert_eq!(display_path(Path::new(path)), path);
        }
    }
}

fn markdown_icon() -> egui::IconData {
    let mut rgba = vec![0; 64 * 64 * 4];
    for y in 12usize..52 {
        for x in 3usize..61 {
            let border = x < 6 || x >= 58 || y < 15 || y >= 49;
            let m_stems = (21..43).contains(&y) && ((11..16).contains(&x) || (30..35).contains(&x));
            let m_diagonals = (21..35).contains(&y)
                && (x.abs_diff(16 + (y - 21) / 2) < 3 || x.abs_diff(29 - (y - 21) / 2) < 3);
            let arrow = ((21..35).contains(&y) && (44..49).contains(&x))
                || ((33..44).contains(&y) && x.abs_diff(46) <= 43 - y);
            let color = if border || m_stems || m_diagonals || arrow {
                [35, 35, 35, 255]
            } else {
                [250, 249, 246, 255]
            };
            let offset = (y * 64 + x) * 4;
            rgba[offset..offset + 4].copy_from_slice(&color);
        }
    }
    egui::IconData {
        rgba,
        width: 64,
        height: 64,
    }
}

fn main() -> eframe::Result {
    // Configure native graphics logging before starting GUI or watcher threads.
    // SAFETY: environment changes happen at startup, while still single-threaded.
    unsafe {
        if std::env::var_os("EGL_LOG_LEVEL").is_none() {
            std::env::set_var("EGL_LOG_LEVEL", "fatal");
        }
        if std::env::var_os("MESA_LOG_FILE").is_none() {
            let null = if cfg!(windows) { "NUL" } else { "/dev/null" };
            std::env::set_var("MESA_LOG_FILE", null);
        }
    }

    let mut args = std::env::args_os().skip(1);
    let path = match (args.next(), args.next()) {
        (Some(path), None) => PathBuf::from(path),
        _ => {
            eprintln!("Usage: markdown-viewer <file.md>");
            std::process::exit(2);
        }
    };

    eframe::run_native(
        "Markdown Viewer",
        eframe::NativeOptions {
            viewport: egui::ViewportBuilder::default().with_icon(markdown_icon()),
            ..Default::default()
        },
        Box::new(move |creation_context| {
            markdown::install_fonts(&creation_context.egui_ctx);
            let mut visuals = egui::Visuals::light();
            let background = egui::Color32::from_rgb(250, 249, 246);
            visuals.panel_fill = background;
            visuals.window_fill = background;
            creation_context.egui_ctx.set_visuals(visuals);
            let mut viewer = MarkdownViewer {
                minimap_enabled: true,
                ..Default::default()
            };
            viewer.open(path, &creation_context.egui_ctx);
            Ok(Box::new(viewer))
        }),
    )
}
