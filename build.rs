use std::{env, fs, path::PathBuf};

use resvg::{tiny_skia, usvg};

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=resources/markdown-viewer.svg");
    println!("cargo:rerun-if-changed=resources/windows/manifest.xml");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    #[cfg(windows)]
    embed_manifest::embed_manifest(embed_manifest::new_manifest(
        "resources/windows/manifest.xml",
    ))
    .expect("Failed to embed Windows manifest");

    let out = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR"));
    let icon = out.join("markdown.ico");
    let resource = out.join("markdown.rc");
    fs::write(&icon, markdown_icon()).expect("Failed to write Markdown icon");
    let icon_path = icon.to_string_lossy().replace('\\', "/");
    fs::write(&resource, format!("1 ICON \"{icon_path}\"\n"))
        .expect("Failed to write resource script");
    embed_resource::compile(&resource, embed_resource::NONE)
        .manifest_required()
        .expect("Failed to embed Markdown icon");
}

fn markdown_icon() -> Vec<u8> {
    const SIZES: [u32; 9] = [16, 20, 24, 32, 40, 48, 64, 128, 256];
    let svg = include_bytes!("resources/markdown-viewer.svg");
    let tree = usvg::Tree::from_data(svg, &usvg::Options::default())
        .expect("Failed to parse Markdown icon SVG");
    let width = tree.size().width();
    let height = tree.size().height();
    let mut ico = vec![0, 0, 1, 0, SIZES.len() as u8, 0];
    let mut images = Vec::new();
    for size in SIZES {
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
        resvg::render(&tree, transform, &mut pixmap.as_mut());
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
