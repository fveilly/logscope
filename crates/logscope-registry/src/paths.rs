//! Private per-user state directory (spec section 10.3, ADR-0005).

use std::path::{Path, PathBuf};

use logscope_model::{Error, Result};

fn non_empty_env(name: &str) -> Option<PathBuf> {
    std::env::var_os(name)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

/// State directory: `LOGSCOPE_HOME`, otherwise
/// - Linux/Unix: `$XDG_STATE_HOME/logscope`, by default `~/.local/state/logscope`;
/// - Windows: `%LOCALAPPDATA%\LogScope`.
pub fn default_state_dir() -> Result<PathBuf> {
    if let Some(home) = non_empty_env("LOGSCOPE_HOME") {
        return Ok(home);
    }
    #[cfg(windows)]
    {
        non_empty_env("LOCALAPPDATA")
            .map(|p| p.join("LogScope"))
            .ok_or_else(|| Error::Internal("LOCALAPPDATA is not set; set LOGSCOPE_HOME".into()))
    }
    #[cfg(not(windows))]
    {
        if let Some(state) = non_empty_env("XDG_STATE_HOME") {
            return Ok(state.join("logscope"));
        }
        non_empty_env("HOME")
            .map(|h| h.join(".local").join("state").join("logscope"))
            .ok_or_else(|| Error::Internal("HOME is not set; set LOGSCOPE_HOME".into()))
    }
}

/// Creates the directory if needed and makes it private to the current user: permissions
/// 0700 on Unix; on Windows, a protected DACL that grants full access to the current user and
/// SYSTEM only, inherited by what the directory holds (ADR-0005, ADR-0054).
pub fn ensure_private_dir(path: &Path) -> Result<()> {
    std::fs::create_dir_all(path).map_err(|e| Error::io(path, e))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
            .map_err(|e| Error::io(path, e))?;
    }
    #[cfg(windows)]
    acl::make_private(path).map_err(|e| Error::io(path, e))?;
    Ok(())
}

/// Windows ACLs: the workspace's only `unsafe` calls of this crate, allowed by ADR-0008 as a
/// local exception; each block states why it is sound.
#[cfg(windows)]
#[allow(unsafe_code)]
mod acl {
    use std::ffi::OsStr;
    use std::io;
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;
    use std::ptr::null_mut;

    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, LocalFree};
    use windows_sys::Win32::Security::Authorization::{
        ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
        SDDL_REVISION_1,
    };
    use windows_sys::Win32::Security::{
        DACL_SECURITY_INFORMATION, GetTokenInformation, PROTECTED_DACL_SECURITY_INFORMATION,
        PSECURITY_DESCRIPTOR, SetFileSecurityW, TOKEN_QUERY, TOKEN_USER, TokenUser,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    use windows_sys::core::PWSTR;

    fn wide(s: &OsStr) -> Vec<u16> {
        s.encode_wide().chain(Some(0)).collect()
    }

    /// The current user's SID in its string form (`S-1-5-21-...`).
    fn user_sid() -> io::Result<String> {
        let mut token: HANDLE = null_mut();
        // SAFETY: GetCurrentProcess returns a pseudo-handle that needs no closing; `token` is
        // written on success and closed below.
        if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut len = 0u32;
        // SAFETY: a null buffer of length 0 only asks for the size needed, written to `len`.
        unsafe { GetTokenInformation(token, TokenUser, null_mut(), 0, &mut len) };
        // u64 elements: aligned for TOKEN_USER, which holds pointers.
        let mut buffer = vec![0u64; (len as usize).div_ceil(8)];
        // SAFETY: `buffer` holds at least `len` writable bytes, aligned for TOKEN_USER.
        let ok = unsafe {
            GetTokenInformation(token, TokenUser, buffer.as_mut_ptr().cast(), len, &mut len)
        };
        let error = io::Error::last_os_error();
        // SAFETY: `token` was opened above and is closed exactly once.
        unsafe { CloseHandle(token) };
        if ok == 0 {
            return Err(error);
        }
        // SAFETY: on success the buffer starts with a TOKEN_USER whose SID points into the
        // buffer, which outlives this reference.
        let user = unsafe { &*buffer.as_ptr().cast::<TOKEN_USER>() };
        let mut text: PWSTR = null_mut();
        // SAFETY: the SID is valid while `buffer` lives; `text` is allocated by the call and
        // freed below with LocalFree.
        if unsafe { ConvertSidToStringSidW(user.User.Sid, &mut text) } == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: on success `text` is a NUL-terminated wide string; it is read before it is
        // freed, exactly once.
        let sid = unsafe {
            let len = (0..).take_while(|&i| *text.add(i) != 0).count();
            let sid = String::from_utf16_lossy(std::slice::from_raw_parts(text, len));
            LocalFree(text.cast());
            sid
        };
        Ok(sid)
    }

    /// Replaces the directory's DACL: full access for the current user and SYSTEM, inherited
    /// by files and subdirectories, and no ACE inherited from the parent.
    pub fn make_private(path: &Path) -> io::Result<()> {
        let sddl = format!("D:P(A;OICI;FA;;;{})(A;OICI;FA;;;SY)", user_sid()?);
        let sddl = wide(OsStr::new(&sddl));
        let mut descriptor: PSECURITY_DESCRIPTOR = null_mut();
        // SAFETY: `sddl` is NUL-terminated; `descriptor` is allocated by the call and freed
        // below with LocalFree; the size output is optional.
        let ok = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                SDDL_REVISION_1,
                &mut descriptor,
                null_mut(),
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        let name = wide(path.as_os_str());
        // SAFETY: `name` is NUL-terminated and `descriptor` a valid self-relative descriptor
        // returned by the conversion above.
        let ok = unsafe {
            SetFileSecurityW(
                name.as_ptr(),
                DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                descriptor,
            )
        };
        let error = io::Error::last_os_error();
        // SAFETY: `descriptor` was allocated by the conversion and is freed exactly once.
        unsafe { LocalFree(descriptor) };
        if ok == 0 {
            return Err(error);
        }
        Ok(())
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use windows_sys::Win32::Security::Authorization::ConvertSecurityDescriptorToStringSecurityDescriptorW;
        use windows_sys::Win32::Security::GetFileSecurityW;

        /// The directory's DACL in SDDL form.
        fn dacl(path: &Path) -> String {
            let name = wide(path.as_os_str());
            let mut len = 0u32;
            // SAFETY: a null buffer of length 0 only asks for the size needed.
            unsafe {
                GetFileSecurityW(
                    name.as_ptr(),
                    DACL_SECURITY_INFORMATION,
                    null_mut(),
                    0,
                    &mut len,
                )
            };
            let mut buffer = vec![0u64; (len as usize).div_ceil(8)];
            // SAFETY: `buffer` holds at least `len` writable, aligned bytes.
            let ok = unsafe {
                GetFileSecurityW(
                    name.as_ptr(),
                    DACL_SECURITY_INFORMATION,
                    buffer.as_mut_ptr().cast(),
                    len,
                    &mut len,
                )
            };
            assert_ne!(ok, 0, "{}", io::Error::last_os_error());
            to_sddl(buffer.as_mut_ptr().cast())
        }

        /// The DACL of a valid descriptor in SDDL form, as Windows writes it: well-known
        /// SIDs become aliases (`LA` for the built-in Administrator, as on CI runners).
        fn to_sddl(descriptor: PSECURITY_DESCRIPTOR) -> String {
            let mut text: PWSTR = null_mut();
            // SAFETY: `descriptor` is valid; `text` is freed with LocalFree.
            let ok = unsafe {
                ConvertSecurityDescriptorToStringSecurityDescriptorW(
                    descriptor,
                    SDDL_REVISION_1,
                    DACL_SECURITY_INFORMATION,
                    &mut text,
                    null_mut(),
                )
            };
            assert_ne!(ok, 0, "{}", io::Error::last_os_error());
            // SAFETY: `text` is NUL-terminated, read once, then freed once.
            unsafe {
                let len = (0..).take_while(|&i| *text.add(i) != 0).count();
                let s = String::from_utf16_lossy(std::slice::from_raw_parts(text, len));
                LocalFree(text.cast());
                s
            }
        }

        /// `sddl` as Windows writes it back, so that a SID with an alias compares equal.
        fn normalized(sddl: &str) -> String {
            let text = wide(OsStr::new(sddl));
            let mut descriptor: PSECURITY_DESCRIPTOR = null_mut();
            // SAFETY: `text` is NUL-terminated; `descriptor` is freed below with LocalFree.
            let ok = unsafe {
                ConvertStringSecurityDescriptorToSecurityDescriptorW(
                    text.as_ptr(),
                    SDDL_REVISION_1,
                    &mut descriptor,
                    null_mut(),
                )
            };
            assert_ne!(ok, 0, "{}", io::Error::last_os_error());
            let s = to_sddl(descriptor);
            // SAFETY: allocated by the conversion above, freed exactly once.
            unsafe { LocalFree(descriptor) };
            s
        }

        #[test]
        fn a_private_directory_grants_only_the_user_and_system() {
            let root = tempfile::tempdir().unwrap();
            let dir = root.path().join("state");
            crate::ensure_private_dir(&dir).unwrap();
            let sid = user_sid().unwrap();
            assert_eq!(
                dacl(&dir),
                normalized(&format!("D:P(A;OICI;FA;;;{sid})(A;OICI;FA;;;SY)"))
            );
            // What it holds gets the same two entries (whether marked inherited or not).
            let inner = dir.join("index");
            std::fs::create_dir(&inner).unwrap();
            let entries = |sddl: String| sddl[sddl.find('(').unwrap()..].replace("OICIID", "OICI");
            assert_eq!(entries(dacl(&inner)), entries(dacl(&dir)));
        }
    }
}
