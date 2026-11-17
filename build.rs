fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        embed_manifest::embed_manifest(
            embed_manifest::new_manifest("resources/windows/manifest.xml")
        ).expect("Failed to embed Windows manifest");
    }
}
