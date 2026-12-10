use std::{
    env, fs, io,
    os::windows::fs::MetadataExt,
    path::{Path, PathBuf},
};

use webview2_com::take_pwstr;
use windows::{
    Win32::{
        Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND},
        System::Registry::{
            HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_NOEXPAND, RRF_RT_ANY, RegGetValueW,
        },
        UI::Shell::GetCurrentProcessExplicitAppUserModelID,
    },
    core::HSTRING,
};

const SETTINGS: &[&str] = &[
    "BrowserExecutableFolder",
    "UserDataFolder",
    "AdditionalBrowserArguments",
];
const ENVIRONMENT: &[&str] = &[
    "WEBVIEW2_BROWSER_EXECUTABLE_FOLDER",
    "WEBVIEW2_USER_DATA_FOLDER",
    "WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS",
    "WEBVIEW2_PIPE_FOR_SCRIPT_DEBUGGER",
    "WEBVIEW2_WAIT_FOR_SCRIPT_DEBUGGER",
];
const REPARSE_POINT: u32 = 0x0400;

pub fn validate_loader() -> io::Result<()> {
    if ENVIRONMENT
        .iter()
        .any(|name| env::var_os(name).is_some_and(|value| !value.is_empty()))
    {
        return Err(loader_override());
    }
    let executable = env::current_exe()?;
    let file = HSTRING::from(executable.file_name().ok_or_else(loader_override)?);
    // SAFETY: The caller owns the returned string and releases it with CoTaskMemFree.
    let app_id = unsafe { GetCurrentProcessExplicitAppUserModelID().map(take_pwstr) }
        .map(HSTRING::from)
        .unwrap_or_default();
    let ids = [
        file,
        app_id,
        HSTRING::from("ente-auth-sidebar.exe"),
        HSTRING::from("io.github.enteauthsidebar"),
        HSTRING::from("*"),
    ];
    for root in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
        for setting in SETTINGS {
            let key = HSTRING::from(format!(
                r"Software\Policies\Microsoft\Edge\WebView2\{setting}"
            ));
            for id in ids.iter().filter(|id| !id.is_empty()) {
                let mut bytes = 0;
                // SAFETY: Query only the size of documented overrides for this application.
                let result = unsafe {
                    RegGetValueW(
                        root,
                        &key,
                        id,
                        RRF_RT_ANY | RRF_NOEXPAND,
                        None,
                        None,
                        Some(&mut bytes),
                    )
                };
                if matches!(result, ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND) {
                    continue;
                }
                result.ok().map_err(io::Error::other)?;
                if bytes > size_of::<u16>() as u32 {
                    return Err(loader_override());
                }
            }
        }
    }
    Ok(())
}

fn loader_override() -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        "Blocked a WebView2 loader override for the runtime, profile directory, browser arguments or debugger.",
    )
}

pub fn prepare_folder(path: &Path) -> io::Result<PathBuf> {
    let parent = path.parent().ok_or_else(profile_error)?;
    let name = path.file_name().ok_or_else(profile_error)?;
    match fs::create_dir(parent) {
        Ok(()) => (),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => (),
        Err(error) => return Err(error),
    }
    reject_reparse(&fs::symlink_metadata(parent)?, true)?;
    match fs::create_dir(path) {
        Ok(()) => (),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => (),
        Err(error) => return Err(error),
    }
    reject_reparse(&fs::symlink_metadata(path)?, true)?;
    let expected = fs::canonicalize(parent)?.join(name);
    let actual = fs::canonicalize(path)?;
    if actual != expected {
        return Err(profile_error());
    }
    Ok(actual)
}

pub fn validate_marker(metadata: &fs::Metadata) -> io::Result<()> {
    reject_reparse(metadata, false)?;
    if !metadata.is_file() || metadata.len() != 0 {
        return Err(profile_error());
    }
    Ok(())
}

pub(crate) fn reject_reparse(metadata: &fs::Metadata, directory: bool) -> io::Result<()> {
    if metadata.is_dir() != directory || metadata.file_attributes() & REPARSE_POINT != 0 {
        return Err(profile_error());
    }
    Ok(())
}

fn profile_error() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "Unexpected WebView2 profile or password preference path.",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profiles_are_sibling_directories_and_files_are_rejected() {
        let root = env::temp_dir().join(format!("ente-profile-test-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        let profiles = root.join("WebView2");
        let regular = prepare_folder(&profiles.join("auth")).unwrap();
        let protected = prepare_folder(&profiles.join("auth-hello")).unwrap();
        assert_eq!(regular.parent(), protected.parent());
        assert_ne!(regular, protected);
        let wrong = profiles.join("settings");
        fs::write(&wrong, b"fixture").unwrap();
        assert!(prepare_folder(&wrong).is_err());
        fs::remove_file(wrong).unwrap();
        fs::remove_dir(regular).unwrap();
        fs::remove_dir(protected).unwrap();
        fs::remove_dir(profiles).unwrap();
        fs::remove_dir(root).unwrap();
    }
}
