use std::{env, fmt::Write as _, fs, path::PathBuf};

use resvg::{tiny_skia, usvg};

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=resources/markdown-viewer.svg");
    println!("cargo:rerun-if-changed=resources/windows/manifest.xml");

    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR"));

    if target_os == "windows" {
        #[cfg(windows)]
        embed_manifest::embed_manifest(embed_manifest::new_manifest(
            "resources/windows/manifest.xml",
        ))
        .expect("Failed to embed Windows manifest");

        let icon = out.join("markdown.ico");
        let resource = out.join("markdown.rc");
        fs::write(&icon, markdown_ico()).expect("Failed to write Markdown icon");
        let icon_path = icon.to_string_lossy().replace('\\', "/");
        fs::write(&resource, format!("1 ICON \"{icon_path}\"\n"))
            .expect("Failed to write resource script");
        embed_resource::compile(&resource, embed_resource::NONE)
            .manifest_required()
            .expect("Failed to embed Markdown icon");
    }

    if target_os == "linux" {
        fs::write(out.join("net_wm_icon.rs"), net_wm_icon_source())
            .expect("Failed to write _NET_WM_ICON data");
    }
}

fn load_icon_tree() -> usvg::Tree {
    let svg = include_bytes!("resources/markdown-viewer.svg");
    usvg::Tree::from_data(svg, &usvg::Options::default())
        .expect("Failed to parse Markdown icon SVG")
}

/// Renders the Markdown icon SVG into a square RGBA pixmap of the given
/// edge length, centering and uniformly scaling it to fit.
fn rasterize_icon(tree: &usvg::Tree, size: u32) -> tiny_skia::Pixmap {
    let width = tree.size().width();
    let height = tree.size().height();
    let mut pixmap = tiny_skia::Pixmap::new(size, size).expect("Invalid icon size");
    let edge = size as f32;
    let scale = edge / width.max(height);
    let transform = tiny_skia::Transform::from_row(
        scale,
        0.0,
        0.0,
        scale,
        (edge - width * scale) / 2.0,
        (edge - height * scale) / 2.0,
    );
    resvg::render(tree, transform, &mut pixmap.as_mut());
    pixmap
}

fn markdown_ico() -> Vec<u8> {
    const SIZES: [u32; 9] = [16, 20, 24, 32, 40, 48, 64, 128, 256];
    let tree = load_icon_tree();
    let mut ico = vec![0, 0, 1, 0, SIZES.len() as u8, 0];
    let mut images = Vec::new();
    for size in SIZES {
        let pixmap = rasterize_icon(&tree, size);
        let png = pixmap
            .encode_png()
            .expect("Failed to encode Markdown icon PNG");

        // ICO directory entries use zero to represent a 256-pixel dimension.
        let dimension = if size == 256 { 0 } else { size as u8 };
        ico.extend([dimension, dimension, 0, 0, 1, 0, 32, 0]);
        ico.extend((png.len() as u32).to_le_bytes());
        ico.extend((6 + 16 * SIZES.len() as u32 + images.len() as u32).to_le_bytes());
        images.extend(png);
    }
    ico.extend(images);
    ico
}

/// Generates Rust source defining `NET_WM_ICON`, a flat `&[u32]` buffer in
/// the format X11's `_NET_WM_ICON` property expects: one or more icons,
/// each as `width, height` followed by `width * height` packed `0xAARRGGBB`
/// pixels in left-to-right, top-to-bottom order. Window managers pick
/// whichever embedded size fits best (e.g. for the taskbar vs. alt-tab).
///
/// `include!`d from `src/linux_chrome.rs`, which sets this property at
/// runtime since GPUI 0.2.2 does not set `_NET_WM_ICON` itself on Linux.
fn net_wm_icon_source() -> String {
    const SIZES: [u32; 5] = [16, 32, 48, 64, 128];
    let tree = load_icon_tree();
    let mut out = String::from("pub(super) static NET_WM_ICON: &[u32] = &[\n");
    for size in SIZES {
        let pixmap = rasterize_icon(&tree, size);
        writeln!(out, "    {size}, {size},").unwrap();
        for pixel in pixmap.pixels() {
            let color = pixel.demultiply();
            let argb = (u32::from(color.alpha()) << 24)
                | (u32::from(color.red()) << 16)
                | (u32::from(color.green()) << 8)
                | u32::from(color.blue());
            write!(out, "0x{argb:08x},").unwrap();
        }
        out.push('\n');
    }
    out.push_str("];\n");
    out
}
