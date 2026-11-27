# GPUI 0.2.2: hiding the native X11 title bar

see ~/development/testing/gpui/window_decorations

On WSLg, Weston's X11 window manager honors `_MOTIF_WM_HINTS` but does not advertise `_GTK_FRAME_EXTENTS`. Stock GPUI 0.2.2 falls back from client to server decorations before constructing the Motif hint, so a client decoration request still tells the window manager to draw its native title bar.

The [local patch](../patches/gpui-0.2.2-x11-premap-motif.patch) builds the Motif hint from the original request in [`request_decorations`](../vendor/gpui/src/platform/linux/x11/window.rs). A client decoration request can therefore hide native chrome before the window is mapped, while GPUI still falls back internally when client insets are unsupported.

On Linux, the [main window](../src/main.rs) requests `WindowDecorations::Client` through `WindowOptions`, so GPUI writes the hint before mapping. The existing [`set_window_icon`](../src/linux_chrome.rs) helper writes only `_NET_WM_ICON`; it neither rewrites decoration hints nor re-sends the title.

This fix is X11-specific and depends on the window manager honoring `_MOTIF_WM_HINTS`. It does not add client-inset support where `_GTK_FRAME_EXTENTS` is unavailable.

## Recreate the vendored dependency

[`Cargo.toml`](../Cargo.toml) already overrides the crates.io `gpui` dependency with `vendor/gpui`. If you need to recreate that directory, start with a clean GPUI 0.2.2 source tree from your Cargo registry cache. From the repo root, with `vendor/gpui` absent (and assuming one matching registry source directory):

```sh
mkdir -p vendor
cp -a ~/.cargo/registry/src/*/gpui-0.2.2 vendor/gpui
patch --batch --forward --fuzz=0 -d vendor/gpui -p1 \
  < patches/gpui-0.2.2-x11-premap-motif.patch
cargo update -p gpui
cargo tree -p gpui | head -1
cargo run --locked
```

The first line of the tree should show `gpui v0.2.2` with the local `vendor/gpui` path. If the vendored tree is already patched and the lockfile already points to it, skip straight to `cargo run --locked`.
