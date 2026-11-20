use std::{env, fs, path::PathBuf};

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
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
    const GLYPH: [&[u8; 12]; 6] = [
        b"#   #    #  ",
        b"## ##    #  ",
        b"# # #    #  ",
        b"#   #  #####",
        b"#   #   ### ",
        b"#   #    #  ",
    ];
    const SIZES: [u32; 3] = [16, 32, 48];
    let mut ico = vec![0, 0, 1, 0, SIZES.len() as u8, 0];
    let mut images = Vec::<u8>::new();
    for size in SIZES {
        let mask_stride = size.div_ceil(32) * 4;
        let length = 40 + size * size * 4 + mask_stride * size;
        ico.extend([size as u8, size as u8, 0, 0, 1, 0, 32, 0]);
        ico.extend(length.to_le_bytes());
        ico.extend((6 + 16 * SIZES.len() as u32 + images.len() as u32).to_le_bytes());

        // A 32-bit DIB followed by the 1-bit transparency mask, stored bottom-up.
        for value in [40, size, size * 2, 1 | (32 << 16), 0, 0, 0, 0, 0, 0] {
            images.extend(value.to_le_bytes());
        }
        let mut mask = vec![0u8; (mask_stride * size) as usize];
        for y in 0..size {
            let py = ((size - 1 - y) * 16 / size) as usize;
            for x in 0..size {
                let px = (x * 16 / size) as usize;
                let transparent =
                    !(3..13).contains(&py) || ((py == 3 || py == 12) && (px == 0 || px == 15));
                let ink =
                    (5..11).contains(&py) && (2..14).contains(&px) && GLYPH[py - 5][px - 2] == b'#';
                if transparent {
                    mask[(y * mask_stride + x / 8) as usize] |= 0x80 >> (x % 8);
                }
                images.extend(if transparent {
                    [0; 4]
                } else if ink {
                    [255; 4]
                } else {
                    [0x37, 0x29, 0x1f, 0xff]
                });
            }
        }
        images.extend(mask);
    }
    ico.extend(images);
    ico
}
