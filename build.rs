// Embeds the app icon into botabot.exe on Windows. Other targets need nothing at build time:
// macOS gets its icon from the .app bundle (scripts/macos-bundle.sh).
fn main() {
    println!("cargo:rerun-if-changed=assets/botabot.rc");
    println!("cargo:rerun-if-changed=assets/icon.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        embed_resource::compile("assets/botabot.rc", embed_resource::NONE)
            .manifest_optional()
            .expect("failed to embed the Windows icon");
    }
}
