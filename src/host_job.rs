//! Linux host execution primitive. This is not a sandbox or an authorization boundary.
use sha2::{Digest, Sha256};
use std::ffi::CString;
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

pub struct Output {
    pub status: ExitStatus,
    pub timed_out: bool,
    /// The caller asked to stop it; the process group was killed and reaped.
    pub cancelled: bool,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub stdout_truncated: bool,
    pub stderr_truncated: bool,
}

fn pinned(bytes: &[u8], digest: &[u8; 32]) -> io::Result<File> {
    if Sha256::digest(bytes).as_slice() != digest {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "script digest mismatch"));
    }
    let name = CString::new("host-job").unwrap();
    let fd = unsafe { libc::memfd_create(name.as_ptr(), libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING) };
    if fd < 0 { return Err(io::Error::last_os_error()); }
    let mut file = unsafe { File::from_raw_fd(fd) };
    file.write_all(bytes)?;
    let seals = libc::F_SEAL_WRITE | libc::F_SEAL_GROW | libc::F_SEAL_SHRINK | libc::F_SEAL_SEAL;
    if unsafe { libc::fcntl(fd, libc::F_ADD_SEALS, seals) } < 0 { return Err(io::Error::last_os_error()); }
    Ok(file)
}

/// How long to wait for the SIGKILLed leader to become reapable.
const REAP_DEADLINE: Duration = Duration::from_secs(2);
/// How long the final drain waits for pipes to reach EOF after the kill.
const DRAIN_DEADLINE: Duration = Duration::from_millis(500);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Drain {
    /// The writer side is closed; nothing more will ever arrive.
    Eof,
    /// No data right now but the pipe is still open (a writer may remain).
    WouldBlock,
    /// The per-call batch limit was hit; more data may be immediately available.
    More,
}

/// SIGKILLs the child's process group and reaps the leader with a bounded wait.
///
/// Single-reaper assumption: this module is the only reaper of `child`. The child is
/// spawned via `Command` here and nothing else (no SIGCHLD handler, `waitpid(-1)`,
/// or `SA_NOCLDWAIT`) may wait on it. Because the leader stays an unreaped zombie
/// until this function reaps it, its PID/PGID cannot be recycled, so `kill(-pid)` is
/// safe. If the assumption is violated (ECHILD) the PID may be reused and we do not signal.
///
/// Never blocks indefinitely: if the leader is not reapable within `REAP_DEADLINE`
/// (e.g. uninterruptible sleep) a `TimedOut` error is returned and the child is left
/// unreaped.
fn kill_and_reap(child: &mut std::process::Child, pid: i32, signal_group: bool) -> io::Result<ExitStatus> {
    let mut kill_error = None;
    if signal_group && unsafe { libc::kill(-pid, libc::SIGKILL) } < 0 {
        let e = io::Error::last_os_error();
        if e.raw_os_error() != Some(libc::ESRCH) {
            // Fall back to the leader alone; remember the failure to report it.
            let _ = child.kill();
            kill_error = Some(e);
        }
    }
    let deadline = Instant::now() + REAP_DEADLINE;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return match kill_error { Some(e) => Err(e), None => Ok(status) },
            Ok(None) => {}
            Err(e) => return Err(e),
        }
        if Instant::now() >= deadline {
            return Err(kill_error.unwrap_or_else(|| io::Error::new(io::ErrorKind::TimedOut, "child did not exit after SIGKILL")));
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Runs the verified script with an explicitly selected interpreter. argv follows the script path.
/// Output is retained independently up to `cap` bytes per stream; excess is drained.
/// A stream is flagged truncated if bytes were dropped or if its pipe was still open
/// (held by an escaped descendant) when the bounded final drain ended.
///
/// `cancel` is polled with the exit and the timeout: once set, the group is killed and reaped
/// exactly as on a timeout, and `Output::cancelled` is true.
///
/// The child runs with working directory `/` and an empty environment.
///
/// This module is the sole reaper of the child (see `kill_and_reap`).
pub fn run(bytes: &[u8], digest: &[u8; 32], interpreter: &Path, argv: &[String], timeout: Duration, cap: usize, cancel: &AtomicBool) -> io::Result<Output> {
    if !interpreter.is_absolute() { return Err(io::Error::new(io::ErrorKind::InvalidInput, "interpreter must be absolute")); }
    if cancel.load(Ordering::SeqCst) { return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled before it started")); }
    let script = pinned(bytes, digest)?;
    let fd = script.as_raw_fd();
    let mut cmd = Command::new(interpreter);
    cmd.arg(format!("/proc/self/fd/{fd}")).args(argv).env_clear().current_dir("/").stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    unsafe { cmd.pre_exec(move || {
        if libc::setpgid(0, 0) < 0 { return Err(io::Error::last_os_error()); }
        if libc::fcntl(fd, libc::F_SETFD, 0) < 0 { return Err(io::Error::last_os_error()); }
        Ok(())
    }); }
    let mut child = cmd.spawn()?;
    let pid = child.id() as i32;
    let mut out = child.stdout.take().unwrap();
    let mut err = child.stderr.take().unwrap();
    // Nonblocking reads ensure descendants holding a pipe cannot prevent timeout.
    for fd in [out.as_raw_fd(), err.as_raw_fd()] {
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
        if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
            let error = io::Error::last_os_error();
            let _ = kill_and_reap(&mut child, pid, true);
            return Err(error);
        }
    }
    let start = Instant::now();
    let mut stdout = Vec::new(); let mut stderr = Vec::new();
    let mut ot = false; let mut et = false;
    // Ok(false): exited; Ok(true): timed out; Err: failure.
    let mut cancelled = false;
    let result = loop {
        if let Err(e) = drain(&mut out, &mut stdout, cap, &mut ot).and_then(|_| drain(&mut err, &mut stderr, cap, &mut et)) { break Err(e); }
        // Observe exit without reaping: the zombie pins the PID/PGID until cleanup.
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        let rc = unsafe { libc::waitid(libc::P_PID, pid as libc::id_t, &mut info, libc::WEXITED | libc::WNOHANG | libc::WNOWAIT) };
        if rc < 0 {
            let e = io::Error::last_os_error();
            if e.kind() != io::ErrorKind::Interrupted { break Err(e); }
        } else if unsafe { info.si_pid() } != 0 {
            break Ok(false);
        }
        if cancel.load(Ordering::SeqCst) {
            cancelled = true;
            break Ok(false);
        }
        if start.elapsed() >= timeout {
            break Ok(true);
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    // Terminate remaining members even when the leader exits normally.
    // ECHILD means another waiter may have reaped the leader, so its ID is no
    // longer safe to signal.
    let signal_group = !matches!(&result, Err(e) if e.raw_os_error() == Some(libc::ECHILD));
    let waited = kill_and_reap(&mut child, pid, signal_group);
    // Drain all currently available buffered output, while bounding cleanup if an
    // escaped descendant keeps writing indefinitely. Alternate streams for fairness.
    let deadline = Instant::now() + DRAIN_DEADLINE;
    loop {
        let o = drain(&mut out, &mut stdout, cap, &mut ot)?;
        let e = drain(&mut err, &mut stderr, cap, &mut et)?;
        if o == Drain::Eof && e == Drain::Eof { break; }
        if Instant::now() >= deadline {
            // A pipe that is not at EOF is still open: output may have been left unread.
            ot |= o != Drain::Eof;
            et |= e != Drain::Eof;
            break;
        }
        if o != Drain::More && e != Drain::More { std::thread::sleep(Duration::from_millis(5)); }
    }
    let timed_out = result?;
    let status = waited?;
    Ok(Output { status, timed_out, cancelled, stdout, stderr, stdout_truncated: ot, stderr_truncated: et })
}

fn drain<R: Read>(r: &mut R, dst: &mut Vec<u8>, cap: usize, truncated: &mut bool) -> io::Result<Drain> {
    let mut buf = [0; 8192];
    for _ in 0..16 { match r.read(&mut buf) {
        Ok(0) => return Ok(Drain::Eof),
        Ok(n) => { let keep = n.min(cap.saturating_sub(dst.len())); dst.extend_from_slice(&buf[..keep]); *truncated |= keep < n; }
        Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(Drain::WouldBlock),
        Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
        Err(e) => return Err(e),
    }}
    Ok(Drain::More)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn execute(script: &[u8], timeout: Duration, cap: usize) -> Output {
        run(script, &Sha256::digest(script).into(), Path::new("/bin/sh"), &[], timeout, cap, &AtomicBool::new(false)).unwrap()
    }
    #[test]
    fn final_drain_exceeds_batch() {
        let data = vec![42; 300_000];
        let mut input = std::io::Cursor::new(&data);
        let mut output = Vec::new();
        let mut truncated = false;
        while drain(&mut input, &mut output, data.len(), &mut truncated).unwrap() == Drain::More {}
        assert_eq!(output, data);
        assert!(!truncated);
    }
    #[test]
    fn large_output_both_streams() {
        let output = execute(b"head -c 300000 /dev/zero; head -c 300000 /dev/zero >&2", Duration::from_secs(10), 400000);
        assert!(output.status.success());
        assert_eq!(output.stdout.len(), 300000);
        assert_eq!(output.stderr.len(), 300000);
        assert!(!output.stdout_truncated && !output.stderr_truncated);
    }
    #[test] fn digest_mismatch() { assert!(pinned(b"x", &[0; 32]).is_err()); }
    #[test] fn sealed_immutable() {
        let mut f = pinned(b"abc", &Sha256::digest(b"abc").into()).unwrap();
        assert!(f.write_all(b"x").is_err());
        assert_eq!(unsafe { libc::fcntl(f.as_raw_fd(), libc::F_GET_SEALS) } & libc::F_SEAL_WRITE, libc::F_SEAL_WRITE);
    }
    #[test] fn timeout() { assert!(execute(b"sleep 5", Duration::from_millis(50), 100).timed_out); }
    #[test] fn timeout_ignoring_sigterm_returns_promptly() {
        let start = Instant::now();
        let o = execute(b"trap '' TERM; sleep 30", Duration::from_millis(100), 100);
        assert!(o.timed_out);
        assert!(start.elapsed() < Duration::from_secs(5), "took {:?}", start.elapsed());
    }
    #[test] fn escaped_background_child_marks_truncated() {
        // The script must not exit until the child has really left its session: otherwise the
        // group can be killed first, closing the pipes, and nothing escapes.
        let script = br#"setsid sleep 3 &
c=$!
{ read -r _ _ _ _ _ me _ < /proc/$$/stat; } 2>/dev/null
i=0
while [ $i -lt 1000 ]; do
  s=
  { read -r _ _ _ _ _ s _ < /proc/$c/stat; } 2>/dev/null
  [ -n "$s" ] && [ "$s" != "$me" ] && break
  i=$((i+1)); sleep 0.01
done
echo hi
"#;
        let o = execute(script, Duration::from_secs(20), 100);
        assert!(!o.timed_out);
        assert_eq!(o.stdout, b"hi\n");
        assert!(o.stdout_truncated && o.stderr_truncated);
    }
    #[test] fn runs_in_the_root_directory_with_an_empty_environment() {
        // pwd is `/`; $HOME is unset under the empty environment. (dash sets a default
        // PATH itself, so it is not asserted.)
        let o = execute(b"pwd; echo \"[$HOME]\"", Duration::from_secs(2), 100);
        assert_eq!(o.stdout, b"/\n[]\n");
    }
    #[test] fn cancel_mid_run_kills_the_group_promptly() {
        let cancel = std::sync::Arc::new(AtomicBool::new(false));
        let flag = cancel.clone();
        std::thread::spawn(move || { std::thread::sleep(Duration::from_millis(300)); flag.store(true, Ordering::SeqCst); });
        let dir = std::env::temp_dir().join(format!("host-job-cancel-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let pidfile = dir.join("pid");
        // A member of the group that ignores TERM; the group kill must still take it.
        let script = format!("(trap '' TERM; echo $$ > {0}.tmp; mv {0}.tmp {0}; sleep 30) & echo started; wait", pidfile.display());
        let start = Instant::now();
        let o = run(script.as_bytes(), &Sha256::digest(script.as_bytes()).into(), Path::new("/bin/sh"), &[], Duration::from_secs(60), 100, &cancel).unwrap();
        assert!(start.elapsed() < Duration::from_secs(5), "took {:?}", start.elapsed());
        assert!(o.cancelled && !o.timed_out);
        assert_eq!(o.stdout, b"started\n");
        let member: i32 = std::fs::read_to_string(&pidfile).unwrap().trim().parse().unwrap();
        // SIGKILLed members of the group are reparented and reaped by init: wait for that.
        let gone = (0..200).any(|_| {
            let dead = unsafe { libc::kill(member, 0) } < 0 || std::fs::read_to_string(format!("/proc/{member}/stat")).map(|s| s.contains(") Z")).unwrap_or(true);
            if !dead { std::thread::sleep(Duration::from_millis(25)); }
            dead
        });
        let _ = std::fs::remove_dir_all(&dir);
        assert!(gone, "group member {member} survived the cancel");
    }
    #[test] fn already_cancelled_does_not_start() {
        let script = b"echo hi";
        let e = run(script, &Sha256::digest(script).into(), Path::new("/bin/sh"), &[], Duration::from_secs(2), 100, &AtomicBool::new(true)).err().unwrap();
        assert_eq!(e.kind(), io::ErrorKind::Interrupted);
    }
    #[test] fn closed_pipes_not_truncated() { let o = execute(b"echo hi", Duration::from_secs(2), 100); assert!(!o.stdout_truncated && !o.stderr_truncated); }
    #[test] fn output_cap() { let o = execute(b"printf 123456; printf abcdef >&2", Duration::from_secs(2), 3); assert_eq!(o.stdout, b"123"); assert_eq!(o.stderr, b"abc"); assert!(o.stdout_truncated && o.stderr_truncated); }
    #[test] fn process() { let o = execute(b"printf hello; exit 7", Duration::from_secs(2), 100); assert_eq!(o.stdout, b"hello"); assert_eq!(o.status.code(), Some(7)); }
}
