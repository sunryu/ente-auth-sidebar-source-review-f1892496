use std::{
    io::{Read, Write},
    net::TcpListener,
    path::PathBuf,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering},
    },
    time::Duration,
};
use tauri::{App, AppHandle, Manager, WebviewUrl, WebviewWindow, WebviewWindowBuilder};
use webview2_com::{
    DocumentTitleChangedEventHandler,
    Microsoft::Web::WebView2::Win32::{
        COREWEBVIEW2_HOST_RESOURCE_ACCESS_KIND_DENY, ICoreWebView2, ICoreWebView2_3,
        ICoreWebView2Controller, ICoreWebView2Controller4, ICoreWebView2Settings4,
    },
    NavigationCompletedEventHandler, NavigationStartingEventHandler,
    WebMessageReceivedEventHandler, take_pwstr,
};
use windows::{
    Win32::Foundation::E_FAIL,
    core::{BOOL, Error, HSTRING, Interface, PWSTR, Result as WindowsResult, w},
};

use crate::language::Language;

const LOCAL_WINDOW: &str = "isolation-probe";
const LOCAL_PASSED: u8 = 1;
const NATIVE_PASSED: u8 = 2;
const BOTH_PASSED: u8 = LOCAL_PASSED | NATIVE_PASSED;
pub const PAGE_URL: &str = "https://ente-isolation.example/test.html";
pub const FRAME_URL: &str = "https://ente-isolation.example/frame.html";
static NETWORK: OnceLock<NetworkFixture> = OnceLock::new();

struct NetworkFixture {
    url: String,
    online: Arc<AtomicBool>,
}

impl NetworkFixture {
    fn start() -> std::io::Result<Self> {
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))?;
        let url = format!("http://{}/fixture", listener.local_addr()?);
        let online = Arc::new(AtomicBool::new(false));
        let serve = online.clone();
        std::thread::spawn(move || {
            for mut stream in listener.incoming().map_while(std::result::Result::ok) {
                if !serve.load(Ordering::SeqCst) {
                    continue;
                }
                let _ = stream.set_read_timeout(Some(Duration::from_secs(1)));
                let mut request = [0; 1024];
                if stream.read(&mut request).is_ok_and(|read| read != 0) {
                    let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: 6\r\nConnection: close\r\n\r\nOnline");
                }
            }
        });
        Ok(Self { url, online })
    }
}

pub fn allows_network_fixture(uri: &str) -> bool {
    NETWORK.get().is_some_and(|fixture| fixture.url == uri)
}

struct Probe {
    result: AtomicU8,
}

impl Probe {
    fn pass(&self, app: &AppHandle, flag: u8) {
        let previous = self.result.fetch_or(flag, Ordering::SeqCst);
        if previous != BOTH_PASSED && previous | flag == BOTH_PASSED {
            println!(
                "PASS: local Tauri IPC is scoped; native WebView2 isolation, frame policy and reload after a loopback network failure."
            );
            // Closing the last Tauri window tears down its WebView before exiting the event loop.
            if app
                .get_webview_window(LOCAL_WINDOW)
                .is_some_and(|window| window.destroy().is_ok())
            {
                return;
            }
            app.exit(0);
        }
    }
}

#[tauri::command]
pub fn isolation_ping(window: WebviewWindow) -> Result<&'static str, &'static str> {
    if window.label() != LOCAL_WINDOW {
        return Err("This command is restricted to the local isolation fixture.");
    }
    let app = window.app_handle().clone();
    let _ = app.run_on_main_thread(move || {
        window
            .state::<Probe>()
            .pass(window.app_handle(), LOCAL_PASSED);
    });
    Ok("Local IPC delivered the isolation probe.")
}

pub fn start(app: &mut App) -> Result<(), Box<dyn std::error::Error>> {
    let locale = if std::env::args_os().any(|arg| arg == "--probe-zh-cn") {
        Language::SimplifiedChinese
    } else {
        Language::English
    };
    let app_handle = app.handle().clone();
    let _ = NETWORK.set(NetworkFixture::start()?);
    app.add_capability(include_str!("../capabilities/isolation-probe.json"))?;
    app.manage(Probe {
        result: AtomicU8::new(0),
    });
    let probe_dir = probe_directory();
    let native_profile = probe_dir.join("native");
    let local_profile = probe_dir.join("local");
    let fixture = probe_dir.join("fixture");
    std::fs::create_dir_all(&native_profile)?;
    std::fs::create_dir_all(&local_profile)?;
    std::fs::create_dir_all(&fixture)?;
    std::fs::write(
        fixture.join("test.html"),
        include_str!("../tests/native-isolation.html").replace("__EXPECTED_LOCALE__", locale.tag()),
    )?;
    std::fs::write(
        fixture.join("frame.html"),
        "<!doctype html><title>Allowed fixture</title>",
    )?;
    std::fs::write(
        fixture.join("blocked.html"),
        "<!doctype html><title>Blocked fixture</title>",
    )?;

    WebviewWindowBuilder::new(app, LOCAL_WINDOW, WebviewUrl::App("index.html".into()))
        .visible(false)
        .devtools(false)
        .data_directory(local_profile)
        .build()?;
    crate::auth_view::open_probe(app_handle.clone(), native_profile, locale)?;

    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(20));
        let result = app_handle.state::<Probe>().result.load(Ordering::SeqCst);
        if result != BOTH_PASSED {
            eprintln!(
                "FAIL: isolation probe timed out (local IPC: {}, native WebView2: {}).",
                result & LOCAL_PASSED != 0,
                result & NATIVE_PASSED != 0
            );
            app_handle.exit(1);
        } else {
            app_handle.exit(0);
        }
    });
    Ok(())
}

fn probe_directory() -> PathBuf {
    std::env::temp_dir().join(format!("ente-auth-sidebar-probe-{}", std::process::id()))
}

pub fn navigate_native_probe(
    webview: &ICoreWebView2,
    controller: &ICoreWebView2Controller,
) -> WindowsResult<()> {
    // SAFETY: This fixture uses only the native test controller on the UI STA. Its HTML is static.
    unsafe {
        let settings = webview.Settings()?;
        let mut enabled = BOOL::default();
        settings.IsWebMessageEnabled(&mut enabled)?;
        check_disabled(enabled, "Web messages")?;
        settings.AreHostObjectsAllowed(&mut enabled)?;
        check_disabled(enabled, "Host objects")?;
        settings.AreDevToolsEnabled(&mut enabled)?;
        check_disabled(enabled, "Developer tools")?;
        controller
            .cast::<ICoreWebView2Controller4>()?
            .AllowExternalDrop(&mut enabled)?;
        check_disabled(enabled, "External file drop")?;
        let autofill = settings.cast::<ICoreWebView2Settings4>()?;
        autofill.IsGeneralAutofillEnabled(&mut enabled)?;
        check_disabled(enabled, "General autofill")?;
        autofill.IsPasswordAutosaveEnabled(&mut enabled)?;
        check_disabled(enabled, "Password saving in the regular profile")?;

        // The probe only uses its disposable profile. No sign-in form or real password is involved.
        autofill.SetIsPasswordAutosaveEnabled(true)?;
        autofill.IsPasswordAutosaveEnabled(&mut enabled)?;
        if !enabled.as_bool() {
            return Err(Error::new(
                E_FAIL,
                "WebView2 did not enable native password saving.",
            ));
        }
        autofill.SetIsPasswordAutosaveEnabled(false)?;

        let mut token = 0;
        webview.add_WebMessageReceived(
            &WebMessageReceivedEventHandler::create(Box::new(|_, _| {
                eprintln!(
                    "FAIL: the native host received a web message despite the disabled setting."
                );
                crate::auth_view::native_probe_finished(false);
                Ok(())
            })),
            &mut token,
        )?;
        webview.add_DocumentTitleChanged(
            &DocumentTitleChangedEventHandler::create(Box::new(|sender, _| {
                if let Some(sender) = sender {
                    let mut title = PWSTR::null();
                    sender.DocumentTitle(&mut title)?;
                    match take_pwstr(title).as_str() {
                        "NATIVE_PROBE_BLOCKED" => check_network_recovery(&sender)?,
                        "NATIVE_PROBE_NO_DELIVERY" => {
                            println!("The browser API returned without throwing, but no message reached the native host.");
                            check_network_recovery(&sender)?;
                        }
                        "NATIVE_PROBE_TAURI_FOUND" => {
                            eprintln!("FAIL: the native test document exposed a Tauri global.");
                            crate::auth_view::native_probe_finished(false);
                        }
                        "NATIVE_PROBE_WRONG_LOCALE" => {
                            eprintln!("FAIL: navigator.languages did not start with the configured locale.");
                            crate::auth_view::native_probe_finished(false);
                        }
                        "NATIVE_PROBE_FRAME_POLICY_FAILED" => {
                            eprintln!("FAIL: frame navigation did not obey the synthetic allowlist.");
                            crate::auth_view::native_probe_finished(false);
                        }
                        _ => {}
                    }
                }
                Ok(())
            })),
            &mut token,
        )?;
        webview
            .cast::<ICoreWebView2_3>()?
            .SetVirtualHostNameToFolderMapping(
                w!("ente-isolation.example"),
                &HSTRING::from(probe_directory().join("fixture").as_os_str()),
                COREWEBVIEW2_HOST_RESOURCE_ACCESS_KIND_DENY,
            )?;
        webview.Navigate(&HSTRING::from(PAGE_URL))
    }
}

fn check_disabled(value: BOOL, name: &str) -> WindowsResult<()> {
    if value.as_bool() {
        return Err(Error::new(
            E_FAIL,
            format!("{name} must be disabled in the native WebView2 controller."),
        ));
    }
    Ok(())
}

fn check_network_recovery(webview: &ICoreWebView2) -> WindowsResult<()> {
    let fixture = NETWORK.get().expect("registered loopback fixture");
    let active = Arc::new(AtomicU64::new(0));
    let mut token = 0;
    // SAFETY: Navigation and reload target only the probe's own private loopback listener.
    unsafe {
        let navigation = active.clone();
        webview.add_NavigationStarting(
            &NavigationStartingEventHandler::create(Box::new(move |_, args| {
                if let Some(args) = args {
                    let mut uri = PWSTR::null();
                    args.Uri(&mut uri)?;
                    if allows_network_fixture(&take_pwstr(uri)) {
                        let mut id = 0;
                        args.NavigationId(&mut id)?;
                        navigation.store(id, Ordering::SeqCst);
                    }
                }
                Ok(())
            })),
            &mut token,
        )?;
        webview.add_NavigationCompleted(
            &NavigationCompletedEventHandler::create(Box::new(move |sender, args| {
                if let (Some(sender), Some(args)) = (sender, args) {
                    let mut id = 0;
                    args.NavigationId(&mut id)?;
                    if active.load(Ordering::SeqCst) != id {
                        return Ok(());
                    }
                    let mut success = BOOL::default();
                    args.IsSuccess(&mut success)?;
                    if fixture.online.swap(true, Ordering::SeqCst) {
                        crate::auth_view::native_probe_finished(success.as_bool());
                    } else if !success.as_bool() {
                        sender.Reload()?;
                    } else {
                        eprintln!("FAIL: synthetic network request succeeded before reconnecting.");
                        crate::auth_view::native_probe_finished(false);
                    }
                }
                Ok(())
            })),
            &mut token,
        )?;
        webview.Navigate(&HSTRING::from(&fixture.url))
    }
}

pub fn native_finished(app: &AppHandle, passed: bool) {
    if passed {
        app.state::<Probe>().pass(app, NATIVE_PASSED);
    } else {
        app.exit(1);
    }
}
