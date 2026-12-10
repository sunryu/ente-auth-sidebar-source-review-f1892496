use std::{fs, io, path::PathBuf};

use windows::{
    Security::Credentials::UI::{UserConsentVerificationResult, UserConsentVerifier},
    Win32::{
        Foundation::HWND,
        System::{
            RemoteDesktop::{
                WTS_CURRENT_SESSION, WTS_SESSIONSTATE_UNLOCK, WTSActive, WTSFreeMemory, WTSINFOEXW,
                WTSQuerySessionInformationW, WTSSessionInfoEx,
            },
            WinRT::IUserConsentVerifierInterop,
        },
    },
    core::{HSTRING, PWSTR, Result, factory},
};
use windows_future::{AsyncOperationCompletedHandler, IAsyncOperation};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Profile {
    Regular,
    Protected,
}

impl Profile {
    pub fn directory(self) -> &'static str {
        match self {
            Self::Regular => "auth",
            Self::Protected => "auth-hello",
        }
    }
}

pub struct Preference {
    marker: PathBuf,
    enabled: bool,
}

impl Preference {
    pub fn load(marker: PathBuf) -> io::Result<Self> {
        let enabled = match fs::symlink_metadata(&marker) {
            Ok(metadata) => {
                crate::webview_security::validate_marker(&metadata)?;
                true
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => false,
            Err(error) => return Err(error),
        };
        Ok(Self { marker, enabled })
    }

    pub fn enabled(&self) -> bool {
        self.enabled
    }

    pub fn toggle(&mut self) -> io::Result<bool> {
        if self.enabled {
            match fs::remove_file(&self.marker) {
                Ok(()) => (),
                Err(error) if error.kind() == io::ErrorKind::NotFound => (),
                Err(error) => return Err(error),
            }
        } else {
            fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&self.marker)?;
        }
        self.enabled = !self.enabled;
        Ok(self.enabled)
    }
}

pub type VerificationOperation = IAsyncOperation<UserConsentVerificationResult>;

pub fn session_unlocked() -> bool {
    let mut buffer = PWSTR::null();
    let mut bytes = 0;
    // SAFETY: WTS allocates the buffer on success. Only fields needed for the lock check are read.
    unsafe {
        if WTSQuerySessionInformationW(
            None,
            WTS_CURRENT_SESSION,
            WTSSessionInfoEx,
            &mut buffer,
            &mut bytes,
        )
        .is_err()
            || buffer.is_null()
        {
            return false;
        }
        let unlocked = if bytes as usize >= size_of::<WTSINFOEXW>() {
            let info = &*buffer.0.cast::<WTSINFOEXW>();
            if info.Level == 1 {
                let state = &info.Data.WTSInfoExLevel1;
                state.SessionState == WTSActive
                    && state.SessionFlags == WTS_SESSIONSTATE_UNLOCK as i32
            } else {
                false
            }
        } else {
            false
        };
        WTSFreeMemory(buffer.0.cast());
        unlocked
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Regular,
    Locked,
    Verifying,
    Unlocked,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Permit {
    generation: u64,
    profile: Profile,
}

impl Permit {
    pub fn profile(self) -> Profile {
        self.profile
    }
}

pub struct Gate {
    state: State,
    generation: u64,
}

impl Gate {
    pub fn new(protected: bool) -> Self {
        let state = if protected {
            State::Locked
        } else {
            State::Regular
        };
        Self {
            state,
            generation: 0,
        }
    }

    pub fn is_locked(&self) -> bool {
        matches!(self.state, State::Locked | State::Verifying)
    }

    pub fn can_request(&self) -> bool {
        self.state == State::Locked
    }

    pub fn can_lock(&self) -> bool {
        self.state == State::Unlocked
    }

    pub fn begin(&mut self) -> Option<u64> {
        if !self.can_request() {
            return None;
        }
        self.generation = self.generation.wrapping_add(1);
        self.state = State::Verifying;
        Some(self.generation)
    }

    pub fn finish(&mut self, ticket: u64, verified: bool) -> bool {
        if !self.verifying(ticket) {
            return false;
        }
        self.state = if verified {
            State::Unlocked
        } else {
            State::Locked
        };
        true
    }

    pub fn verifying(&self, ticket: u64) -> bool {
        self.state == State::Verifying && self.generation == ticket
    }

    pub fn lock(&mut self) -> bool {
        if matches!(self.state, State::Regular | State::Locked) {
            return false;
        }
        self.state = State::Locked;
        true
    }

    pub fn permit(&self) -> Option<Permit> {
        let profile = match self.state {
            State::Regular => Profile::Regular,
            State::Unlocked => Profile::Protected,
            State::Locked | State::Verifying => return None,
        };
        Some(Permit {
            generation: self.generation,
            profile,
        })
    }
}

#[derive(Clone, Copy)]
pub enum Verification {
    Verified,
    Canceled,
    Unavailable,
    Failed,
}

impl Verification {
    fn from_result(result: Result<UserConsentVerificationResult>) -> Self {
        match result {
            Ok(UserConsentVerificationResult::Verified) => Self::Verified,
            Ok(UserConsentVerificationResult::Canceled) => Self::Canceled,
            Ok(
                UserConsentVerificationResult::NotConfiguredForUser
                | UserConsentVerificationResult::DeviceNotPresent
                | UserConsentVerificationResult::DisabledByPolicy,
            ) => Self::Unavailable,
            _ => Self::Failed,
        }
    }
}

pub fn request_verification(
    window: HWND,
    complete: impl Fn(Verification) + Send + 'static,
) -> Result<VerificationOperation> {
    let interop = factory::<UserConsentVerifier, IUserConsentVerifierInterop>()?;
    let prompt = HSTRING::from("Unlock Ente Auth Sidebar to use saved passwords.");
    // SAFETY: This STA owns the visible parent HWND. Windows owns the PIN/biometric prompt.
    let operation: VerificationOperation =
        unsafe { interop.RequestVerificationForWindowAsync(window, &prompt)? };
    let handler = AsyncOperationCompletedHandler::<UserConsentVerificationResult>::new(
        move |operation, _| {
            let result = operation.ok().and_then(|operation| operation.GetResults());
            complete(Verification::from_result(result));
            Ok(())
        },
    );
    if let Err(error) = operation.SetCompleted(&handler) {
        let _ = operation.Cancel();
        return Err(error);
    }
    Ok(operation)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protected_profile_requires_successful_verification() {
        let mut gate = Gate::new(true);
        assert_eq!(gate.permit(), None);
        let first = gate.begin().unwrap();
        assert_eq!(gate.begin(), None);
        assert_eq!(gate.permit(), None);
        assert!(gate.finish(first, false));
        assert_eq!(gate.permit(), None);
        let second = gate.begin().unwrap();
        assert!(!gate.finish(first, true));
        assert!(gate.finish(second, true));
        assert_eq!(gate.permit().unwrap().profile(), Profile::Protected);
    }

    #[test]
    fn session_lock_invalidates_pending_verification_and_old_browser_callbacks() {
        let mut gate = Gate::new(true);
        let interrupted = gate.begin().unwrap();
        assert!(gate.lock());
        assert!(!gate.finish(interrupted, true));
        let first = gate.begin().unwrap();
        assert!(gate.finish(first, true));
        let old = gate.permit().unwrap();
        assert!(gate.lock());
        assert_eq!(gate.permit(), None);
        let next = gate.begin().unwrap();
        assert!(gate.finish(next, true));
        assert_ne!(gate.permit(), Some(old));
    }

    #[test]
    fn regular_mode_never_opens_the_protected_profile() {
        let mut gate = Gate::new(false);
        assert_eq!(gate.begin(), None);
        assert!(!gate.finish(0, true));
        assert!(!gate.lock());
        assert_eq!(gate.permit().unwrap().profile(), Profile::Regular);
        assert_ne!(Profile::Regular.directory(), Profile::Protected.directory());
    }

    #[test]
    fn remember_preference_uses_only_an_empty_regular_marker() {
        let path =
            std::env::temp_dir().join(format!("ente-auth-audit-marker-{}", std::process::id()));
        let mut preference = Preference::load(path.clone()).unwrap();
        assert!(!preference.enabled());
        assert!(preference.toggle().unwrap());
        assert_eq!(fs::metadata(&path).unwrap().len(), 0);
        assert!(!preference.toggle().unwrap());
        assert!(!path.exists());
        fs::write(&path, b"fixture").unwrap();
        assert!(Preference::load(path.clone()).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"fixture");
        fs::remove_file(path).unwrap();
    }
}
