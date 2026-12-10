#![cfg_attr(
    not(any(debug_assertions, feature = "benchmark")),
    windows_subsystem = "windows"
)]

mod app_data;
mod auth_view;
mod display;
mod dock;
mod edge;
mod hotkeys;
mod instance;
mod interaction;
mod language;
mod native_ui;
mod navigation;
mod passwords;
mod preferences;
mod settings;
mod startup;
mod tray;
mod webview_security;

#[cfg(feature = "benchmark")]
mod benchmark;

#[cfg(debug_assertions)]
mod isolation;

use tauri::RunEvent;
use windows::Win32::System::WinRT::{RO_INIT_SINGLETHREADED, RoInitialize, RoUninitialize};

fn main() {
    if std::env::args_os()
        .nth(1)
        .is_some_and(|arg| arg == "--remove-app-data")
    {
        let result = std::env::current_exe().and_then(|exe| app_data::remove(&exe));
        std::process::exit(i32::from(result.is_err()));
    }
    #[cfg(feature = "benchmark")]
    benchmark::mark_start();
    if let Err(error) = webview_security::validate_loader() {
        auth_view::show_startup_error(&error.to_string());
        std::process::exit(1);
    }
    // SAFETY: All native windows and WebView2 controllers run on this UI thread.
    if let Err(error) = unsafe { RoInitialize(RO_INIT_SINGLETHREADED) } {
        auth_view::show_startup_error(&error.to_string());
        std::process::exit(1);
    }

    let result = run();
    // SAFETY: Balance this thread's successful COM initialization after the controllers close.
    unsafe { RoUninitialize() };
    match result {
        Ok(code) => std::process::exit(code),
        Err(error) => {
            auth_view::show_startup_error(&error.to_string());
            std::process::exit(1);
        }
    }
}

fn run() -> Result<i32, tauri::Error> {
    let builder = tauri::Builder::default();
    #[cfg(debug_assertions)]
    let builder = builder.invoke_handler(tauri::generate_handler![
        isolation::isolation_ping,
        settings::settings_read,
        settings::settings_save,
        settings::settings_set_startup,
    ]);
    #[cfg(not(debug_assertions))]
    let builder = builder.invoke_handler(tauri::generate_handler![
        settings::settings_read,
        settings::settings_save,
        settings::settings_set_startup,
    ]);

    let app = builder
        .setup(|app| {
            #[cfg(feature = "benchmark")]
            if std::env::args_os().any(|arg| arg == "--measure-sidebar") {
                return benchmark::start(app.handle().clone());
            }
            #[cfg(debug_assertions)]
            if std::env::args_os()
                .skip(1)
                .any(|arg| arg == "--verify-settings")
            {
                let handle = app.handle().clone();
                if let Err(error) = settings::verify(handle.clone()) {
                    eprintln!("Settings smoke test failed: {error}");
                    handle.exit(1);
                }
                return Ok(());
            }
            #[cfg(debug_assertions)]
            if let Some(fixture) = std::env::args_os()
                .skip(1)
                .skip_while(|arg| arg != "--verify-settings-restore")
                .nth(1)
            {
                let handle = app.handle().clone();
                let result = settings::verify_restore(handle.clone(), fixture.into());
                if let Err(error) = result {
                    eprintln!("Settings restart smoke test failed: {error}");
                    handle.exit(1);
                } else {
                    handle.exit(0);
                }
                return Ok(());
            }
            #[cfg(debug_assertions)]
            if let Some(probe) = std::env::args_os()
                .skip(1)
                .find_map(|arg| match arg.to_str()? {
                    "--verify-window-management" => Some(false),
                    "--verify-edge-interaction" => Some(true),
                    _ => None,
                })
            {
                let handle = app.handle().clone();
                let code = match auth_view::verify_window_management(handle.clone(), probe) {
                    Ok(()) => 0,
                    Err(error) => {
                        eprintln!("Window management smoke test failed: {error}");
                        1
                    }
                };
                handle.exit(code);
                return Ok(());
            }
            #[cfg(debug_assertions)]
            if std::env::args_os()
                .skip(1)
                .any(|arg| arg == "--preview-lock-screen")
            {
                let language = if std::env::args_os().skip(1).any(|arg| arg == "--preview-en") {
                    language::Language::English
                } else {
                    language::Language::SimplifiedChinese
                };
                return auth_view::open_ui_preview(app.handle().clone(), language);
            }
            #[cfg(debug_assertions)]
            if std::env::args_os()
                .skip(1)
                .any(|arg| arg == "--verify-isolation")
            {
                return isolation::start(app);
            }

            if let Err(error) = auth_view::open_site(app.handle().clone()) {
                auth_view::show_startup_error(&error.to_string());
                app.handle().exit(1);
            }
            Ok(())
        })
        .build(tauri::generate_context!())?;
    Ok(app.run_return(|_, event| {
        if matches!(event, RunEvent::Exit) {
            auth_view::close();
        }
        if let RunEvent::ExitRequested {
            code: None, api, ..
        } = event
            && auth_view::has_resident()
        {
            api.prevent_exit();
        }
    }))
}
