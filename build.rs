fn main() {
    let mut res = winresource::WindowsResource::new();
    res.set_icon_with_id("assets/icon.ico", "TRAY_ICON");
    // Admin manifest only in release: `cargo test` binaries must run unelevated.
    if std::env::var("PROFILE").as_deref() == Ok("release") {
        res.set_manifest_file("app.manifest");
    }
    res.compile().expect("failed to compile Windows resources");
}
