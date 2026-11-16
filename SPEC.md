# Markdown Viewer — V1

A minimal Rust desktop GUI that displays one Markdown file as raw text.

## Features
- Open one `.md` file from a required CLI argument: `markdown-viewer <file.md>`.
- Print usage and exit if exactly one file argument is not provided.
- Display its contents verbatim in a read-only, monospace view with vertical and horizontal scrolling.
- Select text and copy it with Ctrl+C.
- Display WSL UNC paths as `(wsl) ~/...` for home directories, without a separator below the filepath.
- Automatically reload when the file changes, including replacement by an editor's atomic save.
- Preserve scroll position on reload where possible.
- Show a simple error when opening or reloading fails; retain the last successfully loaded contents.

## Dependencies
- `eframe` / `egui`: window, text display, scrolling.
- `notify`: file-change monitoring.
- Rust standard library: UTF-8 file reading.

## Out of Scope
Markdown formatting or parsing, editing, clickable links, tabs, sidebars, and settings.

## Acceptance
Open a UTF-8 `.md` file, scroll through its raw contents, then save changes externally and see them appear without reopening the file.
