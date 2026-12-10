use crate::webview_security::{prepare_folder, reject_reparse, validate_marker};
use std::{
    fs, io,
    os::windows::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};
use windows::Win32::Storage::FileSystem::FILE_FLAG_DELETE_ON_CLOSE;

const MARKER: &str = "portable.mode";
const LEGACY_SETTINGS: [&str; 4] = [
    "web-language.txt",
    "window-geometry.txt",
    "sidebar-settings.json",
    "remember-password",
];

pub fn app_directory(executable: &Path) -> io::Result<&Path> {
    executable.parent().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "The executable has no application directory.",
        )
    })
}

pub fn is_portable(executable: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(app_directory(executable)?.join(MARKER)) {
        Ok(metadata) => {
            validate_marker(&metadata).map_err(|_| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    "The portable marker must be an empty regular file.",
                )
            })?;
            Ok(true)
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

pub fn installed_directory(application: &Path, profile: &Path) -> io::Result<PathBuf> {
    match directory(application, Some(profile)) {
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::PermissionDenied | io::ErrorKind::ReadOnlyFilesystem
            ) =>
        {
            let previous = application.join("Data");
            let legacy = if previous.is_dir() {
                &previous
            } else {
                profile
            };
            directory(profile, Some(legacy))
        }
        result => result,
    }
}

pub fn machine_directory(
    application: &Path,
    local_profile: &Path,
    previous_user_install: &Path,
) -> io::Result<PathBuf> {
    let data = application.join("Data");
    let user = crate::account_directory::prepare(&data).map_err(|error| {
        io::Error::new(
            error.kind(),
            format!(
                "无法打开 Windows 账户的 Data 目录。 Couldn't open the Windows account's Data directory.\n{}\n{error}",
                data.display()
            ),
        )
    })?;
    let previous_profile = local_profile.join("Data");
    let legacy = [&previous_profile, previous_user_install, local_profile]
        .into_iter()
        .find(|path| path.is_dir());
    directory_named(&user, "Profile", legacy)
}

pub fn directory(root: &Path, legacy: Option<&Path>) -> io::Result<PathBuf> {
    directory_named(root, "Data", legacy)
}

fn directory_named(root: &Path, name: &str, legacy: Option<&Path>) -> io::Result<PathBuf> {
    let data = root.join(name);
    let resolved = (|| {
        match fs::create_dir(root) {
            Ok(()) => (),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => (),
            Err(error) => return Err(error),
        }
        reject_reparse(&fs::symlink_metadata(root)?, true)?;
        match fs::symlink_metadata(&data) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                if let Some(legacy) = legacy {
                    migrate_settings(root, &data, legacy)?;
                }
            }
            Err(error) => return Err(error),
            Ok(_) => (),
        }
        let canonical = prepare_folder(&data)?;
        let probe = canonical.join(format!(".write-probe-{}", std::process::id()));
        fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .custom_flags(FILE_FLAG_DELETE_ON_CLOSE.0)
            .open(probe)?;
        Ok(canonical)
    })();
    resolved.map_err(|error| {
        io::Error::new(
            error.kind(),
            format!(
                "无法写入应用数据目录。 Couldn't write to the app's Data directory.\n{}\n{error}",
                data.display()
            ),
        )
    })
}

fn migrate_settings(root: &Path, data: &Path, legacy: &Path) -> io::Result<()> {
    let metadata = match fs::symlink_metadata(legacy) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    reject_reparse(&metadata, true)?;
    let staging = root.join(format!("Data.migrating-{}", std::process::id()));
    fs::create_dir(&staging)?;
    let result = (|| {
        for name in LEGACY_SETTINGS {
            let source = legacy.join(name);
            let metadata = match fs::symlink_metadata(&source) {
                Ok(metadata) => metadata,
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error),
            };
            if reject_reparse(&metadata, false).is_err()
                || (name == "remember-password" && validate_marker(&metadata).is_err())
            {
                continue;
            }
            fs::copy(source, staging.join(name))?;
        }
        fs::rename(&staging, data)
    })();
    if result.is_err() {
        for name in LEGACY_SETTINGS {
            let _ = fs::remove_file(staging.join(name));
        }
        let _ = fs::remove_dir(staging);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uses_adjacent_data_and_imports_only_legacy_settings_once() -> io::Result<()> {
        let root = std::env::temp_dir().join(format!("ente-portable-test-{}", std::process::id()));
        fs::create_dir(&root)?;
        let executable = root.join("ente-auth-sidebar.exe");
        let legacy = root.join("legacy");
        fs::create_dir(&legacy)?;
        fs::write(
            legacy.join("window-geometry.txt"),
            "470 560 floating 110 160",
        )?;
        fs::write(legacy.join("remember-password"), "")?;
        fs::create_dir(legacy.join("WebView2"))?;
        assert!(!is_portable(&executable)?);
        let data = directory(&root, Some(&legacy))?;
        assert_eq!(data, fs::canonicalize(root.join("Data"))?);
        assert!(
            !data
                .join(format!(".write-probe-{}", std::process::id()))
                .exists()
        );
        assert!(data.join("remember-password").is_file());
        assert!(!data.join("WebView2").exists());
        let geometry = data.join("window-geometry.txt");
        fs::write(&geometry, "400 560 floating 10 10")?;
        assert_eq!(directory(&root, Some(&legacy))?, data);
        assert_eq!(fs::read_to_string(geometry)?, "400 560 floating 10 10");
        fs::write(root.join(MARKER), b"invalid")?;
        assert_eq!(
            is_portable(&executable).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        fs::write(root.join(MARKER), b"")?;
        assert!(is_portable(&executable)?);
        assert_eq!(directory(&root, None)?, data);
        fs::remove_file(data.join("window-geometry.txt"))?;
        fs::remove_file(data.join("remember-password"))?;
        fs::remove_dir(&data)?;
        assert!(legacy.join("window-geometry.txt").is_file());
        fs::remove_file(legacy.join("window-geometry.txt"))?;
        fs::remove_file(legacy.join("remember-password"))?;
        fs::remove_dir(legacy.join("WebView2"))?;
        fs::remove_dir(legacy)?;
        fs::remove_file(root.join(MARKER))?;
        fs::remove_dir(root)
    }
}
