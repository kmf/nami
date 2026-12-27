//! The stdin of a command nami starts.
//!
//! nami leaves SIGPIPE at its default, so that `nami ... | head` ends quietly. The same signal would
//! end nami as it writes to a command that has ended or closed its stdin (an ssh without a
//! connection, a tar at the archive's end). A write to a [`Stdin`] fails with `BrokenPipe` instead,
//! and the command's exit says why. The command itself has the default: `Command` sees to that.
//! (A write to a socket needs none of this: the standard library asks for no signal.)

use std::io::Write;
use std::process::{Child, ChildStdin};

pub struct Stdin(ChildStdin);

impl Stdin {
    /// `child`'s, which was started with one that is piped.
    pub fn of(child: &mut Child) -> Stdin {
        Stdin::new(child.stdin.take().expect("a piped stdin"))
    }

    pub fn new(to: ChildStdin) -> Stdin {
        // macOS sends the signal to the process, not to the thread that wrote, but can be told not to
        // for one file.
        #[cfg(target_os = "macos")]
        {
            const F_SETNOSIGPIPE: libc::c_int = 73;
            use std::os::fd::AsRawFd;
            // SAFETY: a flag of a descriptor `to` owns.
            unsafe { libc::fcntl(to.as_raw_fd(), F_SETNOSIGPIPE, 1) };
        }
        Stdin(to)
    }
}

impl Write for Stdin {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        held(|| self.0.write(data))
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.0.flush()
    }
}

/// `f`, with a SIGPIPE it causes taken back. Linux sends it to the thread that wrote.
#[cfg(target_os = "linux")]
fn held<T>(f: impl FnOnce() -> T) -> T {
    // SAFETY: signal sets of this function's own, and this thread's mask, put back at the end.
    unsafe {
        let mut pipe: libc::sigset_t = std::mem::zeroed();
        let mut before: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut pipe);
        libc::sigaddset(&mut pipe, libc::SIGPIPE);
        libc::pthread_sigmask(libc::SIG_BLOCK, &pipe, &mut before);
        let r = f();
        // (Someone else's block may hold one already: theirs to take.)
        if libc::sigismember(&before, libc::SIGPIPE) == 0 {
            let now = libc::timespec { tv_sec: 0, tv_nsec: 0 };
            libc::sigtimedwait(&pipe, std::ptr::null_mut(), &now);
        }
        libc::pthread_sigmask(libc::SIG_SETMASK, &before, std::ptr::null_mut());
        r
    }
}

#[cfg(not(target_os = "linux"))]
fn held<T>(f: impl FnOnce() -> T) -> T {
    f()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::process::ExitStatusExt;
    use std::process::{Command, Stdio};

    /// In a process of its own, as a signal's action is the whole process's.
    #[test]
    fn a_command_that_does_not_read_ends_the_write_not_nami() {
        let run = |how: &str| Command::new(std::env::current_exe().unwrap()).args(["--exact", "pipe::tests::writes", "--ignored", "--nocapture"]).env("NAMI_TEST_PIPE", how).output().unwrap();
        let bare = run("bare");
        assert_eq!(bare.status.signal(), Some(libc::SIGPIPE), "{bare:?}");
        let ours = run("ours");
        assert!(ours.status.success(), "{ours:?}");
    }

    #[test]
    #[ignore = "the process of the test above"]
    fn writes() {
        let Ok(how) = std::env::var("NAMI_TEST_PIPE") else { return };
        // SAFETY: as nami's main does.
        unsafe { libc::signal(libc::SIGPIPE, libc::SIG_DFL) };
        let data = vec![0u8; 1 << 20];
        let mut child = Command::new("sh").args(["-c", "exit 7"]).stdin(Stdio::piped()).spawn().unwrap();
        if how == "bare" {
            let _ = child.stdin.take().unwrap().write_all(&data);
            return;
        }
        // Twice: none is left over from the first.
        let mut to = Stdin::of(&mut child);
        for _ in 0..2 {
            assert_eq!(to.write_all(&data).unwrap_err().kind(), std::io::ErrorKind::BrokenPipe);
        }
        assert_eq!(child.wait().unwrap().code(), Some(7));
        // What nami starts has the default: `yes` is ended by it.
        let s = Command::new("sh").args(["-c", "(yes; echo $? >&2) | head -1"]).output().unwrap();
        assert_eq!(String::from_utf8_lossy(&s.stderr).trim(), "141");
    }
}
