//! The OS-specific primitives the rest of the workspace builds on: process groups, signals,
//! process identity, and private files. Every `cfg(unix)` / `cfg(windows)` split about processes
//! or file permissions belongs here, so the other crates stay platform-neutral.
//!
//! On Unix a "group" is a POSIX process group led by the child (`process_group(0)`), and its id
//! is the leader's pid. Windows has no equivalent a pid can name after the fact, so a group there
//! is the leader plus its descendants, found by walking parent pids at kill time.

pub mod lines;
mod process;
pub use process::{ProcessGroup, ProcessIdentity};

use std::fs::OpenOptions;
use std::io;
use std::path::{Path, PathBuf};

#[cfg(unix)]
mod unix;
#[cfg(unix)]
use unix as imp;

#[cfg(windows)]
mod windows;
#[cfg(windows)]
use windows as imp;

/// Makes the child lead its own process group, so `kill_group(child pid)` reaches everything it
/// starts and a terminal's Ctrl-C does not. On Windows the child also gets no console window.
///
/// For a tokio or smol command, configure the std command it is built from (`as_std_mut`, or
/// `From<std::process::Command>`).
pub fn own_group(command: &mut std::process::Command) -> &mut std::process::Command {
    imp::own_group(command)
}

/// Keeps a console child of a GUI app from opening a console window. Does nothing off Windows.
pub fn no_window(command: &mut std::process::Command) -> &mut std::process::Command {
    imp::no_window(command)
}

/// Stops a long-lived child from inheriting this process's own stdin, stdout and stderr.
///
/// Call it before starting a child that outlives this process (a daemon). Windows hands every
/// inheritable handle to every child, not just the three it is given, so a daemon would keep this
/// process's stdout pipe open and whoever reads that pipe would wait for the daemon to exit. Unix
/// children keep only the descriptors they are given, so there it does nothing. Children started
/// later still get these streams when asked to (`Stdio::inherit` passes a fresh copy).
pub fn keep_std_handles_private() {
    imp::keep_std_handles_private();
}

/// Forcibly ends the group `leader` leads (see [`own_group`]). Ids that cannot name a child
/// group (0 and 1) are ignored, as is a group that is already gone.
pub fn kill_group(leader: u32) -> io::Result<()> {
    if leader <= 1 {
        return Ok(());
    }
    imp::kill_group(leader)
}

/// Asks the group `leader` leads to stop: SIGTERM on Unix. Windows has no signal a windowless
/// process can be sent, so there it is [`kill_group`].
pub fn terminate_group(leader: u32) -> io::Result<()> {
    if leader <= 1 {
        return Ok(());
    }
    imp::terminate_group(leader)
}

/// Asks one process to stop: SIGTERM on Unix, `TerminateProcess` on Windows.
pub fn terminate(pid: u32) -> io::Result<()> {
    if pid <= 1 {
        return Ok(());
    }
    imp::terminate(pid)
}

/// The process exists, whether or not this user may signal it.
pub fn alive(pid: u32) -> bool {
    pid > 0 && imp::alive(pid)
}

/// A token that differs between `pid` and any later process reusing that number; `None` when the
/// process is gone or the OS has no reader.
pub fn start_token(pid: u32) -> Option<String> {
    imp::start_token(pid)
}

/// `path` made absolute with every symlink resolved. On Windows the result keeps the ordinary
/// `C:\...` form whenever that names the same file: `std::fs::canonicalize` returns `\\?\C:\...`,
/// which git and most other programs reject.
pub fn canonicalize(path: impl AsRef<Path>) -> io::Result<PathBuf> {
    dunce::canonicalize(path)
}

/// The canonical path of the program `pid` runs.
pub fn executable(pid: u32) -> Option<PathBuf> {
    imp::executable(pid)
}

/// The user's home folder: `$HOME` on Unix, the user profile on Windows.
pub fn user_home() -> Option<PathBuf> {
    imp::user_home()
}

/// Creates `path` and its missing parents. On Unix new folders are readable only by this user;
/// on Windows they inherit the parent's ACL, which under the user profile is already private.
pub fn private_dir(path: &Path) -> io::Result<()> {
    imp::private_dir(path)
}

/// Options that create a file only this user can read (mode 0600 on Unix).
pub fn private_file() -> OpenOptions {
    imp::private_file()
}

/// Makes the entries of folder `path` durable (fsync on the folder). Windows has no such call and
/// needs none: NTFS journals folder entries itself, and opening a folder as a file is refused.
pub fn sync_dir(path: &Path) -> io::Result<()> {
    imp::sync_dir(path)
}

/// Marks `path` executable (mode 0755 on Unix; Windows decides by extension, so nothing to do).
pub fn set_executable(path: &Path) -> io::Result<()> {
    imp::set_executable(path)
}

/// `path` is a file this user could run.
pub fn is_executable(path: &Path) -> bool {
    imp::is_executable(path)
}

/// The file name of a program called `name`: `name.exe` on Windows, `name` elsewhere.
pub fn exe_name(name: &str) -> String {
    format!("{name}{}", std::env::consts::EXE_SUFFIX)
}

/// The first runnable `name` on `PATH`, trying `PATHEXT` extensions on Windows.
pub fn find_in_path(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path).find_map(|dir| {
        imp::candidates(name)
            .into_iter()
            .map(|candidate| dir.join(candidate))
            .find(|path| is_executable(path))
    })
}

#[cfg(target_os = "linux")]
fn provider_socket_rules() -> io::Result<std::os::fd::OwnedFd> {
    use std::os::fd::{FromRawFd, OwnedFd};
    // ABI 6 landlock_ruleset_attr: handled_access_fs, handled_access_net, scoped.
    const SCOPE_ABSTRACT_UNIX_SOCKET: u64 = 1;
    let attr = [0u64, 0, SCOPE_ABSTRACT_UNIX_SOCKET];
    // SAFETY: attr has the kernel's three consecutive u64 fields and lives through the call.
    let fd = unsafe {
        libc::syscall(
            libc::SYS_landlock_create_ruleset,
            attr.as_ptr(),
            std::mem::size_of_val(&attr),
            0u32,
        )
    };
    if fd < 0 {
        return Err(io::Error::other(format!(
            "Linux provider isolation requires Landlock ABI 6: {}",
            io::Error::last_os_error()
        )));
    }
    // SAFETY: the syscall returned a fresh ruleset descriptor owned by this command.
    let rules = unsafe { OwnedFd::from_raw_fd(fd as i32) };
    Ok(rules)
}

#[cfg(target_os = "linux")]
pub fn check_provider_isolation() -> io::Result<()> {
    provider_socket_rules().map(drop)
}
/// Linux turns keep loopback TCP for MCP but cannot reach abstract sockets on the host.
pub fn isolate_provider(command: &mut std::process::Command) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        use std::os::fd::AsRawFd;
        use std::os::unix::process::CommandExt as _;
        let rules = provider_socket_rules()?;
        // SAFETY: only direct syscalls and errno reads run between fork and exec.
        unsafe {
            command.pre_exec(move || {
                if libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0
                    || libc::syscall(libc::SYS_landlock_restrict_self, rules.as_raw_fd(), 0u32) != 0
                {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = command;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn this_process_is_alive_and_has_a_stable_start_token() {
        let pid = std::process::id();
        assert!(alive(pid));
        let token = start_token(pid).expect("a start token for this process");
        assert_eq!(start_token(pid), Some(token));
    }

    #[test]
    fn this_process_runs_its_own_executable() {
        let expected = canonicalize(std::env::current_exe().unwrap()).unwrap();
        assert_eq!(executable(std::process::id()), Some(expected));
    }

    #[test]
    fn reserved_ids_are_never_signaled() {
        assert!(kill_group(0).is_ok());
        assert!(kill_group(1).is_ok());
        assert!(terminate(0).is_ok());
        assert!(!alive(0));
    }

    #[test]
    fn a_killed_group_takes_its_grandchild_with_it() {
        let (mut command, grandchild_file) = spawn_tree_command();
        own_group(&mut command);
        #[allow(clippy::disallowed_methods)]
        let mut child = command.spawn().unwrap();
        let grandchild = wait_for_pid(&grandchild_file);
        assert!(alive(grandchild));

        let group = ProcessGroup::new(child.id());
        let mut stale = group.identity().unwrap();
        stale.started.push_str("-stale");
        stale.kill_if_current().unwrap();
        assert!(child.try_wait().unwrap().is_none());
        group.kill().unwrap();
        assert!(group.identity().is_none());
        group.kill().unwrap();

        #[allow(clippy::disallowed_methods)]
        child.wait().unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while alive(grandchild) && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert!(!alive(grandchild), "the grandchild outlived its group");
    }

    /// A command whose child starts a long-sleeping grandchild and writes its pid to a file.
    fn spawn_tree_command() -> (std::process::Command, PathBuf) {
        let dir = tempfile::tempdir().unwrap().keep();
        let pid_file = dir.join("grandchild.pid");
        #[cfg(unix)]
        let command = {
            let mut command = std::process::Command::new("sh");
            command.arg("-c").arg(format!(
                "sleep 300 & echo $! > '{}'; wait",
                pid_file.display()
            ));
            command
        };
        #[cfg(windows)]
        let command = {
            let mut command = std::process::Command::new("powershell.exe");
            command
                .args(["-NoProfile", "-NonInteractive", "-Command"])
                .arg(format!(
                    "$p = Start-Process -PassThru -NoNewWindow powershell.exe \
                 -ArgumentList '-NoProfile','-Command','Start-Sleep 300'; \
                 Set-Content -LiteralPath '{}' -Value $p.Id; Wait-Process -Id $p.Id",
                    pid_file.display()
                ));
            command
        };
        (command, pid_file)
    }

    fn wait_for_pid(file: &Path) -> u32 {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        loop {
            if let Some(pid) = std::fs::read_to_string(file)
                .ok()
                .and_then(|text| text.trim().parse().ok())
            {
                return pid;
            }
            assert!(std::time::Instant::now() < deadline, "no grandchild pid");
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }
}

#[cfg(all(target_os = "linux", test))]
mod socket_tests {
    use std::net::{TcpListener, TcpStream};
    use std::os::{
        linux::net::SocketAddrExt,
        unix::net::{SocketAddr, UnixListener, UnixStream},
    };
    #[test]
    fn provider_cannot_connect_to_host_abstract_sockets() {
        if let Ok(name) = std::env::var("VKTR_TEST_SOCKET") {
            let addr = SocketAddr::from_abstract_name(name).unwrap();
            let result = UnixStream::connect_addr(&addr);
            assert_eq!(
                result.unwrap_err().kind(),
                std::io::ErrorKind::PermissionDenied
            );
            TcpStream::connect(std::env::var("VKTR_TEST_TCP").unwrap()).unwrap();
            return;
        }
        let name = format!("vktr-test-{}", std::process::id());
        let addr = SocketAddr::from_abstract_name(&name).unwrap();
        let _listener = UnixListener::bind_addr(&addr).unwrap();
        UnixStream::connect_addr(&addr).unwrap();
        let tcp = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut child = std::process::Command::new(std::env::current_exe().unwrap());
        child
            .arg("--exact")
            .arg("socket_tests::provider_cannot_connect_to_host_abstract_sockets")
            .env("VKTR_TEST_SOCKET", name)
            .env("VKTR_TEST_TCP", tcp.local_addr().unwrap().to_string());
        super::isolate_provider(&mut child).unwrap();
        #[allow(clippy::disallowed_methods, reason = "synchronous child process test")]
        let status = child.status().unwrap();
        assert!(status.success());
    }
}
