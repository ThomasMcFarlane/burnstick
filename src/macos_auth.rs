//! In-process macOS privilege elevation via Apple's `Security.framework`.
//!
//! Calling `AuthorizationCreate` and `AuthorizationExecuteWithPrivileges`
//! directly from `Burnstick.app` displays "Burnstick wants to make changes"
//! with Burnstick's app icon instead of spawning an external `osascript`
//! process.

#[cfg(target_os = "macos")]
mod imp {
    use anyhow::{anyhow, bail, Context, Result};
    use std::ffi::{c_char, c_int, c_void, CString};
    use std::path::Path;
    use std::ptr;

    type OSStatus = i32;
    type AuthorizationRef = *mut c_void;
    type AuthorizationFlags = u32;

    const ERR_AUTHORIZATION_SUCCESS: OSStatus = 0;
    const ERR_AUTHORIZATION_CANCELED: OSStatus = -60006;
    const K_AUTHORIZATION_FLAG_DEFAULTS: AuthorizationFlags = 0;
    const K_AUTHORIZATION_FLAG_DESTROY_RIGHTS: AuthorizationFlags = 1 << 3;

    #[link(name = "Security", kind = "framework")]
    extern "C" {
        fn AuthorizationCreate(
            rights: *const c_void,
            environment: *const c_void,
            flags: AuthorizationFlags,
            authorization: *mut AuthorizationRef,
        ) -> OSStatus;

        fn AuthorizationExecuteWithPrivileges(
            authorization: AuthorizationRef,
            path_to_tool: *const c_char,
            options: AuthorizationFlags,
            arguments: *const *const c_char,
            communications_pipe: *mut *mut libc::FILE,
        ) -> OSStatus;

        fn AuthorizationFree(
            authorization: AuthorizationRef,
            flags: AuthorizationFlags,
        ) -> OSStatus;
    }

    /// Execute `tool_path` with `args` as root using macOS's native in-process
    /// `Security.framework` authorization dialog attributed to Burnstick.
    pub fn execute_privileged(tool_path: &Path, args: &[String]) -> Result<String> {
        let tool_c = CString::new(tool_path.to_string_lossy().as_bytes())
            .context("encode privileged tool path")?;
        let mut arg_cstrings = Vec::with_capacity(args.len());
        for arg in args {
            arg_cstrings.push(CString::new(arg.as_bytes()).context("encode tool argument")?);
        }
        let mut arg_ptrs: Vec<*const c_char> = arg_cstrings.iter().map(|s| s.as_ptr()).collect();
        arg_ptrs.push(ptr::null());

        let mut auth_ref: AuthorizationRef = ptr::null_mut();
        // SAFETY: Passing valid pointers to Apple's Security.framework C API.
        let create_status = unsafe {
            AuthorizationCreate(
                ptr::null(),
                ptr::null(),
                K_AUTHORIZATION_FLAG_DEFAULTS,
                &mut auth_ref,
            )
        };
        if create_status != ERR_AUTHORIZATION_SUCCESS || auth_ref.is_null() {
            bail!("macOS AuthorizationCreate failed with OSStatus {create_status}");
        }

        let mut pipe: *mut libc::FILE = ptr::null_mut();
        // SAFETY: `auth_ref`, `tool_c`, and null-terminated `arg_ptrs` are valid for the call.
        let exec_status = unsafe {
            AuthorizationExecuteWithPrivileges(
                auth_ref,
                tool_c.as_ptr(),
                K_AUTHORIZATION_FLAG_DEFAULTS,
                arg_ptrs.as_ptr(),
                &mut pipe,
            )
        };

        // SAFETY: Always release `auth_ref` obtained from `AuthorizationCreate`.
        unsafe {
            AuthorizationFree(auth_ref, K_AUTHORIZATION_FLAG_DESTROY_RIGHTS);
        }

        if exec_status == ERR_AUTHORIZATION_CANCELED {
            bail!("Administrator authorization was cancelled.");
        }
        if exec_status != ERR_AUTHORIZATION_SUCCESS {
            bail!("macOS AuthorizationExecuteWithPrivileges failed with OSStatus {exec_status}");
        }

        let mut output_bytes = Vec::new();
        if !pipe.is_null() {
            let mut buf = [0u8; 4096];
            loop {
                // SAFETY: Reading from valid `FILE*` returned by Security.framework.
                let n =
                    unsafe { libc::fread(buf.as_mut_ptr().cast::<c_void>(), 1, buf.len(), pipe) };
                if n == 0 {
                    break;
                }
                output_bytes.extend_from_slice(&buf[..n]);
            }
            // SAFETY: Closing `FILE*` returned by Security.framework.
            unsafe {
                libc::fclose(pipe);
            }
        }

        // Reap the privileged child process and check its exit status.
        let mut status: c_int = 0;
        // SAFETY: Waiting for the child spawned by AuthorizationExecuteWithPrivileges.
        let waited = unsafe { libc::wait(&mut status) };

        let output_text = String::from_utf8_lossy(&output_bytes).trim().to_string();
        if waited > 0 {
            if libc::WIFEXITED(status) {
                let code = libc::WEXITSTATUS(status);
                if code == 0 {
                    return Ok(output_text);
                }
                if output_text.is_empty() {
                    return Err(anyhow!("burnstick exited with status {code}"));
                }
                return Err(anyhow!("{output_text}"));
            }
            if libc::WIFSIGNALED(status) {
                let sig = libc::WTERMSIG(status);
                return Err(anyhow!(
                    "burnstick terminated by signal {sig}{}",
                    if output_text.is_empty() {
                        String::new()
                    } else {
                        format!(": {output_text}")
                    }
                ));
            }
        }

        if output_text.contains("Error:") {
            return Err(anyhow!("{output_text}"));
        }
        Ok(output_text)
    }
}

#[cfg(target_os = "macos")]
pub use imp::execute_privileged;
