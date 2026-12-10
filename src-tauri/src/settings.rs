use std::{
    path::PathBuf,
    sync::atomic::{AtomicBool, Ordering},
};

use serde::Serialize;
use tauri::{
    AppHandle, Manager, WebviewUrl, WebviewWindow, WebviewWindowBuilder,
    async_runtime::channel,
    webview::{Color, NewWindowResponse},
};
use url::Url;

use crate::{
    auth_view, display::DisplayOption, language::Language, preferences::SidebarSettings, startup,
};

const LABEL: &str = "sidebar-settings";
const PAGE: &str = "settings.html";
static OPENING: AtomicBool = AtomicBool::new(false);

#[derive(Serialize)]
pub struct Snapshot {
    pub preferences: SidebarSettings,
    pub defaults: SidebarSettings,
    pub revision: u32,
    pub registered: [bool; 2],
    pub language: &'static str,
    pub startup: Option<bool>,
    pub displays: Vec<DisplayOption>,
    #[serde(rename = "activeDisplay")]
    pub active_display: Option<String>,
}

fn local_page(url: &Url) -> bool {
    url.as_str() == "http://tauri.localhost/settings.html"
}

fn build(app: &AppHandle, profile: PathBuf, language: Language) -> tauri::Result<WebviewWindow> {
    crate::webview_security::validate_loader()?;
    crate::webview_security::prepare_folder(&profile)?;
    let title = if language == Language::SimplifiedChinese {
        "Ente Auth Sidebar · 设置"
    } else {
        "Ente Auth Sidebar · Settings"
    };
    WebviewWindowBuilder::new(app, LABEL, WebviewUrl::App(PAGE.into()))
        .title(title)
        .inner_size(670.0, 740.0)
        .min_inner_size(410.0, 420.0)
        .center()
        .data_directory(profile)
        .background_color(Color(16, 20, 30, 255))
        .devtools(false)
        .on_navigation(local_page)
        .on_new_window(|_, _| NewWindowResponse::Deny)
        .build()
}

pub fn show(app: AppHandle, profile: PathBuf, language: Language) {
    if OPENING.swap(true, Ordering::AcqRel) {
        return;
    }
    // WebView2 window creation must be dispatched from outside the native menu callback.
    std::thread::spawn(move || {
        let result = if let Some(window) = app.get_webview_window(LABEL) {
            window
                .unminimize()
                .and_then(|()| window.show())
                .and_then(|()| window.set_focus())
        } else {
            build(&app, profile, language).map(|_| ())
        };
        OPENING.store(false, Ordering::Release);
        if let Err(error) = result {
            eprintln!("Couldn't open settings: {error}");
            let message = if language == Language::SimplifiedChinese {
                "无法打开设置窗口。"
            } else {
                "Couldn't open the settings window."
            };
            auth_view::show_startup_error(message);
        }
    });
}

async fn on_resident<T: Send + 'static>(
    window: WebviewWindow,
    action: impl FnOnce() -> Result<T, &'static str> + Send + 'static,
) -> Result<T, &'static str> {
    if window.label() != LABEL || !window.url().is_ok_and(|url| local_page(&url)) {
        return Err("unavailable");
    }
    let (sender, mut receiver) = channel(1);
    window
        .run_on_main_thread(move || {
            let _ = sender.try_send(action());
        })
        .map_err(|_| "unavailable")?;
    receiver.recv().await.ok_or("unavailable")?
}

#[tauri::command]
pub async fn settings_read(window: WebviewWindow) -> Result<Snapshot, &'static str> {
    on_resident(window, auth_view::settings_snapshot).await
}

#[tauri::command]
pub async fn settings_save(
    window: WebviewWindow,
    preferences: SidebarSettings,
    revision: u32,
) -> Result<Snapshot, &'static str> {
    on_resident(window, move || {
        auth_view::save_settings(preferences, revision)
    })
    .await
}

#[tauri::command]
pub async fn settings_set_startup(
    window: WebviewWindow,
    enabled: bool,
) -> Result<bool, &'static str> {
    on_resident(window, move || {
        let product = auth_view::startup_product().ok_or("unavailable")?;
        startup::set_enabled(&product, enabled).map_err(|error| {
            eprintln!("Couldn't update Windows startup: {error}");
            "startup"
        })?;
        Ok(enabled)
    })
    .await
}

#[cfg(debug_assertions)]
pub fn verify(app: AppHandle) -> Result<(), Box<dyn std::error::Error>> {
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    let nonce = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let fixture =
        std::env::temp_dir().join(format!("ente-auth-settings-{}-{nonce}", std::process::id()));
    auth_view::open_settings_fixture(app.clone(), &fixture)?;
    auth_view::verify_settings_conflicts()?;

    std::thread::spawn(move || {
        let result = (|| -> Result<(), &'static str> {
            let deadline = Instant::now() + Duration::from_secs(15);
            loop {
                if let Some(window) = app.get_webview_window(LABEL) {
                    // This debug fixture operates only on the bundled local settings form.
                    window
                        .eval(include_str!("../tests/settings-probe.js"))
                        .map_err(|_| "local form could not run the test")?;
                    let (sender, receiver) = std::sync::mpsc::sync_channel(1);
                    app.run_on_main_thread(move || {
                        let _ = sender.try_send(
                            auth_view::settings_snapshot()
                                .is_ok_and(|snapshot| snapshot.preferences.edge_width == 14),
                        );
                    })
                    .map_err(|_| "settings application did not respond")?;
                    if receiver
                        .recv_timeout(Duration::from_secs(2))
                        .unwrap_or(false)
                    {
                        window
                            .close()
                            .map_err(|_| "could not close the settings window")?;
                        break;
                    }
                }
                if Instant::now() >= deadline {
                    return Err("the embedded settings form did not save through its scoped IPC");
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            while app.get_webview_window(LABEL).is_some() {
                if Instant::now() >= deadline {
                    return Err("the standalone settings window did not close");
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            let (sender, receiver) = std::sync::mpsc::sync_channel(1);
            app.run_on_main_thread(move || {
                let result = auth_view::verify_settings_effects(true);
                auth_view::close();
                let _ = sender.try_send(result);
            })
            .map_err(|_| "could not dispatch live settings check")?;
            receiver
                .recv_timeout(Duration::from_secs(6))
                .map_err(|_| "live settings check timed out")??;
            let executable =
                std::env::current_exe().map_err(|_| "could not find the probe executable")?;
            let status = std::process::Command::new(executable)
                .arg("--verify-settings-restore")
                .arg(&fixture)
                .status()
                .map_err(|_| "could not launch the restart probe")?;
            if !status.success() {
                return Err("the restarted process did not restore the saved settings");
            }
            Ok(())
        })();
        match result {
            Ok(()) => {
                println!(
                    "PASS: Chinese settings form, scoped save, shortcut conflict rollback and swap, native display selection, and settings restored in a fresh process."
                );
                app.exit(0);
            }
            Err(error) => {
                eprintln!("Settings smoke test failed: {error}");
                app.exit(1);
            }
        }
    });
    Ok(())
}

#[cfg(debug_assertions)]
pub fn verify_restore(app: AppHandle, fixture: PathBuf) -> Result<(), Box<dyn std::error::Error>> {
    auth_view::open_settings_fixture(app, &fixture)?;
    auth_view::verify_settings_effects(false)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn permits_only_the_embedded_settings_document() {
        assert!(local_page(
            &Url::parse("http://tauri.localhost/settings.html").unwrap()
        ));
        for url in [
            "https://auth.ente.io/settings.html",
            "http://tauri.localhost/index.html",
            "http://tauri.localhost:8000/settings.html",
            "http://tauri.localhost/settings.html?external=true",
        ] {
            assert!(!local_page(&Url::parse(url).unwrap()));
        }
    }
}
