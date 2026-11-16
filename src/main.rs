use std::{
    path::PathBuf,
    sync::mpsc::{self, Receiver},
    time::{Duration, Instant},
};

use eframe::egui;
use notify::{RecommendedWatcher, RecursiveMode, Watcher};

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
            let mut scroll = egui::ScrollArea::both().auto_shrink([false, false]);
            if self.reset_scroll {
                scroll = scroll.scroll_offset(egui::Vec2::ZERO);
                self.reset_scroll = false;
            }
            scroll.show(ui, |ui| {
                // An immutable text buffer allows selection/copy without editing.
                let mut text = self.text.as_str();
                let mut layouter = |ui: &egui::Ui, text: &dyn egui::TextBuffer, _width: f32| {
                    ui.fonts_mut(|fonts| {
                        fonts.layout_no_wrap(
                            text.as_str().to_owned(),
                            egui::TextStyle::Monospace.resolve(ui.style()),
                            ui.visuals().text_color(),
                        )
                    })
                };
                ui.add(
                    egui::TextEdit::multiline(&mut text)
                        .font(egui::TextStyle::Monospace)
                        .frame(egui::Frame::NONE)
                        .desired_width(f32::INFINITY)
                        .layouter(&mut layouter),
                );
            });
        });
    }
}

#[cfg(test)]
mod tests {
    use super::display_path;
    use std::path::Path;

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
            let mut visuals = egui::Visuals::light();
            let background = egui::Color32::from_rgb(250, 249, 246);
            visuals.panel_fill = background;
            visuals.window_fill = background;
            creation_context.egui_ctx.set_visuals(visuals);
            let mut viewer = MarkdownViewer::default();
            viewer.open(path, &creation_context.egui_ctx);
            Ok(Box::new(viewer))
        }),
    )
}
