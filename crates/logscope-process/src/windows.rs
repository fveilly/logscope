//! Windows process tree control (spec section 11.4, M6.2, ADR-0017): every command runs in
//! its own Job Object with `KILL_ON_JOB_CLOSE`. The child is created suspended, put in the
//! job, then resumed, so no descendant can start outside the job. Terminating the job stops
//! the whole tree; closing it (when the run ends) stops any descendant still alive, except
//! those that explicitly broke away (`CREATE_BREAKAWAY_FROM_JOB`, allowed for daemons).
//!
//! This module holds the workspace's Windows `unsafe` calls, allowed by ADR-0008 as a local
//! exception; each block states why it is sound.
#![allow(unsafe_code)]

use std::io;
use std::os::windows::io::AsRawHandle;
use std::process::Child;

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_BREAKAWAY_OK,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_BASIC_ACCOUNTING_INFORMATION,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectBasicAccountingInformation,
    JobObjectExtendedLimitInformation, QueryInformationJobObject, SetInformationJobObject,
    TerminateJobObject,
};
pub use windows_sys::Win32::System::Threading::CREATE_SUSPENDED;
use windows_sys::Win32::System::Threading::{OpenThread, ResumeThread, THREAD_SUSPEND_RESUME};

/// An anonymous Job Object owned by this process.
pub struct Job(HANDLE);

impl Job {
    pub fn new() -> io::Result<Self> {
        // SAFETY: null security attributes and a null name create an anonymous job whose
        // handle is owned by the returned value and closed in `Drop`.
        let handle = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        let job = Self(handle);
        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        info.BasicLimitInformation.LimitFlags =
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_BREAKAWAY_OK;
        // SAFETY: `info` is a valid, initialised JOBOBJECT_EXTENDED_LIMIT_INFORMATION that
        // outlives the call, and its exact size is passed with the matching class.
        let ok = unsafe {
            SetInformationJobObject(
                job.0,
                JobObjectExtendedLimitInformation,
                std::ptr::from_ref(&info).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(job)
    }

    /// Puts a child created with `CREATE_SUSPENDED` in the job, then resumes it.
    pub fn adopt(&self, child: &Child) -> io::Result<()> {
        // SAFETY: the job handle is owned by `self`; the process handle is owned by `child`,
        // which the caller keeps alive for the duration of the call.
        let ok = unsafe { AssignProcessToJobObject(self.0, child.as_raw_handle() as HANDLE) };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        resume_threads(child.id())
    }

    /// Terminates every process of the job (a no-op once they are all gone).
    pub fn kill(&self) {
        // SAFETY: the job handle is owned by `self` and still open.
        unsafe {
            TerminateJobObject(self.0, 1);
        }
    }

    /// Whether a process of the job is still alive; true when the job cannot be queried.
    pub fn active(&self) -> bool {
        let mut info = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
        // SAFETY: the job handle is owned by `self`; `info` is a valid, writable
        // JOBOBJECT_BASIC_ACCOUNTING_INFORMATION whose exact size is passed with the matching
        // class, and the optional returned length is null.
        let ok = unsafe {
            QueryInformationJobObject(
                self.0,
                JobObjectBasicAccountingInformation,
                std::ptr::from_mut(&mut info).cast(),
                size_of::<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION>() as u32,
                std::ptr::null_mut(),
            )
        };
        ok == 0 || info.ActiveProcesses > 0
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        // SAFETY: the handle was returned by CreateJobObjectW and is closed exactly once.
        unsafe {
            CloseHandle(self.0);
        }
    }
}

/// Resumes the threads of a suspended process (its main thread: a process created
/// suspended has no other).
fn resume_threads(pid: u32) -> io::Result<()> {
    // SAFETY: a thread snapshot takes no pointer; the returned handle is closed below.
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
    if snapshot == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    let mut entry = THREADENTRY32 {
        dwSize: size_of::<THREADENTRY32>() as u32,
        ..THREADENTRY32::default()
    };
    let mut resumed = 0;
    // SAFETY: `snapshot` is a valid snapshot handle and `entry` a writable THREADENTRY32
    // whose `dwSize` is set, as the API requires.
    let mut more = unsafe { Thread32First(snapshot, &mut entry) } != 0;
    while more {
        if entry.th32OwnerProcessID == pid {
            // SAFETY: OpenThread takes plain values; a null result is checked.
            let thread = unsafe { OpenThread(THREAD_SUSPEND_RESUME, 0, entry.th32ThreadID) };
            if !thread.is_null() {
                // SAFETY: `thread` was just opened with THREAD_SUSPEND_RESUME and is closed
                // right after.
                unsafe {
                    if ResumeThread(thread) != u32::MAX {
                        resumed += 1;
                    }
                    CloseHandle(thread);
                }
            }
        }
        // SAFETY: same snapshot and entry as above.
        more = unsafe { Thread32Next(snapshot, &mut entry) } != 0;
    }
    // SAFETY: `snapshot` is valid and closed exactly once.
    unsafe {
        CloseHandle(snapshot);
    }
    if resumed == 0 {
        return Err(io::Error::other(
            "the suspended process has no thread to resume",
        ));
    }
    Ok(())
}
