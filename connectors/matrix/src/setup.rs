//! Commands you run yourself: `login`, `verify`, `trust` and `status`.
use crate::state::{self, Saved};
use anyhow::{bail, Context, Result};
use futures_util::StreamExt;
use matrix_sdk::config::SyncSettings;
use matrix_sdk::encryption::verification::{SasState, SasVerification, Verification, VerificationRequestState};
use matrix_sdk::encryption::CrossSigningResetAuthType;
use matrix_sdk::ruma::api::client::uiaa;
use matrix_sdk::ruma::{OwnedUserId, UserId};
use matrix_sdk::Client;
use std::io::Write;
use std::path::Path;
use std::time::Duration;

fn flag(args: &[String], name: &str) -> Option<String> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned()
}

fn prompt(label: &str) -> Result<String> {
    print!("{label}");
    std::io::stdout().flush()?;
    let mut s = String::new();
    std::io::stdin().read_line(&mut s)?;
    Ok(s.trim().to_string())
}

async fn ask_yes(label: &str) -> Result<bool> {
    let label = label.to_string();
    let answer = tokio::task::spawn_blocking(move || prompt(&label)).await??;
    Ok(matches!(answer.to_lowercase().as_str(), "y" | "yes"))
}

pub async fn login(dir: &Path, args: &[String]) -> Result<()> {
    let _lock = state::lock(dir)?;
    let homeserver = match flag(args, "--homeserver") {
        Some(h) => h,
        None => prompt("Homeserver (e.g. matrix.org or https://matrix.example.org): ")?,
    };
    let user = match flag(args, "--user") {
        Some(u) => u,
        None => prompt("Bot account, a dedicated one (e.g. ez or @ez:example.org): ")?,
    };
    if homeserver.is_empty() || user.is_empty() {
        bail!("need a homeserver and an account");
    }
    let password = match std::env::var("EZHARNESS_MATRIX_PASSWORD") {
        Ok(p) if !p.is_empty() => p,
        _ => rpassword::prompt_password("Password: ")?,
    };
    if dir.join("session.json").exists() {
        println!("Replacing the existing login: this creates a new device and a fresh encryption store.");
    }
    let client = new_login(dir, &homeserver, &user, &password).await?;
    let me = client.user_id().context("no account after login")?.to_owned();
    let device = client.device_id().context("no device after login")?.to_owned();
    println!("Logged in as {me} (device {device}).");
    client.sync_once(SyncSettings::default().timeout(Duration::from_secs(2))).await.context("first sync failed")?;
    set_up_cross_signing(&client, &me, &password).await?;
    println!("Encryption is set up: this device is signed by {me}'s cross-signing identity, so your apps will trust it.");
    println!();
    println!("Next:");
    println!("  1. Allow yourself: put EZHARNESS_GATEWAY_ALLOW=@you:your.server in ~/.ezharness/.env");
    println!("  2. Optional: `ezharness-matrix verify @you:your.server` to verify each other with emojis");
    println!("  3. Start the gateway in a project folder: `ezharness gateway -C ~/code/project`");
    println!("  4. In your Matrix app, start a direct message with {me}");
    Ok(())
}

/// Log in with a new store. Until that works, the login before stays: a mistyped
/// password mustn't cost the keys in its store.
async fn new_login(dir: &Path, homeserver: &str, user: &str, password: &str) -> Result<Client> {
    state::put_back(dir)?;
    let (store, old) = (dir.join("store"), dir.join(state::OLD_STORE));
    if store.exists() {
        std::fs::rename(&store, &old).with_context(|| format!("move {}", store.display()))?;
    }
    let result = log_in(dir, homeserver, user, password).await;
    if result.is_err() {
        // On Windows, the store of the failed login takes a moment to close. If it never
        // does, the next start puts the old one back.
        for _ in 0..50 {
            if state::put_back(dir).is_ok() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    } else if old.exists() {
        std::fs::remove_dir_all(&old).with_context(|| format!("remove {}", old.display()))?;
    }
    result
}

async fn log_in(dir: &Path, homeserver: &str, user: &str, password: &str) -> Result<Client> {
    let store = dir.join("store");
    let passphrase = state::random_hex(32)?;
    let client = Client::builder()
        .server_name_or_homeserver_url(homeserver)
        .sqlite_store(&store, Some(&passphrase))
        .build()
        .await
        .with_context(|| format!("can't reach a Matrix homeserver at {homeserver}"))?;
    client.matrix_auth().login_username(user, password).initial_device_display_name("ezharness gateway").send().await.context("login failed")?;
    let session = client.matrix_auth().session().context("no session after login")?;
    state::save(dir, &Saved { homeserver: client.homeserver().to_string(), passphrase, session })?;
    Ok(client)
}

/// Make sure this device is signed by the account's cross-signing identity:
/// create the identity, or replace one left over from an earlier login.
async fn set_up_cross_signing(client: &Client, me: &UserId, password: &str) -> Result<()> {
    let enc = client.encryption();
    enc.wait_for_e2ee_initialization_tasks().await;
    let id = || uiaa::UserIdentifier::Matrix(uiaa::MatrixUserIdentifier::new(me.localpart().to_owned()));
    if let Err(e) = enc.bootstrap_cross_signing_if_needed(None).await {
        let Some(info) = e.as_uiaa_response() else { return Err(e).context("setting up cross-signing failed") };
        let mut pw = uiaa::Password::new(id(), password.to_owned());
        pw.session = info.session.clone();
        enc.bootstrap_cross_signing(Some(uiaa::AuthData::Password(pw))).await.context("setting up cross-signing failed")?;
    }
    if enc.cross_signing_status().await.is_some_and(|s| s.is_complete()) {
        return Ok(());
    }
    // The account has an identity from an earlier login whose keys we don't have.
    println!("This account already has an encryption identity from an earlier login; replacing it so this device is trusted.");
    if let Some(handle) = enc.reset_cross_signing().await.context("resetting cross-signing failed")? {
        match handle.auth_type() {
            CrossSigningResetAuthType::Uiaa(info) => handle.auth(info.as_password_auth_data(id(), password.to_owned())).await?,
            CrossSigningResetAuthType::OAuth(info) => {
                println!("Approve the reset in your browser: {}", info.approval_url);
                handle.auth(info.as_auth_data()).await?
            }
        }
    }
    if !enc.cross_signing_status().await.is_some_and(|s| s.is_complete()) {
        bail!("cross-signing is still incomplete; try `ezharness-matrix login` again");
    }
    Ok(())
}

/// Interactive emoji verification with an allowed user, run in the terminal
/// where the bot lives (that's what makes it a trusted channel).
pub async fn verify(dir: &Path, who: Option<&String>) -> Result<()> {
    let user: OwnedUserId = who.context("usage: ezharness-matrix verify @you:example.org")?.as_str().try_into().context("not a Matrix ID like @you:example.org")?;
    let _lock = state::lock(dir)?;
    let client = state::client(dir, &state::load(dir)?).await?;
    let first = client.sync_once(SyncSettings::default().timeout(Duration::from_secs(2))).await?;
    let syncer = client.clone();
    let sync = tokio::spawn(async move {
        let _ = syncer.sync(SyncSettings::default().token(first.next_batch)).await;
    });
    let mut result = run_verification(&client, &user).await;
    if result.is_ok() {
        result = until_signed(&client, &user).await;
    }
    sync.abort();
    result?;
    pin(dir, &client, &user).await?;
    println!("✓ Verified {user}. Messages from your verified sessions now show as trusted, and your identity is pinned.");
    Ok(())
}

/// The emojis matched, and the sync sends the signature that says so. It only
/// counts once the server has it: nobody is verified by the emojis alone.
async fn until_signed(client: &Client, user: &UserId) -> Result<()> {
    for _ in 0..60 {
        if client.encryption().request_user_identity(user).await?.is_some_and(|i| i.is_verified()) {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    bail!("the emojis matched, but that didn't reach the server. Please try again")
}

async fn run_verification(client: &Client, user: &UserId) -> Result<()> {
    let identity = client
        .encryption()
        .request_user_identity(user)
        .await?
        .with_context(|| format!("{user} has no cross-signing identity yet: set up encryption (secure backup) in your Matrix app first"))?;
    let request = identity.request_verification().await.context("could not send the verification request")?;
    println!("Sent a verification request to {user}. Accept it in your Matrix app (it may show up in your direct chat with the bot)…");
    let mut changes = request.changes();
    let mut state = request.state();
    loop {
        match state {
            VerificationRequestState::Ready { .. } => {
                let sas = request.start_sas().await?.context("your app doesn't offer emoji verification")?;
                return compare_emojis(sas).await;
            }
            VerificationRequestState::Transitioned { verification: Verification::SasV1(sas) } => {
                sas.accept().await?;
                return compare_emojis(sas).await;
            }
            VerificationRequestState::Transitioned { .. } => bail!("your app started a verification method other than emojis"),
            VerificationRequestState::Done => return Ok(()),
            VerificationRequestState::Cancelled(info) => bail!("verification cancelled: {}", info.reason()),
            _ => {}
        }
        state = tokio::time::timeout(Duration::from_secs(300), changes.next()).await.context("timed out waiting for your app")?.context("verification ended")?;
    }
}

async fn compare_emojis(sas: SasVerification) -> Result<()> {
    let mut changes = sas.changes();
    let mut shown = false;
    loop {
        let state = tokio::time::timeout(Duration::from_secs(300), changes.next()).await.context("timed out")?.context("verification ended")?;
        match state {
            SasState::KeysExchanged { decimals, .. } if !shown => {
                shown = true;
                println!();
                match sas.emoji() {
                    Some(emojis) => {
                        for e in emojis.iter() {
                            println!("   {}  {}", e.symbol, e.description);
                        }
                    }
                    None => println!("   {} {} {}", decimals.0, decimals.1, decimals.2),
                }
                println!();
                if ask_yes("Does your app show the same, in the same order? [y/N] ").await? {
                    sas.confirm().await?;
                    println!("Confirmed; waiting for your app to confirm too…");
                } else {
                    sas.mismatch().await?;
                    bail!("they didn't match, so verification was cancelled");
                }
            }
            SasState::Done { .. } => return Ok(()),
            SasState::Cancelled(info) => bail!("verification cancelled: {}", info.reason()),
            _ => {}
        }
    }
}

/// Re-pin a user's current identity (after they reset their encryption).
pub async fn trust(dir: &Path, who: Option<&String>) -> Result<()> {
    let user: OwnedUserId = who.context("usage: ezharness-matrix trust @you:example.org")?.as_str().try_into().context("not a Matrix ID like @you:example.org")?;
    let _lock = state::lock(dir)?;
    let client = state::client(dir, &state::load(dir)?).await?;
    client.sync_once(SyncSettings::default().timeout(Duration::from_secs(2))).await?;
    let key = master_key(&client, &user).await?;
    let pins = state::load_pins(dir)?;
    match pins.get(user.as_str()) {
        Some(old) if *old == key => {
            println!("{user}'s identity is already trusted ({}).", short(&key));
            return Ok(());
        }
        Some(old) => println!("{user}'s identity changed: {} → {}", short(old), short(&key)),
        None => println!("{user}'s identity: {}", short(&key)),
    }
    if !ask_yes("Only continue if you reset your encryption yourself. Trust the new identity? [y/N] ").await? {
        bail!("not changed");
    }
    pin(dir, &client, &user).await?;
    println!("✓ Trusted.");
    Ok(())
}

pub async fn master_key(client: &Client, user: &UserId) -> Result<String> {
    let identity = client.encryption().request_user_identity(user).await?.with_context(|| format!("{user} has no cross-signing identity"))?;
    identity.master_key().get_first_key().map(|k| k.to_base64()).context("the identity has no master key")
}

async fn pin(dir: &Path, client: &Client, user: &UserId) -> Result<()> {
    let key = master_key(client, user).await?;
    let mut pins = state::load_pins(dir)?;
    pins.insert(user.to_string(), key);
    state::save_pins(dir, &pins)
}

fn short(key: &str) -> String {
    key.chars().take(12).collect::<String>() + "…"
}

pub async fn status(dir: &Path) -> Result<()> {
    let _lock = state::lock(dir)?;
    let saved = state::load(dir)?;
    println!("Homeserver: {}", saved.homeserver);
    println!("Account:    {}", saved.session.meta.user_id);
    println!("Device:     {}", saved.session.meta.device_id);
    let client = state::client(dir, &saved).await?;
    client.sync_once(SyncSettings::default().timeout(Duration::from_secs(2))).await?;
    let complete = client.encryption().cross_signing_status().await.is_some_and(|s| s.is_complete());
    println!("Cross-signing: {}", if complete { "set up (this device is trusted)" } else { "incomplete: run `ezharness-matrix login` again" });
    let pins = state::load_pins(dir)?;
    if pins.is_empty() {
        println!("Pinned identities: none yet (pinned on first message)");
    }
    for (user, key) in &pins {
        let identity = match <&UserId>::try_from(user.as_str()) {
            Ok(id) => client.encryption().request_user_identity(id).await.ok().flatten(),
            Err(_) => None,
        };
        let verified = if identity.is_some_and(|i| i.is_verified()) { "verified" } else { "not verified: `ezharness-matrix verify` does that" };
        println!("Pinned: {user} {} ({verified})", short(key));
    }
    println!("Rooms:      {}", client.joined_rooms().len());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_login_that_fails_leaves_the_one_before() {
        let dir = std::env::temp_dir().join(format!("ezh-login-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("store")).unwrap();
        std::fs::write(dir.join("store/keys"), "old").unwrap();
        let why = new_login(&dir, "", "bot", "wrong").await.unwrap_err().to_string();
        assert!(why.starts_with("can't reach a Matrix homeserver"), "{why}");
        assert_eq!(std::fs::read_to_string(dir.join("store/keys")).unwrap(), "old");
        // One that was cut off halfway left its own store.
        std::fs::rename(dir.join("store"), dir.join(state::OLD_STORE)).unwrap();
        std::fs::create_dir_all(dir.join("store")).unwrap();
        state::put_back(&dir).unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("store/keys")).unwrap(), "old");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
