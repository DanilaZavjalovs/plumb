//! Runs a command and stops it with everything it has started: at the
//! timeout, on Ctrl+C, and also after a normal end, because a build server or
//! a test host that stays behind would keep files in the worktree open.
//!
//! On Windows the command runs in a job object, elsewhere in a process group
//! of its own. A process that leaves its group on purpose (a daemon) is not
//! stopped.

use anyhow::{Context, Result};
use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

#[derive(Debug, PartialEq, Eq)]
pub enum Ended {
    Exit(ExitStatus),
    Timeout,
    Interrupted,
}

/// Set by the signal handler.
static INTERRUPTED: AtomicBool = AtomicBool::new(false);

/// From now on Ctrl+C does not end plumb but is reported by
/// [`interrupted`], so that there is time to clean up.
pub fn watch_interrupts() {
    system::watch_interrupts();
}

pub fn interrupted() -> bool {
    INTERRUPTED.load(Ordering::SeqCst)
}

/// Variables that point git to one certain repository. git sets them for a
/// hook, and the tests must not work on the user's repository.
const GIT_VARIABLES: [&str; 8] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_COMMON_DIR",
    "GIT_PREFIX",
    "GIT_NAMESPACE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
];

/// Runs `command` in `folder`; everything it prints goes to `log`.
pub fn run(command: &[String], folder: &Path, log: &File, end: Instant) -> Result<Ended> {
    let (name, arguments) = command.split_first().context("the command is empty")?;
    let failed = || format!("cannot run `{name}`");
    let mut cmd = Command::new(program(name, folder));
    cmd.args(arguments)
        .current_dir(folder)
        .stdin(Stdio::null())
        .stdout(log.try_clone().with_context(failed)?)
        .stderr(log.try_clone().with_context(failed)?);
    for variable in GIT_VARIABLES {
        cmd.env_remove(variable);
    }
    let mut group = system::Group::start(cmd).with_context(failed)?;
    let early = loop {
        if group.has_ended().with_context(failed)? {
            break None;
        }
        if interrupted() {
            break Some(Ended::Interrupted);
        }
        if Instant::now() >= end {
            break Some(Ended::Timeout);
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let status = group.stop().with_context(failed)?;
    Ok(early.unwrap_or(Ended::Exit(status)))
}

/// The program to start. A name with a slash is a file in `folder`. Windows
/// starts only `.exe` files by their bare name, but `npm` is `npm.cmd` there.
fn program(name: &str, folder: &Path) -> PathBuf {
    if name.contains('/') || cfg!(windows) && name.contains('\\') {
        let path = folder.join(name);
        return with_extension(&path).unwrap_or(path);
    }
    let found = std::env::var_os("PATH").filter(|_| cfg!(windows));
    found
        .iter()
        .flat_map(std::env::split_paths)
        // Not the current folder: what is in it belongs to the change.
        .filter(|dir| dir.is_absolute())
        .find_map(|dir| with_extension(&dir.join(name)))
        .unwrap_or_else(|| PathBuf::from(name))
}

fn with_extension(path: &Path) -> Option<PathBuf> {
    if !cfg!(windows) || path.extension().is_some() {
        return path.is_file().then(|| path.to_path_buf());
    }
    ["exe", "cmd", "bat", "com"]
        .iter()
        .map(|extension| path.with_extension(extension))
        .find(|path| path.is_file())
}

#[cfg(unix)]
mod system {
    use super::INTERRUPTED;
    use std::io::{Error, ErrorKind, Result};
    use std::os::unix::process::CommandExt;
    use std::process::{Child, Command, ExitStatus};
    use std::sync::atomic::Ordering;

    extern "C" fn on_signal(_: libc::c_int) {
        INTERRUPTED.store(true, Ordering::SeqCst);
    }

    pub fn watch_interrupts() {
        let handler = on_signal as extern "C" fn(libc::c_int) as libc::sighandler_t;
        for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
            // SAFETY: the handler only stores to an atomic.
            unsafe {
                // Under `nohup` the signal is to be ignored, and stays so.
                if libc::signal(signal, handler) == libc::SIG_IGN {
                    libc::signal(signal, libc::SIG_IGN);
                }
            }
        }
    }

    pub struct Group(Child);

    impl Group {
        pub fn start(mut cmd: Command) -> Result<Self> {
            cmd.process_group(0).spawn().map(Group)
        }

        /// Leaves the process a zombie: until it is waited for, no other
        /// process can get its number, which is that of the group too.
        pub fn has_ended(&mut self) -> Result<bool> {
            let options = libc::WEXITED | libc::WNOHANG | libc::WNOWAIT;
            // SAFETY: `info` is plain data that the call fills in.
            let (result, pid) = unsafe {
                let mut info: libc::siginfo_t = std::mem::zeroed();
                let id = self.0.id() as libc::id_t;
                let result = libc::waitid(libc::P_PID, id, &mut info, options);
                (result, info.si_pid())
            };
            if result == 0 {
                return Ok(pid != 0);
            }
            match Error::last_os_error() {
                e if e.kind() == ErrorKind::Interrupted => Ok(false),
                e => Err(e),
            }
        }

        pub fn stop(&mut self) -> Result<ExitStatus> {
            // SAFETY: a plain system call. It fails if nobody is left.
            unsafe { libc::killpg(self.0.id() as libc::pid_t, libc::SIGKILL) };
            self.0.wait()
        }
    }

    impl Drop for Group {
        fn drop(&mut self) {
            // Only does something if `stop` was not reached.
            if matches!(self.0.try_wait(), Ok(None)) {
                let _ = self.stop();
            }
        }
    }
}

#[cfg(windows)]
mod system {
    use super::INTERRUPTED;
    use std::io::{Error, Result};
    use std::mem::size_of;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use std::os::windows::process::{ChildExt, CommandExt};
    use std::process::{Child, Command, ExitStatus};
    use std::ptr::null;
    use std::sync::atomic::Ordering;
    use std::time::Duration;
    use windows_sys::core::BOOL;
    use windows_sys::Win32::System::Console::{
        SetConsoleCtrlHandler, CTRL_BREAK_EVENT, CTRL_C_EVENT,
    };
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectBasicAccountingInformation,
        JobObjectExtendedLimitInformation, QueryInformationJobObject, SetInformationJobObject,
        TerminateJobObject, JOBOBJECT_BASIC_ACCOUNTING_INFORMATION,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };
    use windows_sys::Win32::System::Threading::{ResumeThread, CREATE_SUSPENDED};

    unsafe extern "system" fn on_event(event: u32) -> BOOL {
        INTERRUPTED.store(true, Ordering::SeqCst);
        if event != CTRL_C_EVENT && event != CTRL_BREAK_EVENT {
            // The window is being closed: Windows ends the process as soon as
            // this returns, or after a few seconds. Leave them for cleaning up.
            std::thread::sleep(Duration::from_secs(60));
        }
        1
    }

    pub fn watch_interrupts() {
        // SAFETY: the handler runs in a thread of its own and only stores to
        // an atomic. If this fails, Ctrl+C ends plumb at once, as before.
        unsafe { SetConsoleCtrlHandler(Some(on_event), 1) };
    }

    fn check(result: BOOL) -> Result<()> {
        match result {
            0 => Err(Error::last_os_error()),
            _ => Ok(()),
        }
    }

    /// Closing the last handle of the job ends all processes in it, so they
    /// do not survive plumb, however it ends.
    pub struct Group {
        child: Child,
        job: OwnedHandle,
    }

    impl Group {
        pub fn start(mut cmd: Command) -> Result<Self> {
            let job = new_job()?;
            // It waits until it is in the job. Otherwise it could start
            // another process before that.
            let mut child = cmd.creation_flags(CREATE_SUSPENDED).spawn()?;
            // SAFETY: all handles are open.
            let started = unsafe {
                check(AssignProcessToJobObject(
                    job.as_raw_handle(),
                    child.as_raw_handle(),
                ))
                .and_then(|()| {
                    match ResumeThread(child.main_thread_handle().as_raw_handle()) {
                        u32::MAX => Err(Error::last_os_error()),
                        _ => Ok(()),
                    }
                })
            };
            if let Err(e) = started {
                let _ = child.kill();
                let _ = child.wait();
                return Err(e);
            }
            Ok(Group { child, job })
        }

        pub fn has_ended(&mut self) -> Result<bool> {
            Ok(self.child.try_wait()?.is_some())
        }

        pub fn stop(&mut self) -> Result<ExitStatus> {
            // SAFETY: the handle is open.
            check(unsafe { TerminateJobObject(self.job.as_raw_handle(), 1) })?;
            let status = self.child.wait()?;
            // The others end a moment later and keep files open until then.
            for _ in 0..250 {
                if self.running()? == 0 {
                    break;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Ok(status)
        }

        fn running(&self) -> Result<u32> {
            let mut info = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
            // SAFETY: the buffer is as large as the call is told.
            check(unsafe {
                QueryInformationJobObject(
                    self.job.as_raw_handle(),
                    JobObjectBasicAccountingInformation,
                    (&raw mut info).cast(),
                    size_of::<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION>() as u32,
                    std::ptr::null_mut(),
                )
            })?;
            Ok(info.ActiveProcesses)
        }
    }

    fn new_job() -> Result<OwnedHandle> {
        // SAFETY: the new handle is owned by nobody else; the buffer is as
        // large as the call is told.
        unsafe {
            let handle = CreateJobObjectW(null(), null());
            if handle.is_null() {
                return Err(Error::last_os_error());
            }
            let job = OwnedHandle::from_raw_handle(handle);
            let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            check(SetInformationJobObject(
                job.as_raw_handle(),
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            ))?;
            Ok(job)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run_git(args: &[&str], folder: &Path) -> (Ended, String) {
        let log = folder.join("log");
        let command: Vec<String> = ["git"].iter().chain(args).map(|a| a.to_string()).collect();
        let end = Instant::now() + Duration::from_secs(30);
        let ended = run(&command, folder, &File::create(&log).unwrap(), end).unwrap();
        (ended, std::fs::read_to_string(log).unwrap())
    }

    #[test]
    fn gives_the_exit_code_and_the_output() {
        let dir = tempfile::tempdir().unwrap();
        let (ended, log) = run_git(&["--version"], dir.path());
        assert!(matches!(ended, Ended::Exit(s) if s.success()), "{ended:?}");
        assert!(log.starts_with("git version"), "{log}");
        let (ended, log) = run_git(&["no-such-command"], dir.path());
        assert!(matches!(ended, Ended::Exit(s) if !s.success()), "{ended:?}");
        assert!(log.contains("no-such-command"), "{log}");
    }

    #[test]
    fn a_program_that_is_not_there_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let log = File::create(dir.path().join("log")).unwrap();
        for name in ["no-such-program", "./no-such-program"] {
            let error = run(&[name.into()], dir.path(), &log, Instant::now()).unwrap_err();
            assert!(format!("{error:#}").contains(name), "{error:#}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn finds_batch_files_like_a_terminal() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("tool.cmd"), "@echo off\r\necho got %1\r\n").unwrap();
        // Without a slash it is looked for on PATH only.
        assert_eq!(program("tool", dir.path()), PathBuf::from("tool"));
        let log = dir.path().join("log");
        let command = ["./tool".to_string(), "a b".to_string()];
        let end = Instant::now() + Duration::from_secs(30);
        let ended = run(&command, dir.path(), &File::create(&log).unwrap(), end).unwrap();
        assert!(matches!(ended, Ended::Exit(s) if s.success()), "{ended:?}");
        let log = std::fs::read_to_string(log).unwrap();
        assert!(log.contains("a b"), "{log}");
    }
}
