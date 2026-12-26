//! OS Process-Tree Sandbox (`sandbox.rs`, Fase 15).
//!
//! - **Windows**: RAII `ProcessSandboxGuard` backed by a Win32 Job Object configured with
//!   `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` (plus optional `JOB_OBJECT_LIMIT_JOB_MEMORY` and
//!   `JOB_OBJECT_LIMIT_ACTIVE_PROCESS`). Dropping the guard or calling `terminate()` kills
//!   the entire process tree (parent + grandchildren) atomically.
//! - **POSIX**: Process-group isolation (`SIGTERM` -> `SIGKILL`).

use serde::{Deserialize, Serialize};

use crate::{OsError, OsResult};

/// Resource and lifecycle limits applied to a sandboxed child process tree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SandboxLimits {
    pub kill_on_close: bool,
    pub max_memory_mb: Option<u64>,
    pub max_active_processes: Option<u32>,
}

impl Default for SandboxLimits {
    fn default() -> Self {
        Self {
            kill_on_close: true,
            max_memory_mb: None,
            max_active_processes: None,
        }
    }
}

#[cfg(windows)]
mod platform {
    #![allow(unsafe_code)]

    use std::ffi::c_void;
    use std::mem::size_of;
    use std::ptr;

    use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, HANDLE, STILL_ACTIVE};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_ACTIVE_PROCESS,
        JOB_OBJECT_LIMIT_JOB_MEMORY, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
        SetInformationJobObject, TerminateJobObject,
    };
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SET_QUOTA,
        PROCESS_TERMINATE,
    };

    use super::SandboxLimits;
    use crate::{OsError, OsResult};

    /// RAII guard owning a Win32 Job Object handle (`HANDLE`).
    pub struct ProcessSandboxGuard {
        job: HANDLE,
        kill_on_close: bool,
    }

    // SAFETY: Win32 kernel Job Object handles are thread-safe OS objects; `CloseHandle`,
    // `AssignProcessToJobObject`, and `TerminateJobObject` may be invoked from any thread.
    unsafe impl Send for ProcessSandboxGuard {}
    unsafe impl Sync for ProcessSandboxGuard {}

    impl ProcessSandboxGuard {
        /// Create a new Win32 Job Object with `limits` and attach `pid` (and all its future
        /// descendant processes) to the job.
        pub fn attach_pid(pid: u32, limits: &SandboxLimits) -> OsResult<Self> {
            // SAFETY: Creating an unnamed Job Object with default security attributes is safe.
            let job = unsafe { CreateJobObjectW(ptr::null(), ptr::null()) };
            if job.is_null() {
                let code = unsafe { GetLastError() };
                return Err(OsError::Sandbox(format!(
                    "CreateJobObjectW failed with Win32 error {code}"
                )));
            }

            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
            let mut flags = 0u32;
            if limits.kill_on_close {
                flags |= JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            }
            if let Some(mb) = limits.max_memory_mb
                && mb > 0
            {
                flags |= JOB_OBJECT_LIMIT_JOB_MEMORY;
                info.JobMemoryLimit = (mb as usize).saturating_mul(1024 * 1024);
            }
            if let Some(max_procs) = limits.max_active_processes
                && max_procs > 0
            {
                flags |= JOB_OBJECT_LIMIT_ACTIVE_PROCESS;
                info.BasicLimitInformation.ActiveProcessLimit = max_procs;
            }
            info.BasicLimitInformation.LimitFlags = flags;

            // SAFETY: `job` is a valid Job Object handle and `info` is properly initialized
            // with exact byte size `size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>()`.
            let ok_info = unsafe {
                SetInformationJobObject(
                    job,
                    JobObjectExtendedLimitInformation,
                    (&info as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast::<c_void>(),
                    size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                )
            };
            if ok_info == 0 {
                let code = unsafe { GetLastError() };
                unsafe { CloseHandle(job) };
                return Err(OsError::Sandbox(format!(
                    "SetInformationJobObject failed with Win32 error {code}"
                )));
            }

            let guard = Self {
                job,
                kill_on_close: limits.kill_on_close,
            };
            guard.assign_pid(pid)?;
            Ok(guard)
        }

        /// Assign an additional process ID to this Job Object.
        pub fn assign_pid(&self, pid: u32) -> OsResult<()> {
            // SAFETY: Opening a process handle with SET_QUOTA | TERMINATE rights is safe.
            let proc_handle = unsafe { OpenProcess(PROCESS_SET_QUOTA | PROCESS_TERMINATE, 0, pid) };
            if proc_handle.is_null() {
                let code = unsafe { GetLastError() };
                return Err(OsError::Sandbox(format!(
                    "OpenProcess({pid}) failed with Win32 error {code}"
                )));
            }
            // SAFETY: Both `self.job` and `proc_handle` are valid Win32 handles.
            let ok = unsafe { AssignProcessToJobObject(self.job, proc_handle) };
            let err_code = if ok == 0 {
                unsafe { GetLastError() }
            } else {
                0
            };
            // SAFETY: `proc_handle` is non-null and owned exclusively by this function.
            unsafe { CloseHandle(proc_handle) };
            if ok == 0 {
                return Err(OsError::Sandbox(format!(
                    "AssignProcessToJobObject({pid}) failed with Win32 error {err_code}"
                )));
            }
            Ok(())
        }

        /// Atomically terminate every process in this Job Object's process tree.
        pub fn terminate(&self) -> OsResult<()> {
            // SAFETY: `self.job` is a valid Job Object handle owned by `self`.
            let ok = unsafe { TerminateJobObject(self.job, 1) };
            if ok == 0 {
                let code = unsafe { GetLastError() };
                return Err(OsError::Sandbox(format!(
                    "TerminateJobObject failed with Win32 error {code}"
                )));
            }
            Ok(())
        }

        /// Prevent `Drop` from terminating the job (used after normal child completion).
        pub fn disarm(&mut self) {
            self.kill_on_close = false;
        }
    }

    impl Drop for ProcessSandboxGuard {
        fn drop(&mut self) {
            if !self.job.is_null() {
                if self.kill_on_close {
                    // SAFETY: Terminating and closing our owned Job Object handle on drop.
                    unsafe {
                        let _ = TerminateJobObject(self.job, 1);
                    }
                }
                // SAFETY: `self.job` is non-null and closed exactly once in Drop.
                unsafe {
                    let _ = CloseHandle(self.job);
                }
                self.job = ptr::null_mut();
            }
        }
    }

    /// Check whether a Windows PID is currently alive (`STILL_ACTIVE`).
    pub fn is_pid_alive(pid: u32) -> bool {
        // SAFETY: Querying process exit code with limited info rights is safe.
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if handle.is_null() {
            return false;
        }
        let mut exit_code: u32 = 0;
        // SAFETY: `handle` is valid and `exit_code` is a valid writable `u32`.
        let ok = unsafe { GetExitCodeProcess(handle, &mut exit_code) };
        unsafe { CloseHandle(handle) };
        ok != 0 && exit_code == STILL_ACTIVE as u32
    }
}

#[cfg(not(windows))]
mod platform {
    use std::process::Command;

    use super::SandboxLimits;
    use crate::OsResult;

    /// POSIX process-group sandbox guard (`SIGTERM` -> `SIGKILL` on terminate/drop).
    pub struct ProcessSandboxGuard {
        pid: u32,
        kill_on_close: bool,
    }

    impl ProcessSandboxGuard {
        pub fn attach_pid(pid: u32, limits: &SandboxLimits) -> OsResult<Self> {
            Ok(Self {
                pid,
                kill_on_close: limits.kill_on_close,
            })
        }

        pub fn assign_pid(&self, _pid: u32) -> OsResult<()> {
            Ok(())
        }

        pub fn terminate(&self) -> OsResult<()> {
            // Never signal init (1), process group 0 (self), or our own PID.
            if self.pid <= 1 || self.pid == std::process::id() {
                return Ok(());
            }
            let neg = format!("-{}", self.pid);
            let pid_str = self.pid.to_string();
            // Always pass `--` before negative PGID so procps-ng `kill` never parses
            // `-<pid>` as an option flag and accidentally signals the caller's process group.
            let _ = Command::new("kill").args(["-TERM", "--", &neg]).status();
            let _ = Command::new("kill").args(["-KILL", "--", &neg]).status();
            let _ = Command::new("kill")
                .args(["-KILL", "--", &pid_str])
                .status();
            Ok(())
        }

        /// Prevent `Drop` from running `kill` (used after normal child completion).
        pub fn disarm(&mut self) {
            self.kill_on_close = false;
        }
    }

    impl Drop for ProcessSandboxGuard {
        fn drop(&mut self) {
            if self.kill_on_close {
                let _ = self.terminate();
            }
        }
    }

    pub fn is_pid_alive(pid: u32) -> bool {
        Command::new("kill")
            .args(["-0", &pid.to_string()])
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    }
}

pub use platform::{ProcessSandboxGuard, is_pid_alive};

/// Validate sandbox limits helper (ensures sane non-zero values if provided).
pub fn validate_limits(limits: &SandboxLimits) -> OsResult<()> {
    if let Some(mb) = limits.max_memory_mb
        && mb == 0
    {
        return Err(OsError::Sandbox("max_memory_mb must be > 0".to_string()));
    }
    if let Some(procs) = limits.max_active_processes
        && procs == 0
    {
        return Err(OsError::Sandbox(
            "max_active_processes must be > 0".to_string(),
        ));
    }
    Ok(())
}
