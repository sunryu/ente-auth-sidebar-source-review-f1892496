fn main() {
    let manifest = tauri_build::AppManifest::new().commands(&[
        "isolation_ping",
        "settings_read",
        "settings_save",
        "settings_set_startup",
    ]);
    tauri_build::try_build(tauri_build::Attributes::new().app_manifest(manifest))
        .expect("could not build Tauri metadata");
}
