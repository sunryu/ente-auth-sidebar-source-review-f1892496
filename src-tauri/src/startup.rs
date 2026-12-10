use std::{io, os::windows::ffi::OsStrExt, path::Path};

use windows::{
    Win32::{
        Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, WIN32_ERROR},
        System::Registry::{
            HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ, RegDeleteKeyValueW, RegGetValueW,
            RegSetKeyValueW,
        },
    },
    core::{HSTRING, PCWSTR, w},
};

const RUN_KEY: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Run");

fn missing(code: WIN32_ERROR) -> bool {
    matches!(code, ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND)
}

pub fn enabled(product: &str) -> io::Result<bool> {
    let entry = HSTRING::from(product);
    let mut bytes = 0;
    // SAFETY: Query only the size and presence of our named current-user entry.
    let result = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            RUN_KEY,
            &entry,
            RRF_RT_REG_SZ,
            None,
            None,
            Some(&mut bytes),
        )
    };
    if missing(result) {
        return Ok(false);
    }
    result.ok().map_err(io::Error::other)?;
    Ok(bytes > size_of::<u16>() as u32)
}

fn command_line(executable: &Path) -> io::Result<Vec<u16>> {
    let quote = u16::from(b'"');
    let path = executable.as_os_str().encode_wide();
    let command: Vec<_> = [quote].into_iter().chain(path).chain([quote, 0]).collect();
    if command.len() > 261 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Windows startup command exceeds 260 UTF-16 code units",
        ));
    }
    Ok(command)
}

pub fn set_enabled(product: &str, enable: bool) -> io::Result<()> {
    let entry = HSTRING::from(product);
    if enable {
        let command = command_line(&std::env::current_exe()?)?;
        // SAFETY: The fixed current-user entry receives a quoted UTF-16 executable path.
        let result = unsafe {
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                RUN_KEY,
                &entry,
                REG_SZ.0,
                Some(command.as_ptr().cast()),
                size_of_val(command.as_slice()) as u32,
            )
        };
        return result.ok().map_err(io::Error::other);
    }
    // SAFETY: This removes only the app's own named entry when the user turns it off.
    let result = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN_KEY, &entry) };
    if missing(result) {
        Ok(())
    } else {
        result.ok().map_err(io::Error::other)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quotes_spaces_and_preserves_unicode_in_the_startup_command() {
        let executable = Path::new(r"D:\认证 工具\ente-auth-sidebar.exe");
        let command = command_line(executable).unwrap();
        assert_eq!(command.last(), Some(&0));
        assert_eq!(
            String::from_utf16(&command[..command.len() - 1]).unwrap(),
            r#""D:\认证 工具\ente-auth-sidebar.exe""#
        );
    }
}
