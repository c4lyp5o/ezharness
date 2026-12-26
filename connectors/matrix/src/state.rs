//! The connector's own folder: the login, the encrypted crypto/state store,
//! identity pins and downloaded files. Nothing else is read or written.
use anyhow::{bail, Context, Result};
use matrix_sdk::authentication::matrix::MatrixSession;
use matrix_sdk::store::RoomLoadSettings;
use matrix_sdk::Client;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::File;
use std::io::Write;
#[cfg(unix)]
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

/// What `login` saves: where to connect, the access token, and the key that
/// encrypts the local store.
#[derive(Serialize, Deserialize)]
pub struct Saved {
    pub homeserver: String,
    pub passphrase: String,
    pub session: MatrixSession,
}

/// `--state DIR`, else `$EZHARNESS_HOME/connectors/matrix`, else `~/.ezharness/connectors/matrix`.
pub fn dir(args: &[String]) -> PathBuf {
    if let Some(i) = args.iter().position(|a| a == "--state")
        && let Some(d) = args.get(i + 1)
    {
        return PathBuf::from(d);
    }
    let home_dir = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
    let home = match std::env::var("EZHARNESS_HOME") {
        Ok(h) if !h.trim().is_empty() => match h.strip_prefix("~/") {
            Some(rest) => home_dir.join(rest),
            None => PathBuf::from(h),
        },
        _ => home_dir.join(".ezharness"),
    };
    home.join("connectors").join("matrix")
}

/// Hold this for as long as the store is in use: two processes on one crypto
/// store would corrupt it.
pub fn lock(dir: &Path) -> Result<File> {
    std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
    // A Windows profile's folders are the user's own already.
    #[cfg(unix)]
    let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
    let f = File::options().create(true).write(true).truncate(false).open(dir.join("lock"))?;
    match f.try_lock() {
        Ok(()) => Ok(f),
        Err(std::fs::TryLockError::WouldBlock) => bail!("{} is in use by another ezharness-matrix (is the gateway running? stop it first)", dir.display()),
        Err(std::fs::TryLockError::Error(e)) => Err(e.into()),
    }
}

pub fn load(dir: &Path) -> Result<Saved> {
    let p = dir.join("session.json");
    let s = std::fs::read_to_string(&p).with_context(|| format!("not logged in yet ({} is missing): run `ezharness-matrix login`", p.display()))?;
    serde_json::from_str(&s).with_context(|| format!("{} is damaged: run `ezharness-matrix login` again", p.display()))
}

pub fn save(dir: &Path, saved: &Saved) -> Result<()> {
    write_private(&dir.join("session.json"), &serde_json::to_vec_pretty(saved)?)
}

/// Write a file only the user can read, atomically.
pub fn write_private(path: &Path, data: &[u8]) -> Result<()> {
    let tmp = path.with_extension("tmp");
    let mut options = File::options();
    options.create(true).write(true).truncate(true);
    #[cfg(unix)]
    options.mode(0o600);
    let mut f = options.open(&tmp)?;
    f.write_all(data)?;
    f.sync_all()?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

/// The store of the login before, while `login` tries a new one.
pub const OLD_STORE: &str = "store.old";

/// If a new login failed or was cut off, its store goes, and the old one is back.
pub fn put_back(dir: &Path) -> Result<()> {
    let (store, old) = (dir.join("store"), dir.join(OLD_STORE));
    if old.exists() {
        if store.exists() {
            std::fs::remove_dir_all(&store).with_context(|| format!("remove {}", store.display()))?;
        }
        std::fs::rename(&old, &store).with_context(|| format!("put {} back", store.display()))?;
    }
    Ok(())
}

/// Open the store and restore the login.
pub async fn client(dir: &Path, saved: &Saved) -> Result<Client> {
    put_back(dir)?;
    let client = Client::builder()
        .homeserver_url(&saved.homeserver)
        .sqlite_store(dir.join("store"), Some(&saved.passphrase))
        .build()
        .await
        .context("could not open the Matrix client")?;
    client.matrix_auth().restore_session(saved.session.clone(), RoomLoadSettings::default()).await.context("could not restore the login")?;
    Ok(client)
}

/// Trust on first use: the cross-signing master key we first saw for each
/// allowed user. A different key later means their identity was reset.
pub type Pins = BTreeMap<String, String>;

/// None yet is fine. But damaged ones can't count as none: then whoever writes
/// first would be trusted anew.
pub fn load_pins(dir: &Path) -> Result<Pins> {
    let p = dir.join("pins.json");
    let s = match std::fs::read_to_string(&p) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Pins::new()),
        Err(e) => return Err(e).with_context(|| format!("could not read {}", p.display())),
    };
    serde_json::from_str(&s).with_context(|| format!("{} is damaged, so I can't tell who I trusted. Delete it, then run `ezharness-matrix verify` for each of your accounts", p.display()))
}

pub fn save_pins(dir: &Path, pins: &Pins) -> Result<()> {
    write_private(&dir.join("pins.json"), &serde_json::to_vec_pretty(pins)?)
}

/// Random hex for the store passphrase.
pub fn random_hex(bytes: usize) -> Result<String> {
    let mut buf = vec![0u8; bytes];
    #[cfg(unix)]
    {
        use std::io::Read;
        File::open("/dev/urandom")?.read_exact(&mut buf)?;
    }
    #[cfg(windows)]
    {
        #[link(name = "bcrypt")]
        unsafe extern "system" {
            fn BCryptGenRandom(alg: *mut std::ffi::c_void, buf: *mut u8, len: u32, flags: u32) -> i32;
        }
        // SAFETY: the buffer is valid for its length; the system's own generator needs no handle.
        let status = unsafe { BCryptGenRandom(std::ptr::null_mut(), buf.as_mut_ptr(), u32::try_from(bytes)?, 2) };
        anyhow::ensure!(status == 0, "no random bytes from Windows: {status:#x}");
    }
    Ok(buf.iter().map(|b| format!("{b:02x}")).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn damaged_pins_are_not_no_pins() {
        let dir = std::env::temp_dir().join(format!("ezh-pins-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        assert!(load_pins(&dir).unwrap().is_empty());
        save_pins(&dir, &Pins::from([("@you:example.org".into(), "key".into())])).unwrap();
        assert_eq!(load_pins(&dir).unwrap()["@you:example.org"], "key");
        std::fs::write(dir.join("pins.json"), "{\"@you").unwrap();
        assert!(load_pins(&dir).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
