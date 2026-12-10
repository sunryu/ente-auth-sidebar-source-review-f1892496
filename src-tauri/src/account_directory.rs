use std::{
    ffi::c_void,
    fs, io,
    mem::size_of,
    path::{Path, PathBuf},
};
use windows::{
    Win32::{
        Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, HANDLE, HLOCAL, LocalFree},
        Security::{
            Authorization::{
                ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
                GetNamedSecurityInfoW, SDDL_REVISION_1, SE_FILE_OBJECT,
            },
            EqualSid, GetTokenInformation, OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID,
            SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER, TokenUser,
        },
        Storage::FileSystem::CreateDirectoryW,
        System::Threading::{GetCurrentProcess, OpenProcessToken},
    },
    core::{HRESULT, HSTRING, PWSTR},
};

struct LocalAllocation(*mut c_void);

impl Drop for LocalAllocation {
    fn drop(&mut self) {
        // SAFETY: This owns an allocation returned by a Win32 security API using LocalAlloc.
        unsafe {
            LocalFree(Some(HLOCAL(self.0)));
        }
    }
}

fn token_data() -> io::Result<Vec<usize>> {
    let mut token = HANDLE::default();
    // SAFETY: GetCurrentProcess returns a borrowed pseudo-handle; token is a writable out-pointer.
    unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) }
        .map_err(io::Error::other)?;
    let mut bytes = 0;
    // SAFETY: The sizing call writes only to bytes. The aligned buffer remains live on success.
    let result = unsafe {
        let _ = GetTokenInformation(token, TokenUser, None, 0, &mut bytes);
        let mut data = vec![0usize; (bytes as usize).div_ceil(size_of::<usize>())];
        let result = GetTokenInformation(
            token,
            TokenUser,
            Some(data.as_mut_ptr().cast()),
            bytes,
            &mut bytes,
        );
        let _ = CloseHandle(token);
        result.map(|()| data)
    };
    result.map_err(io::Error::other)
}

fn sid_text(sid: PSID) -> io::Result<String> {
    let mut value = PWSTR::null();
    // SAFETY: sid points into the live TOKEN_USER buffer; value receives a LocalAlloc string.
    unsafe { ConvertSidToStringSidW(sid, &mut value) }.map_err(io::Error::other)?;
    let _allocation = LocalAllocation(value.0.cast());
    // SAFETY: The converted SID is a NUL-terminated wide string.
    unsafe { value.to_string() }.map_err(io::Error::other)
}

pub fn prepare(root: &Path) -> io::Result<PathBuf> {
    crate::webview_security::reject_reparse(&fs::symlink_metadata(root)?, true)?;
    let root = fs::canonicalize(root)?;
    let token = token_data()?;
    // SAFETY: GetTokenInformation wrote a TOKEN_USER with a SID owned by this aligned buffer.
    let sid = unsafe { (*token.as_ptr().cast::<TOKEN_USER>()).User.Sid };
    let text = sid_text(sid)?;
    let home = root.join(&text);
    let path = HSTRING::from(home.as_os_str());
    let sddl = HSTRING::from(format!(
        "O:{text}D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FA;;;{text})"
    ));
    let mut descriptor = PSECURITY_DESCRIPTOR::default();
    // SAFETY: The SDDL comes from the current token's SID and the descriptor is an out-pointer.
    unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            &sddl,
            SDDL_REVISION_1,
            &mut descriptor,
            None,
        )
    }
    .map_err(io::Error::other)?;
    let _allocation = LocalAllocation(descriptor.0);
    let attributes = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor.0,
        bInheritHandle: false.into(),
    };
    // SAFETY: Both the absolute path and the private security descriptor live through the call.
    match unsafe { CreateDirectoryW(&path, Some(&attributes)) } {
        Ok(()) => (),
        Err(error) if error.code() == HRESULT::from_win32(ERROR_ALREADY_EXISTS.0) => (),
        Err(error) => return Err(io::Error::other(error)),
    }
    crate::webview_security::reject_reparse(&fs::symlink_metadata(&home)?, true)?;
    if fs::canonicalize(&home)? != home {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Unexpected account data path.",
        ));
    }
    let mut owner = PSID::default();
    let mut security = PSECURITY_DESCRIPTOR::default();
    // SAFETY: The output SID lives inside the LocalAlloc descriptor returned on success.
    unsafe {
        GetNamedSecurityInfoW(
            &path,
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION,
            Some(&mut owner),
            None,
            None,
            None,
            &mut security,
        )
    }
    .ok()
    .map_err(io::Error::other)?;
    let _allocation = LocalAllocation(security.0);
    // SAFETY: Both owner and sid point into live Win32 API buffers.
    if unsafe { EqualSid(owner, sid) }.is_err() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "The account data directory belongs to another Windows user.",
        ));
    }
    Ok(home)
}
