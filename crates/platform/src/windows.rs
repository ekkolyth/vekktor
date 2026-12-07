use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::OsString;
use std::fs::OpenOptions;
use std::io;
use std::os::windows::ffi::OsStringExt as _;
use std::os::windows::process::CommandExt as _;
use std::path::{Path, PathBuf};

use windows_sys::Win32::Foundation::{
    CloseHandle, FILETIME, HANDLE, HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE, SetHandleInformation,
};
use windows_sys::Win32::System::Console::{
    GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::Threading::{
    CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW, GetExitCodeProcess, GetProcessTimes, OpenProcess,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE, QueryFullProcessImageNameW,
    TerminateProcess,
};

/// `GetExitCodeProcess`'s code for a process that has not exited.
const STILL_ACTIVE: u32 = 259;
/// `ERROR_INVALID_PARAMETER`: `OpenProcess` names a pid with no process this way.
const NO_SUCH_PROCESS: i32 = 87;
/// `ERROR_ACCESS_DENIED`: `TerminateProcess` on a process that is already exiting.
const ACCESS_DENIED: i32 = 5;

pub fn own_group(command: &mut std::process::Command) -> &mut std::process::Command {
    command.creation_flags(CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW)
}

pub fn no_window(command: &mut std::process::Command) -> &mut std::process::Command {
    command.creation_flags(CREATE_NO_WINDOW)
}

pub fn keep_std_handles_private() {
    for which in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
        // SAFETY: GetStdHandle takes a constant and returns a handle this process owns, or null or
        // INVALID_HANDLE_VALUE when it has none; SetHandleInformation only changes its flag.
        unsafe {
            let handle = GetStdHandle(which);
            if !handle.is_null() && handle != INVALID_HANDLE_VALUE {
                SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0);
            }
        }
    }
}

/// An open process handle, closed on drop.
struct Process(HANDLE);

impl Process {
    fn open(pid: u32, access: u32) -> io::Result<Self> {
        // SAFETY: OpenProcess takes plain values and returns a handle or null.
        let handle = unsafe { OpenProcess(access, 0, pid) };
        if handle.is_null() {
            Err(io::Error::last_os_error())
        } else {
            Ok(Self(handle))
        }
    }

    /// 100 ns intervals since 1601, unique per pid at any one time.
    fn creation_time(&self) -> Option<u64> {
        let zero = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        let (mut created, mut exited, mut kernel, mut user) = (zero, zero, zero, zero);
        // SAFETY: the handle is open with query access and every out pointer is a live FILETIME.
        let ok =
            unsafe { GetProcessTimes(self.0, &mut created, &mut exited, &mut kernel, &mut user) };
        (ok != 0)
            .then(|| (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime))
    }

    fn running(&self) -> bool {
        let mut code = 0u32;
        // SAFETY: the handle is open with query access and `code` is a live u32.
        let ok = unsafe { GetExitCodeProcess(self.0, &mut code) };
        ok != 0 && code == STILL_ACTIVE
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        // SAFETY: the handle came from OpenProcess and is closed exactly once.
        unsafe { CloseHandle(self.0) };
    }
}

fn creation_time(pid: u32) -> Option<u64> {
    Process::open(pid, PROCESS_QUERY_LIMITED_INFORMATION)
        .ok()?
        .creation_time()
}

/// Every live process as `(pid, parent pid)`.
fn process_table() -> io::Result<Vec<(u32, u32)>> {
    // SAFETY: plain values in; the snapshot handle is checked and closed below.
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snapshot == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    let mut table = Vec::new();
    // SAFETY: PROCESSENTRY32W is plain data; dwSize is set as the API requires, and the entry
    // stays live across the calls that fill it.
    unsafe {
        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        let mut more = Process32FirstW(snapshot, &mut entry) != 0;
        while more {
            table.push((entry.th32ProcessID, entry.th32ParentProcessID));
            more = Process32NextW(snapshot, &mut entry) != 0;
        }
        CloseHandle(snapshot);
    }
    Ok(table)
}

/// `leader` and its descendants, leader first. A process whose recorded parent pid was reused by
/// a newer process is not that process's child, so a child must start after its parent.
fn tree(leader: u32) -> io::Result<Vec<u32>> {
    let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
    for (pid, parent) in process_table()? {
        if pid != parent {
            children.entry(parent).or_default().push(pid);
        }
    }
    let mut found = vec![leader];
    let mut seen = HashSet::from([leader]);
    let mut queue = VecDeque::from([(leader, creation_time(leader))]);
    while let Some((parent, parent_started)) = queue.pop_front() {
        for &child in children.get(&parent).into_iter().flatten() {
            let started = creation_time(child);
            let newer = match (parent_started, started) {
                (Some(parent), Some(child)) => child >= parent,
                _ => true,
            };
            if newer && seen.insert(child) {
                found.push(child);
                queue.push_back((child, started));
            }
        }
    }
    Ok(found)
}

pub fn kill_group(leader: u32) -> io::Result<()> {
    // the leader goes first, so it cannot start more children while the rest are ended
    for pid in tree(leader)? {
        terminate(pid)?;
    }
    Ok(())
}

pub fn terminate_group(leader: u32) -> io::Result<()> {
    kill_group(leader)
}

pub fn terminate(pid: u32) -> io::Result<()> {
    let process = match Process::open(pid, PROCESS_TERMINATE) {
        Ok(process) => process,
        Err(error) if error.raw_os_error() == Some(NO_SUCH_PROCESS) => return Ok(()),
        Err(error) => return Err(error),
    };
    // SAFETY: the handle is open with terminate access.
    if unsafe { TerminateProcess(process.0, 1) } != 0 {
        return Ok(());
    }
    let error = io::Error::last_os_error();
    // a process that is already exiting refuses with access denied
    if error.raw_os_error() == Some(ACCESS_DENIED) {
        Ok(())
    } else {
        Err(error)
    }
}

pub fn alive(pid: u32) -> bool {
    match Process::open(pid, PROCESS_QUERY_LIMITED_INFORMATION) {
        Ok(process) => process.running(),
        // a process of another user that this one may not query still exists
        Err(error) => error.raw_os_error() == Some(ACCESS_DENIED),
    }
}

pub fn start_token(pid: u32) -> Option<String> {
    let process = Process::open(pid, PROCESS_QUERY_LIMITED_INFORMATION).ok()?;
    if !process.running() {
        return None;
    }
    process.creation_time().map(|time| time.to_string())
}

pub fn executable(pid: u32) -> Option<PathBuf> {
    let process = Process::open(pid, PROCESS_QUERY_LIMITED_INFORMATION).ok()?;
    let mut buffer = vec![0u16; 32_768];
    let mut length = buffer.len() as u32;
    // SAFETY: the buffer holds `length` u16s; the call writes at most that many and stores the
    // count it wrote in `length`.
    let ok = unsafe { QueryFullProcessImageNameW(process.0, 0, buffer.as_mut_ptr(), &mut length) };
    if ok == 0 {
        return None;
    }
    buffer.truncate(length as usize);
    crate::canonicalize(PathBuf::from(OsString::from_wide(&buffer))).ok()
}

pub fn user_home() -> Option<PathBuf> {
    std::env::home_dir().filter(|home| !home.as_os_str().is_empty())
}

pub fn private_dir(path: &Path) -> io::Result<()> {
    std::fs::create_dir_all(path)
}

pub fn private_file() -> OpenOptions {
    OpenOptions::new()
}

pub fn set_executable(_path: &Path) -> io::Result<()> {
    Ok(())
}

/// Extensions Windows runs directly, from `PATHEXT`.
fn executable_extensions() -> Vec<String> {
    std::env::var("PATHEXT")
        .unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".to_owned())
        .split(';')
        .filter(|extension| !extension.is_empty())
        .map(|extension| extension.trim_start_matches('.').to_ascii_lowercase())
        .collect()
}

pub fn is_executable(path: &Path) -> bool {
    let runnable = path
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| executable_extensions().contains(&extension.to_ascii_lowercase()));
    runnable && path.is_file()
}

pub fn candidates(name: &str) -> Vec<String> {
    if Path::new(name).extension().is_some() {
        return vec![name.to_owned()];
    }
    executable_extensions()
        .into_iter()
        .map(|extension| format!("{name}.{extension}"))
        .collect()
}

pub fn sync_dir(_path: &Path) -> io::Result<()> {
    Ok(())
}
