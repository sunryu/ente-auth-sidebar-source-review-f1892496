use std::{
    os::windows::ffi::OsStrExt,
    path::Path,
    thread::{self, JoinHandle},
};
use windows::{
    Win32::{
        Foundation::{
            CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, HWND, LPARAM, WAIT_OBJECT_0,
            WPARAM,
        },
        System::Threading::{
            CreateEventW, CreateMutexW, INFINITE, SetEvent, WaitForMultipleObjects,
        },
        UI::WindowsAndMessaging::{PostMessageW, WM_APP},
    },
    core::{Error, HSTRING, PCWSTR, Result},
};

pub const ACTIVATE_WINDOW: u32 = WM_APP + 30;

pub enum Claim {
    Primary(Instance),
    ActivatedPrimary,
}

struct OwnedHandle(HANDLE);

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        // SAFETY: This type owns the Win32 handle returned by CreateMutexW or CreateEventW.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

pub struct Instance {
    _mutex: OwnedHandle,
    activate: OwnedHandle,
    stop: OwnedHandle,
    watcher: Option<JoinHandle<()>>,
}

impl Instance {
    pub fn claim(identifier: &str, portable_data: Option<&Path>) -> Result<Claim> {
        Self::claim_named(&namespace(identifier, portable_data))
    }

    pub(crate) fn claim_named(namespace: &str) -> Result<Claim> {
        let event_name = HSTRING::from(format!("{namespace}.Activate"));
        let mutex_name = HSTRING::from(format!("{namespace}.Instance"));
        // SAFETY: The local named objects are used only for an activation signal and ownership.
        unsafe {
            // Open the event before the mutex so an early activation cannot be lost during setup.
            let activate = OwnedHandle(CreateEventW(None, false, false, &event_name)?);
            let mutex = OwnedHandle(CreateMutexW(None, false, &mutex_name)?);
            if GetLastError() == ERROR_ALREADY_EXISTS {
                SetEvent(activate.0)?;
                return Ok(Claim::ActivatedPrimary);
            }
            let stop = OwnedHandle(CreateEventW(None, true, false, PCWSTR::null())?);
            Ok(Claim::Primary(Self {
                _mutex: mutex,
                activate,
                stop,
                watcher: None,
            }))
        }
    }

    pub fn watch(&mut self, window: HWND) -> Result<()> {
        let window_address = window.0 as usize;
        let activate_address = self.activate.0.0 as usize;
        let stop_address = self.stop.0.0 as usize;
        self.watcher = Some(
            thread::Builder::new()
                .name("sidebar-activation".into())
                .spawn(move || {
                    let handles = [
                        HANDLE(stop_address as *mut _),
                        HANDLE(activate_address as *mut _),
                    ];
                    // SAFETY: Instance::drop signals stop and joins this waiter before closing either handle.
                    unsafe {
                        while WaitForMultipleObjects(&handles, false, INFINITE).0
                            == WAIT_OBJECT_0.0 + 1
                        {
                            let _ = PostMessageW(
                                Some(HWND(window_address as *mut _)),
                                ACTIVATE_WINDOW,
                                WPARAM(0),
                                LPARAM(0),
                            );
                        }
                    }
                })
                .map_err(|error| {
                    Error::new(windows::Win32::Foundation::E_FAIL, error.to_string())
                })?,
        );
        Ok(())
    }
}

fn namespace(identifier: &str, portable_data: Option<&Path>) -> String {
    if let Some(path) = portable_data {
        // Hash the canonical UTF-16 path using a fixed algorithm across release builds.
        let id = path
            .as_os_str()
            .encode_wide()
            .fold(0xcbf29ce484222325u64, |hash, unit| {
                (hash ^ u64::from(unit)).wrapping_mul(0x00000100000001b3)
            });
        format!(r"Local\{identifier}.Portable.{id:016x}")
    } else {
        format!(r"Local\{identifier}")
    }
}

impl Drop for Instance {
    fn drop(&mut self) {
        if let Some(watcher) = self.watcher.take() {
            // SAFETY: The stop event is still owned by this instance.
            let _ = unsafe { SetEvent(self.stop.0) };
            let _ = watcher.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::Threading::WaitForSingleObject;

    #[test]
    fn second_start_signals_the_first_even_before_its_window_is_ready() -> Result<()> {
        let name = format!(r"Local\ente-auth-sidebar-test-{}", std::process::id());
        let Claim::Primary(primary) = Instance::claim_named(&name)? else {
            panic!("test name in use");
        };
        assert!(matches!(
            Instance::claim_named(&name)?,
            Claim::ActivatedPrimary
        ));
        // SAFETY: The primary still owns this event.
        assert_eq!(
            unsafe { WaitForSingleObject(primary.activate.0, 0) },
            WAIT_OBJECT_0
        );
        drop(primary);
        assert!(matches!(Instance::claim_named(&name)?, Claim::Primary(_)));
        Ok(())
    }

    #[test]
    fn installed_and_portable_namespaces_are_distinct() {
        let id = "io.github.enteauthsidebar";
        let a = Path::new(r"D:\Portable\Auth A\Data");
        let b = Path::new(r"D:\Portable\Auth B\Data");
        assert_eq!(namespace(id, None), r"Local\io.github.enteauthsidebar");
        assert_ne!(namespace(id, Some(a)), namespace(id, None));
        assert_ne!(namespace(id, Some(a)), namespace(id, Some(b)));
    }
}
