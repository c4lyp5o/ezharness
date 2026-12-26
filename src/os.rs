//! What Unix and Windows do differently, in one place. On Unix these are the
//! system's own traits and calls; on Windows, stand-ins with the same names, so
//! the code that uses them reads the same on both.

#[cfg(unix)]
pub use libc::{gmtime_r, localtime_r, mktime, O_DIRECTORY, O_NOFOLLOW, O_NONBLOCK};
#[cfg(unix)]
pub use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};

#[cfg(windows)]
pub use self::windows::*;

/// `canonicalize`, but on Windows without the `\\?\` in front that few
/// programs take, where the path works without it.
pub trait Real {
    fn real(&self) -> std::io::Result<std::path::PathBuf>;
}

impl Real for std::path::Path {
    fn real(&self) -> std::io::Result<std::path::PathBuf> {
        let p = std::fs::canonicalize(self)?;
        #[cfg(windows)]
        let p = plain(p);
        Ok(p)
    }
}

/// With links followed, as far as it exists.
pub fn real_so_far(p: &std::path::Path) -> std::path::PathBuf {
    p.ancestors()
        .find_map(|a| {
            let (there, rest) = (a.real().ok()?, p.strip_prefix(a).ok()?);
            // Joining nothing would add a slash, and `file/` doesn't exist.
            Some(if rest.as_os_str().is_empty() { there } else { there.join(rest) })
        })
        .unwrap_or_else(|| p.to_path_buf())
}

/// `\\?\C:\x` is `C:\x`, and `\\?\UNC\host\share` is `\\host\share`,
/// unless the long form is needed: a long path, or a name Windows treats specially.
#[cfg(windows)]
fn plain(p: std::path::PathBuf) -> std::path::PathBuf {
    let Some(s) = p.to_str() else { return p };
    let short = if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = s.strip_prefix(r"\\?\").filter(|r| r.as_bytes().get(1) == Some(&b':')) {
        rest.to_string()
    } else {
        return p;
    };
    let special = |n: &str| {
        let stem = n.split('.').next().unwrap_or(n).to_ascii_uppercase();
        n.ends_with('.') || n.ends_with(' ') || ["CON", "PRN", "AUX", "NUL"].contains(&stem.as_str())
            || (stem.len() == 4 && (stem.starts_with("COM") || stem.starts_with("LPT")) && stem.as_bytes()[3].is_ascii_digit())
    };
    if short.len() >= 260 || short.split('\\').skip(1).any(special) { p } else { short.into() }
}

/// Fill `buf` with random bytes from the system, for keys.
pub fn random(buf: &mut [u8]) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::io::Read;
        std::fs::File::open("/dev/urandom")?.read_exact(buf)
    }
    #[cfg(windows)]
    {
        #[link(name = "bcrypt")]
        unsafe extern "system" {
            fn BCryptGenRandom(alg: *mut std::ffi::c_void, buf: *mut u8, len: u32, flags: u32) -> i32;
        }
        const BCRYPT_USE_SYSTEM_PREFERRED_RNG: u32 = 2;
        let len = u32::try_from(buf.len()).map_err(|_| std::io::Error::other("too many random bytes asked for"))?;
        // SAFETY: the buffer is valid for `len` bytes, and no algorithm handle is needed with this flag.
        let status = unsafe { BCryptGenRandom(std::ptr::null_mut(), buf.as_mut_ptr(), len, BCRYPT_USE_SYSTEM_PREFERRED_RNG) };
        if status == 0 { Ok(()) } else { Err(std::io::Error::other(format!("no random bytes from Windows: {status:#x}"))) }
    }
}

/// Make a rename in `dir` last through a crash. Windows can't open a folder
/// like a file, and its file system keeps renames by itself.
pub fn sync_dir(dir: &std::path::Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        std::fs::File::open(dir)?.sync_all()
    }
    #[cfg(windows)]
    {
        let _ = dir;
        Ok(())
    }
}

/// Set a file's mode bits. Windows has none: a profile's folders are the user's own.
pub fn set_mode(path: impl AsRef<std::path::Path>, mode: u32) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
    }
    #[cfg(windows)]
    {
        let _ = (path, mode);
        Ok(())
    }
}

/// A path that reaches what `file` is, even if `path` changed since it was
/// opened. Windows has no such path: there it's `path`.
pub fn anchor(file: &std::fs::File, path: &std::path::Path) -> std::path::PathBuf {
    #[cfg(unix)]
    {
        use std::os::fd::AsRawFd;
        let _ = path;
        std::path::PathBuf::from(format!("/proc/self/fd/{}", file.as_raw_fd()))
    }
    #[cfg(windows)]
    {
        let _ = file;
        path.to_path_buf()
    }
}

/// Where the file that opened really is.
pub fn real_path(file: &std::fs::File, path: &std::path::Path) -> std::io::Result<std::path::PathBuf> {
    #[cfg(unix)]
    {
        std::fs::read_link(anchor(file, path))
    }
    #[cfg(windows)]
    {
        let _ = file;
        Real::real(path)
    }
}

/// Start `cmd` in its own process group, so that `kill_tree` reaches all it starts.
pub fn own_group(cmd: &mut std::process::Command) {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // SAFETY: setsid is async-signal-safe.
        unsafe {
            cmd.pre_exec(|| {
                libc::setsid();
                Ok(())
            });
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW);
    }
}

/// Stop a child that `own_group` started, and everything it started.
pub fn kill_tree(pid: u32) {
    #[cfg(unix)]
    {
        let pid = pid as libc::pid_t;
        // SAFETY: plain kill(2) on our own child and its process group.
        unsafe {
            libc::kill(-pid, libc::SIGKILL);
            libc::kill(pid, libc::SIGKILL);
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let _ = std::process::Command::new("taskkill")
            .args(["/T", "/F", "/PID", &pid.to_string()])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .creation_flags(0x0800_0000)
            .status();
    }
}

/// The shell that runs the agent's commands, and how to hand it a script.
pub fn shell(script: &str) -> std::process::Command {
    #[cfg(unix)]
    {
        let mut c = std::process::Command::new(if std::path::Path::new("/bin/bash").exists() { "/bin/bash" } else { "/bin/sh" });
        c.arg("-c").arg(script);
        c
    }
    #[cfg(windows)]
    {
        windows::shell(script)
    }
}

/// What the model should know about that shell, if anything.
pub fn shell_note() -> &'static str {
    #[cfg(unix)]
    {
        ""
    }
    #[cfg(windows)]
    {
        windows::Shell::get().note()
    }
}

/// Git for Windows' bash.
#[cfg(windows)]
pub fn git_bash() -> Option<std::path::PathBuf> {
    [std::env::var_os("ProgramFiles"), std::env::var_os("ProgramW6432")].into_iter().flatten()
        .map(|d| std::path::PathBuf::from(d).join("Git").join("bin").join("bash.exe"))
        .find(|p| p.is_file())
        // Not WSL's, which Windows keeps in both of these: its commands run in Linux.
        .or_else(|| crate::sandbox::program("bash.exe").filter(|p| {
            !p.starts_with(std::env::var_os("SystemRoot").unwrap_or_default()) && !p.components().any(|c| c.as_os_str().eq_ignore_ascii_case("WindowsApps"))
        }))
}

/// Which shell that is, for the model.
pub fn shell_name() -> &'static str {
    #[cfg(unix)]
    {
        "bash"
    }
    #[cfg(windows)]
    {
        windows::Shell::get().name()
    }
}

#[cfg(windows)]
mod windows {
    use std::fs::{DirBuilder, Metadata, OpenOptions, Permissions};
    use std::path::PathBuf;
    use std::sync::OnceLock;

    pub const O_NOFOLLOW: i32 = 0x0100;
    pub const O_NONBLOCK: i32 = 0x0200;
    pub const O_DIRECTORY: i32 = 0x0400;
    /// Opens a link itself, not what it points to.
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    /// Needed to open a folder.
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;

    /// Windows has no mode bits: a user's own profile folders are theirs already.
    pub trait OpenOptionsExt {
        fn mode(&mut self, mode: u32) -> &mut Self;
        fn custom_flags(&mut self, flags: i32) -> &mut Self;
    }
    impl OpenOptionsExt for OpenOptions {
        fn mode(&mut self, _: u32) -> &mut Self {
            self
        }
        fn custom_flags(&mut self, flags: i32) -> &mut Self {
            let mut own = 0;
            if flags & O_NOFOLLOW != 0 {
                own |= FILE_FLAG_OPEN_REPARSE_POINT;
            }
            if flags & O_DIRECTORY != 0 {
                own |= FILE_FLAG_BACKUP_SEMANTICS;
            }
            std::os::windows::fs::OpenOptionsExt::custom_flags(self, own)
        }
    }
    pub trait DirBuilderExt {
        fn mode(&mut self, mode: u32) -> &mut Self;
    }
    impl DirBuilderExt for DirBuilder {
        fn mode(&mut self, _: u32) -> &mut Self {
            self
        }
    }
    /// Whether a file runs goes by its name on Windows, so every file may.
    pub trait PermissionsExt {
        fn mode(&self) -> u32;
    }
    impl PermissionsExt for Permissions {
        fn mode(&self) -> u32 {
            if self.readonly() { 0o555 } else { 0o755 }
        }
    }
    pub trait MetadataExt {
        fn nlink(&self) -> u64;
    }
    impl MetadataExt for Metadata {
        /// Not without a handle query; a link to a file elsewhere needs the user's own rights to make.
        fn nlink(&self) -> u64 {
            1
        }
    }

    unsafe extern "C" {
        fn _localtime64_s(tm: *mut libc::tm, time: *const i64) -> i32;
        fn _gmtime64_s(tm: *mut libc::tm, time: *const i64) -> i32;
        fn _mktime64(tm: *mut libc::tm) -> i64;
    }
    /// # Safety
    /// Both pointers must be valid.
    pub unsafe fn localtime_r(time: *const libc::time_t, tm: *mut libc::tm) -> *mut libc::tm {
        // SAFETY: the caller's pointers, as the C runtime wants them.
        if unsafe { _localtime64_s(tm, time) } == 0 { tm } else { std::ptr::null_mut() }
    }
    /// # Safety
    /// Both pointers must be valid.
    pub unsafe fn gmtime_r(time: *const libc::time_t, tm: *mut libc::tm) -> *mut libc::tm {
        // SAFETY: the caller's pointers, as the C runtime wants them.
        if unsafe { _gmtime64_s(tm, time) } == 0 { tm } else { std::ptr::null_mut() }
    }
    /// # Safety
    /// The pointer must be valid.
    pub unsafe fn mktime(tm: *mut libc::tm) -> libc::time_t {
        // SAFETY: the caller's pointer.
        unsafe { _mktime64(tm) }
    }

    /// PowerShell first, as on any Windows; Git Bash if there's no PowerShell.
    pub enum Shell {
        PowerShell(PathBuf),
        Bash(PathBuf),
    }

    impl Shell {
        pub fn get() -> &'static Shell {
            static SHELL: OnceLock<Shell> = OnceLock::new();
            SHELL.get_or_init(|| {
                let found = |names: &[&str]| names.iter().find_map(|n| crate::sandbox::program(n));
                if let Some(p) = found(&["pwsh.exe", "powershell.exe"]) {
                    return Shell::PowerShell(p);
                }
                match super::git_bash() {
                    Some(p) => Shell::Bash(p),
                    None => Shell::PowerShell(PathBuf::from("powershell.exe")),
                }
            })
        }
        pub fn name(&self) -> &'static str {
            match self {
                Shell::PowerShell(_) => "PowerShell",
                Shell::Bash(_) => "Git Bash",
            }
        }
        pub fn note(&self) -> &'static str {
            match self {
                Shell::PowerShell(p) if p.file_stem().is_some_and(|n| n.eq_ignore_ascii_case("powershell")) => " This is Windows PowerShell 5.1 on Windows: it has no `&&` or `||`, so join commands with `;`, and use `if ($?) { … }` for what should run only after a success.",
                Shell::PowerShell(_) => " This is PowerShell 7 on Windows.",
                Shell::Bash(_) => " This is Git Bash on Windows: `C:\\Users` is `/c/Users` there.",
            }
        }
    }

    /// UTF-8 both ways, no progress bars in the output, and the exit code of
    /// the last program that ran.
    const PREAMBLE: &str = "Remove-Item Env:EZHARNESS_SCRIPT; $ProgressPreference='SilentlyContinue'; [Console]::OutputEncoding=[Text.Encoding]::UTF8; $OutputEncoding=[Text.Encoding]::UTF8; $global:LASTEXITCODE=0\n";
    const AFTER: &str = "\nif (-not $?) { if ($global:LASTEXITCODE) { exit $global:LASTEXITCODE } else { exit 1 } }; exit $global:LASTEXITCODE";

    pub fn shell(script: &str) -> std::process::Command {
        match Shell::get() {
            Shell::PowerShell(p) => {
                let mut c = std::process::Command::new(p);
                // In the environment, as quotes in arguments don't reach PowerShell intact.
                c.args(["-NoLogo", "-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-Command", "Invoke-Expression $env:EZHARNESS_SCRIPT"]);
                c.env("EZHARNESS_SCRIPT", format!("{PREAMBLE}{script}{AFTER}"));
                c
            }
            Shell::Bash(p) => {
                let mut c = std::process::Command::new(p);
                c.arg("-c").arg(script);
                c
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn random_bytes_differ() {
        let (mut a, mut b) = ([0u8; 32], [0u8; 32]);
        super::random(&mut a).unwrap();
        super::random(&mut b).unwrap();
        assert!(a != b && a != [0; 32]);
    }
}
