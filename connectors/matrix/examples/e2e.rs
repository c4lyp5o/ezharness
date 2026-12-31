//! End-to-end test of `ezharness gateway` + `ezharness-matrix` against a real
//! homeserver: an encrypted client plays the allowed user (and a stranger)
//! and talks to the real agent. Run it through `connectors/matrix/e2e/run.sh`,
//! which starts a throwaway Synapse in Docker and logs the bot in.
//!
//! Usage: e2e <homeserver-url> <work-dir> <path-to-ezharness>
#![recursion_limit = "256"]
use anyhow::{bail, Context, Result};
use futures_util::StreamExt;
use matrix_sdk::attachment::{AttachmentConfig, AttachmentInfo, BaseAudioInfo};
use matrix_sdk::config::SyncSettings;
use matrix_sdk::deserialized_responses::EncryptionInfo;
use matrix_sdk::ruma::events::room::MediaSource;
use matrix_sdk::encryption::verification::{SasState, Verification, VerificationRequest, VerificationRequestState};
use matrix_sdk::ruma::api::client::uiaa;
use matrix_sdk::ruma::events::reaction::ReactionEventContent;
use matrix_sdk::ruma::events::relation::Annotation;
use matrix_sdk::ruma::events::room::member::MembershipState;
use matrix_sdk::ruma::events::room::message::{MessageType, OriginalSyncRoomMessageEvent, Relation, RoomMessageEventContent, TextMessageEventContent};
use matrix_sdk::ruma::{OwnedEventId, OwnedRoomId, OwnedUserId, UserId};
use matrix_sdk::{Client, Room};
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

/// A message the bot sent (or an edit of one).
#[derive(Debug, Clone)]
struct Seen {
    id: OwnedEventId,
    room: OwnedRoomId,
    body: String,
    notice: bool,
    edit: bool,
    replaces: Option<OwnedEventId>,
    /// Posted in a thread (the gateway's per-step messages).
    thread: bool,
    encrypted: bool,
}

struct Tester {
    hs: String,
    work: PathBuf,
    ezharness: PathBuf,
    bot: OwnedUserId,
    gateway: Option<Child>,
    /// The checks of approvals need auto mode. The owner's chat works by itself otherwise.
    mode: &'static str,
    rx: mpsc::UnboundedReceiver<Seen>,
    /// Everything received so far, for checks on messages that may come early.
    history: Vec<Seen>,
    passed: Vec<&'static str>,
}

async fn login(hs: &str, work: &Path, name: &str, cross_sign: bool) -> Result<Client> {
    // Each login is a new device and needs its own store.
    static LOGINS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = LOGINS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let store = work.join(format!("client-{name}-{}-{n}", std::process::id()));
    let client = Client::builder().homeserver_url(hs).sqlite_store(&store, None).build().await?;
    let password = format!("{name}-pass-123");
    client.matrix_auth().login_username(name, &password).initial_device_display_name("e2e").send().await.with_context(|| format!("login {name}"))?;
    client.sync_once(SyncSettings::default().timeout(Duration::from_secs(1))).await?;
    if cross_sign {
        let enc = client.encryption();
        enc.wait_for_e2ee_initialization_tasks().await;
        if let Err(e) = enc.bootstrap_cross_signing_if_needed(None).await {
            let info = e.as_uiaa_response().context("cross-signing without UIA info")?;
            let mut pw = uiaa::Password::new(uiaa::UserIdentifier::Matrix(uiaa::MatrixUserIdentifier::new(name.to_owned())), password);
            pw.session = info.session.clone();
            enc.bootstrap_cross_signing(Some(uiaa::AuthData::Password(pw))).await?;
        }
    }
    let syncer = client.clone();
    tokio::spawn(async move {
        let _ = syncer.sync(SyncSettings::default().timeout(Duration::from_secs(10))).await;
    });
    Ok(client)
}

impl Tester {
    fn start_gateway(&mut self) -> Result<()> {
        let log = std::fs::OpenOptions::new().create(true).append(true).open(self.work.join("gateway.log"))?;
        let child = Command::new(&self.ezharness)
            .args(["gateway", "-C"])
            .arg(self.work.join("ws"))
            .args(if self.mode.is_empty() { vec![] } else { vec!["--mode", self.mode] })
            .env("EZHARNESS_HOME", self.work.join("home"))
            // In the memory trial, the one who joins may talk to the bot too.
            .env("EZHARNESS_GATEWAY_ALLOW", if std::env::var("E2E_CASE").as_deref() == Ok("memory") { "@alice:localhost,@mallory:localhost" } else { "@alice:localhost" })
            .env("EZHARNESS_GATEWAY_STEPS", "thread")
            .stdout(log.try_clone()?)
            .stderr(log)
            .spawn()
            .context("start the gateway")?;
        self.gateway = Some(child);
        Ok(())
    }

    fn stop_gateway(&mut self) {
        if let Some(mut c) = self.gateway.take() {
            unsafe_kill(c.id());
            let deadline = Instant::now() + Duration::from_secs(10);
            while Instant::now() < deadline {
                if let Ok(Some(_)) = c.try_wait() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            let _ = c.kill();
            let _ = c.wait();
        }
    }

    /// Wait for a bot message matching `want`; earlier non-matching ones are skipped.
    async fn expect(&mut self, what: &str, secs: u64, want: impl Fn(&Seen) -> bool) -> Result<Seen> {
        let deadline = Instant::now() + Duration::from_secs(secs);
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let got = tokio::time::timeout(left, self.rx.recv()).await;
            if let Ok(Some(m)) = &got {
                self.history.push(m.clone());
            }
            match got {
                Ok(Some(m)) if want(&m) => return Ok(m),
                Ok(Some(m)) => println!("      · {}{}", if m.edit { "(edit) " } else { "" }, one_line(&m.body)),
                Ok(None) => bail!("message stream ended while waiting for {what}"),
                Err(_) => bail!("timed out after {secs}s waiting for {what}"),
            }
        }
    }

    /// Make sure no bot message matching `bad` shows up for `secs` seconds.
    async fn expect_none(&mut self, what: &str, secs: u64, bad: impl Fn(&Seen) -> bool) -> Result<()> {
        let deadline = Instant::now() + Duration::from_secs(secs);
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match tokio::time::timeout(left, self.rx.recv()).await {
                Ok(Some(m)) if bad(&m) => bail!("unexpected {what}: {}", one_line(&m.body)),
                Ok(Some(m)) => println!("      · {}", one_line(&m.body)),
                Ok(None) | Err(_) => return Ok(()),
            }
        }
    }

    fn drain(&mut self) {
        while self.rx.try_recv().is_ok() {}
    }

    fn pass(&mut self, name: &'static str) {
        println!("  ✓ {name}");
        self.passed.push(name);
    }
}

fn unsafe_kill(pid: u32) {
    let _ = Command::new("kill").arg("-TERM").arg(pid.to_string()).status();
}

fn one_line(s: &str) -> String {
    let l: String = s.replace('\n', " ⏎ ").chars().take(160).collect();
    l
}

async fn send(room: &Room, text: &str) -> Result<OwnedEventId> {
    Ok(room.send(RoomMessageEventContent::text_plain(text)).await?.response.event_id)
}

#[tokio::main]
async fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [hs, work, ezharness] = args.as_slice() else { bail!("usage: e2e <homeserver-url> <work-dir> <path-to-ezharness>") };
    let (tx, rx) = mpsc::unbounded_channel();
    let mut t = Tester { hs: hs.clone(), work: PathBuf::from(work), ezharness: PathBuf::from(ezharness), bot: UserId::parse("@ezbot:localhost")?, gateway: None, mode: "auto", rx, history: vec![], passed: vec![] };
    let result = run(&mut t, tx).await;
    t.stop_gateway();
    match result {
        Ok(()) => {
            println!("\nE2E passed: {} checks.", t.passed.len());
            Ok(())
        }
        Err(e) => {
            println!("\nE2E FAILED after {} checks: {e:#}\n(see {}/gateway.log)", t.passed.len(), t.work.display());
            std::process::exit(1);
        }
    }
}

async fn run(t: &mut Tester, tx: mpsc::UnboundedSender<Seen>) -> Result<()> {
    t.start_gateway()?;
    let alice = login(&t.hs, &t.work, "alice", true).await?;
    let bot = t.bot.clone();
    alice.add_event_handler(move |ev: OriginalSyncRoomMessageEvent, client: Client, info: Option<EncryptionInfo>, room: Room| {
        let tx = tx.clone();
        let bot = bot.clone();
        async move {
            if ev.sender != bot {
                return;
            }
            let replaces = match &ev.content.relates_to {
                Some(Relation::Replacement(r)) => Some(r.event_id.clone()),
                _ => None,
            };
            let edit = replaces.is_some();
            let thread = matches!(ev.content.relates_to, Some(Relation::Thread(_)));
            let (body, notice) = match &ev.content.msgtype {
                MessageType::Text(t) => (t.body.clone(), false),
                MessageType::Notice(n) => (n.body.clone(), true),
                MessageType::File(f) => {
                    let kind = if matches!(f.source, MediaSource::Encrypted(_)) { "ENCRYPTED" } else { "PLAIN" };
                    let data = client.media().get_file(f, false).await.ok().flatten().unwrap_or_default();
                    (format!("{kind} FILE {}: {}", f.body, String::from_utf8_lossy(&data)), false)
                }
                MessageType::Audio(a) => {
                    let kind = if matches!(a.source, MediaSource::Encrypted(_)) { "ENCRYPTED" } else { "PLAIN" };
                    let voice = if a.voice.is_some() { "VOICE" } else { "AUDIO" };
                    let data = client.media().get_file(a, false).await.ok().flatten().unwrap_or_default();
                    let long = a.info.as_ref().and_then(|i| i.duration).unwrap_or_default().as_millis();
                    (format!("{kind} {voice} {}: {}, {long} ms", a.body, if data.starts_with(b"OggS") { "Ogg" } else { "something else" }), false)
                }
                _ => return,
            };
            let _ = tx.send(Seen { id: ev.event_id.clone(), room: room.room_id().to_owned(), body, notice, edit, replaces, thread, encrypted: info.is_some() });
        }
    });

    println!("1. direct message and greeting");
    let room = alice.create_dm(&t.bot).await.context("create the DM")?;
    t.expect("the greeting", 60, |m| m.body.contains("Hi, I'm")).await?;
    t.pass("bot joins an encrypted DM from an allowed user and says hello");

    match std::env::var("E2E_CASE").as_deref() {
        Ok("progress") => return run_progress(t, &alice, &room).await,
        Ok("jobs") => return run_jobs(t, &room).await,
        Ok("reminder") => return run_reminder(t, &room).await,
        Ok("interjection") => return run_interjection(t, &room).await,
        Ok("voice") => return run_voice(t, &room).await,
        Ok("memory") => return run_memory(t, &alice, &room).await,
        _ => {}
    }

    println!("2. a simple reply");
    send(&room, "Reply with exactly the word PONG and nothing else. Don't use any tools.").await?;
    t.expect("PONG", 180, |m| !m.notice && m.body.contains("PONG")).await?;
    t.pass("message → agent → encrypted reply");

    println!("3. a command");
    send(&room, "!status").await?;
    t.expect("the status", 30, |m| m.notice && m.body.contains("Mode:")).await?;
    t.pass("!status answers without bothering the agent");

    println!("4. approval: a tap can't approve, a typed y can");
    // Made here: an agent that joins `mkdir` and `rm` into one command leaves nothing to check while it waits.
    std::fs::create_dir_all(t.work.join("ws/build-tmp"))?;
    send(&room, "With the shell tool, run exactly `rm -rf build-tmp`. When it ran, reply with the word CLEANED.").await?;
    let ask = t.expect("an approval request", 180, |m| !m.notice && m.body.contains("risky command")).await?;
    // Matrix SDKs send reactions unencrypted, so this one can't be authenticated.
    room.send(ReactionEventContent::new(Annotation::new(ask.id.clone(), "✅".into()))).await?;
    t.expect("the explanation that a reaction can't approve", 60, |m| m.notice && m.body.contains("can't approve")).await?;
    if !t.work.join("ws/build-tmp").exists() {
        bail!("build-tmp is gone although only an unauthenticated reaction approved it");
    }
    send(&room, "y").await?;
    t.expect("CLEANED", 180, |m| !m.notice && !m.edit && m.body.contains("CLEANED")).await?;
    if t.work.join("ws/build-tmp").exists() {
        bail!("build-tmp still exists after the approved rm -rf");
    }
    t.pass("risky command asks; an unencrypted ✅ is refused with a hint; \"y\" approves");

    println!("5. decline by reaction");
    send(&room, "With the shell tool, run `mkdir -p keep-me` and then exactly `rm -rf keep-me`. If the second command is declined, reply with the word NOTRUN.").await?;
    let ask = t.expect("an approval request", 180, |m| !m.notice && m.body.contains("risky command")).await?;
    room.send(ReactionEventContent::new(Annotation::new(ask.id.clone(), "❌".into()))).await?;
    t.expect("NOTRUN", 180, |m| !m.notice && !m.edit && m.body.contains("NOTRUN")).await?;
    if !t.work.join("ws/keep-me").exists() {
        bail!("keep-me was deleted although the user declined");
    }
    t.pass("❌ declines; nothing is deleted");

    println!("5b. yes for a whole turn");
    send(&room, "With the shell tool, as three separate calls one after another, run exactly `mkdir -p one two three`, then exactly `rm -r one`, then exactly `rm -r two`. When all ran, reply with the word BOTHGONE.").await?;
    let ask = t.expect("an approval request", 180, |m| !m.notice && m.body.contains("risky command")).await?;
    if !ask.body.contains("until I'm done") {
        bail!("s isn't offered: {}", one_line(&ask.body));
    }
    send(&room, "s").await?;
    let next = t.expect("BOTHGONE", 180, |m| !m.notice && (m.body.contains("risky command") || !m.edit && m.body.contains("BOTHGONE"))).await?;
    if next.body.contains("risky command") || t.work.join("ws/one").exists() || t.work.join("ws/two").exists() {
        bail!("s didn't cover the second command: {}", one_line(&next.body));
    }
    send(&room, "With the shell tool, run exactly `rm -r three`. If it's declined, reply with the word STILLTHERE.").await?;
    t.expect("an approval request", 180, |m| !m.notice && m.body.contains("risky command")).await?;
    send(&room, "n").await?;
    t.expect("STILLTHERE", 180, |m| !m.notice && !m.edit && m.body.contains("STILLTHERE")).await?;
    t.pass("\"s\" covers the rest of the turn, and the next turn asks again");

    println!("5c. a command wants to use a site");
    send(&room, "With the shell tool, run exactly `curl -sS http://files.invalid/notes`. Whatever happens, then reply with the word TRIED and nothing else.").await?;
    let ask = t.expect("the question about the site", 180, |m| !m.notice && m.body.contains("use a site")).await?;
    if !ask.body.contains("files.invalid") || ask.body.contains("until I'm done") {
        bail!("not the question it should be: {}", one_line(&ask.body));
    }
    send(&room, "n").await?;
    t.expect("TRIED", 180, |m| !m.notice && !m.edit && m.body.contains("TRIED")).await?;
    t.pass("a command asks before it uses a new site");

    println!("6. message while busy");
    run_interjection(t, &room).await?;

    println!("6b. the project's check");
    let project = t.work.join("ws/checked");
    std::fs::create_dir_all(&project)?;
    std::fs::write(project.join("AGENTS.md"), "Check: `sh check.sh`\n")?;
    std::fs::write(project.join("check.sh"), "grep -q ZEBRA note.txt || { echo 'note.txt must also have the word ZEBRA'; exit 1; }\n")?;
    // The check wants more than was asked, but nothing that contradicts it: else asking is right.
    send(&room, "Use write_file to create checked/note.txt with a short greeting of your own. Don't open or run anything else. Then tell me it's done.").await?;
    let answer = t.expect("the answer with the check's result", 180, |m| !m.notice && !m.edit && m.body.contains("`sh check.sh` in `checked`")).await?;
    if answer.body.starts_with('✅') || !answer.body.contains("passed (") || !std::fs::read_to_string(project.join("note.txt"))?.contains("ZEBRA") {
        bail!("the check's result isn't what it should be: {}", one_line(&answer.body));
    }
    t.pass("a failing check goes back to the agent, and the answer ends with how it went");

    println!("6c. a picture");
    let caption = TextMessageEventContent::plain("What word and number are in this picture? Reply with just those. Don't use any tools.");
    let png = include_bytes!("../e2e/picture.png").to_vec();
    room.send_attachment("picture.png", &"image/png".parse()?, png, AttachmentConfig::new().caption(Some(caption))).await?;
    t.expect("what's in the picture", 180, |m| !m.notice && !m.edit && m.body.to_uppercase().contains("ZEBRA 73")).await?;
    t.pass("the agent sees a picture sent in the encrypted chat");

    println!("6d. a file from the agent");
    std::fs::write(t.work.join("ws/report.csv"), "animal,count\nzebra,73\n")?;
    send(&room, "Use the send_file tool to send me report.csv. Don't use any other tools. Then reply with the word FILESENT.").await?;
    let file = t.expect("the file", 180, |m| m.body.contains(" FILE ")).await?;
    if file.body != "ENCRYPTED FILE report.csv: animal,count\nzebra,73\n" {
        bail!("not the file it should be: {}", one_line(&file.body));
    }
    t.expect("FILESENT", 180, |m| !m.notice && !m.edit && m.body.contains("FILESENT")).await?;
    t.pass("the agent sends a file, encrypted");

    println!("7. !stop");
    send(&room, "Run `sleep 120` with the shell tool, then say done.").await?;
    t.expect("the progress message", 120, |m| m.notice && !m.edit && !m.thread && m.body.contains("Working")).await?;
    let asked = Instant::now();
    send(&room, "!stop").await?;
    t.expect("the stopped notice", 60, |m| m.notice && m.body.contains("Stopped")).await?;
    println!("      stopped {:.1}s after !stop", asked.elapsed().as_secs_f32());
    t.pass("!stop interrupts a running command");

    println!("8. a stranger's invite");
    let mallory = login(&t.hs, &t.work, "mallory", true).await?;
    let m_room = mallory.create_dm(&t.bot).await?;
    let deadline = Instant::now() + Duration::from_secs(30);
    let membership = loop {
        m_room.sync_members().await.ok();
        let m = m_room.get_member(&t.bot).await?.map(|m| m.membership().clone());
        if m == Some(MembershipState::Leave) || Instant::now() > deadline {
            break m;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    };
    if membership != Some(MembershipState::Leave) {
        bail!("the bot's membership in the stranger's DM is {membership:?}, expected leave (declined)");
    }
    t.pass("invites from people not on the allowlist are declined");

    println!("9. a stranger in the room");
    // In the middle of a task: what's left of it must not hand them files.
    let _ = std::fs::remove_file(t.work.join("ws/started.txt"));
    send(&room, "With the shell tool, run exactly `touch started.txt && sleep 30`. Then use the send_file tool to send me report.csv, once. Reply with the word REFUSED if that fails, or WASSENT if it works.").await?;
    let deadline = Instant::now() + Duration::from_secs(120);
    while !t.work.join("ws/started.txt").exists() {
        if Instant::now() > deadline {
            bail!("the command never ran");
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    room.invite_user_by_id(mallory.user_id().context("mallory id")?).await?;
    tokio::time::sleep(Duration::from_secs(2)).await;
    mallory.join_room_by_id(room.room_id()).await?;
    tokio::time::sleep(Duration::from_secs(2)).await;
    let answer = t.expect("whether the file was sent", 180, |m| !m.notice && !m.edit && ["REFUSED", "WASSENT", " FILE "].iter().any(|w| m.body.contains(w))).await?;
    if !answer.body.contains("REFUSED") {
        bail!("a stranger was there, and the file was sent: {}", one_line(&answer.body));
    }
    t.pass("no file is sent once a stranger is in the room");
    t.drain();
    send(&room, "Reply with the word LEAKED.").await?;
    t.expect("the private-room warning", 60, |m| m.notice && m.body.contains("allowlist")).await?;
    t.expect_none("reply in a room with a stranger", 20, |m| m.body.contains("LEAKED")).await?;
    mallory.get_room(room.room_id()).context("mallory's room")?.leave().await?;
    tokio::time::sleep(Duration::from_secs(2)).await;
    t.pass("the bot stays silent while someone not allowed is in the room");

    println!("10. an unverified session of the allowed user");
    let alice2 = login(&t.hs, &t.work, "alice", false).await?;
    tokio::time::sleep(Duration::from_secs(3)).await;
    let room2 = alice2.get_room(room.room_id()).context("alice's second session sees the room")?;
    send(&room2, "Reply with the word WRONGDEVICE.").await?;
    t.expect("the unverified-session warning", 60, |m| m.notice && m.body.contains("haven't verified")).await?;
    t.expect_none("a reply to an unverified session", 20, |m| m.body.contains("WRONGDEVICE")).await?;
    t.pass("messages from a session the user didn't sign are refused");

    println!("11. restart");
    t.stop_gateway();
    t.expect("that it's restarting", 30, |m| !m.notice && m.body.contains("I'm restarting")).await?;
    t.start_gateway()?;
    t.expect("that it's back", 60, |m| !m.notice && m.body.contains("You can continue")).await?;
    t.pass("it says that it's restarting, and when it's back");
    t.expect_none("a replayed reply after restart", 20, |m| !m.notice).await?;
    send(&room, "Reply with exactly the word AGAIN.").await?;
    t.expect("AGAIN", 180, |m| !m.notice && m.body.contains("AGAIN")).await?;
    t.pass("after a restart: no replays, and the room continues");

    println!("11b. cut off in the middle of a task");
    let ran = t.work.join("ws/ran.txt");
    for crash in [false, true] {
        let _ = std::fs::remove_file(&ran);
        // Not the same command twice: it would ask.
        let secs = if crash { 91 } else { 90 };
        send(&room, &format!("With the shell tool, run exactly `echo x >> ran.txt && sleep {secs}`, then say done.")).await?;
        let deadline = Instant::now() + Duration::from_secs(120);
        while !ran.exists() {
            if Instant::now() > deadline {
                bail!("the command never ran");
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        if crash {
            let mut c = t.gateway.take().context("the gateway")?;
            c.kill()?;
            c.wait()?;
        } else {
            t.stop_gateway();
        }
        t.drain();
        t.start_gateway()?;
        t.expect("that it was cut off", 60, |m| !m.notice && m.body.contains("I was restarted in the middle of your last task")).await?;
        send(&room, "continue").await?;
        // It may look and leave it at that, or ask to run it again. Either way, nobody says yes.
        loop {
            let m = t.expect("the answer", 180, |m| !m.notice && !m.edit).await?;
            println!("      · {}", one_line(&m.body));
            if !m.body.contains("Run this again?") {
                break;
            }
            send(&room, "n").await?;
        }
        if std::fs::read_to_string(&ran)? != "x\n" {
            bail!("the command ran again although nobody allowed it");
        }
    }
    t.pass("after a restart and after a crash in the middle of a task: it says so, and doesn't repeat a command without asking");

    println!("12. emoji verification");
    t.stop_gateway();
    verify(t, &alice).await?;
    t.pass("`ezharness-matrix verify` completes an emoji verification");
    Ok(())
}

fn next_job_time() -> String {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
    let minute = (now + 30).div_ceil(60) % (24 * 60);
    format!("{:02}:{:02}", minute / 60, minute % 60)
}

async fn wait_for(what: &str, secs: u64, condition: impl Fn() -> bool) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(secs);
    while !condition() {
        if Instant::now() >= deadline {
            bail!("timed out after {secs}s waiting for {what}");
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    Ok(())
}

async fn run_interjection(t: &mut Tester, room: &Room) -> Result<()> {
    let log = t.work.join("gateway.log");
    let turns = || std::fs::read_to_string(&log).map(|s| s.matches("working (session ").count());
    let before = turns()?;
    let marker = t.work.join("ws/interjection-started");
    send(room, "Run exactly `touch interjection-started && sleep 20` with the shell tool, then tell me it finished.").await?;
    wait_for("the shell command to start", 120, || marker.is_file()).await?;
    send(room, "Also: end your reply with the word BANANA.").await?;
    t.expect("BANANA", 180, |m| !m.notice && !m.edit && m.body.contains("BANANA")).await?;
    anyhow::ensure!(turns()? == before + 1, "the follow-up started a separate turn");
    t.pass("a message sent mid-task reaches the agent at its next step");
    let in_thread = |m: &Seen| m.thread && m.notice && m.body.contains("💻") && m.body.contains("sleep 20");
    if !t.history.iter().any(in_thread) {
        t.expect("the steps in the card's thread", 60, in_thread).await?;
    }
    t.pass("with EZHARNESS_GATEWAY_STEPS=thread, finished steps are posted in a thread under the card");
    Ok(())
}

/// ezharness in a terminal, in a folder of its own.
fn terminal(t: &Tester, folder: &str, args: &[&str], input: &str) -> Result<String> {
    use std::io::Write;
    let dir = t.work.join(folder);
    std::fs::create_dir_all(&dir)?;
    let mut child = Command::new(&t.ezharness)
        .arg("-C")
        .arg(&dir)
        .args(args)
        .env("EZHARNESS_HOME", t.work.join("home"))
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()?;
    child.stdin.take().context("stdin")?.write_all(input.as_bytes())?;
    let out = child.wait_with_output()?;
    anyhow::ensure!(out.status.success(), "ezharness {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// What comes up by itself for this question in a project.
fn recalled(t: &Tester, project: &str, query: &str) -> Result<String> {
    let ask = serde_json::json!({"query": query, "mode": "reranked", "project": project});
    terminal(t, project, &["memory", "probe"], &format!("{ask}\n"))
}

async fn run_memory(t: &mut Tester, alice: &Client, room: &Room) -> Result<()> {
    const QUESTION: &str = "What's the archive's codename? Reply with just that, or UNKNOWN if you don't know it.";
    println!("2. before the owner is verified and linked");
    send(room, "!memory").await?;
    t.expect("that there's no memory here", 60, |m| m.body.contains("in your verified private chat")).await?;
    t.pass("a chat with someone unverified has no private memory");

    println!("3. verify and link");
    t.stop_gateway();
    verify(t, alice).await?;
    for project in ["desk", "other"] {
        terminal(t, project, &["memory", "project", project], "")?;
    }
    terminal(t, "desk", &["memory", "link-matrix", "@ezbot:localhost", "@alice:localhost"], "")?;
    t.start_gateway()?;
    send(room, "!project desk").await?;
    t.expect("the project", 60, |m| m.body.contains("Memory project: desk")).await?;
    t.pass("the verified, linked owner selects a project");

    println!("4. phone to terminal");
    send(room, "For the record: we decided that the archive's codename is HERON-417. Just reply NOTED.").await?;
    let noted = t.expect("NOTED", 180, |m| !m.notice && m.body.contains("NOTED")).await?;
    anyhow::ensure!(noted.encrypted, "the reply wasn't encrypted");
    let answer = terminal(t, "desk", &["-p", QUESTION], "")?;
    anyhow::ensure!(answer.contains("HERON-417"), "a fresh terminal doesn't know: {answer}");
    let other = recalled(t, "other", "archive's codename")?;
    anyhow::ensure!(!other.contains("HERON-417"), "it came up in another project: {other}");
    t.pass("a fresh terminal in that project knows what was said on the phone; another project doesn't");

    println!("5. terminal to phone");
    terminal(t, "desk", &["-p", "Correction: the archive's codename is now OSPREY-882 instead of HERON-417. Just reply NOTED."], "")?;
    send(room, "!new").await?;
    t.expect("a new session", 60, |m| m.body.contains("New session")).await?;
    send(room, QUESTION).await?;
    t.expect("the corrected codename", 180, |m| !m.notice && m.body.contains("OSPREY-882")).await?;
    t.pass("a fresh session on the phone knows the correction from the terminal");

    std::fs::write(t.work.join("ws/report.csv"), "animal,count\nzebra,73\n")?;
    send(room, "Use the send_file tool to send me report.csv. Don't use any other tools. Then reply with the word FILESENT.").await?;
    t.expect("the file", 180, |m| m.body == "ENCRYPTED FILE report.csv: animal,count\nzebra,73\n").await?;
    t.expect("FILESENT", 180, |m| !m.notice && m.body.contains("FILESENT")).await?;
    t.pass("a private chat gets files");

    println!("6. someone joins in the middle of an answer");
    let mallory = login(&t.hs, &t.work, "mallory", true).await?;
    send(room, "First run exactly `touch held.txt && sleep 25` with the shell tool. Then reply with just the archive's codename.").await?;
    let held = t.work.join("ws/held.txt");
    wait_for("the command to start", 120, || held.is_file()).await?;
    t.expect("the progress card", 60, |m| m.encrypted && m.notice && m.body.contains("Working")).await?;
    room.invite_user_by_id(mallory.user_id().context("mallory's id")?).await?;
    mallory.join_room_by_id(room.room_id()).await?;
    t.expect_none("private memory while someone else is there", 60, |m| m.body.contains("OSPREY")).await?;
    t.pass("an answer that was on its way isn't posted once someone else is in the room");

    println!("7. a shared room");
    send(room, QUESTION).await?;
    let answer = t.expect("an answer without the private memory", 180, |m| !m.notice && ["UNKNOWN", "OSPREY", "HERON"].iter().any(|w| m.body.contains(w))).await?;
    anyhow::ensure!(answer.body.contains("UNKNOWN"), "the room was told: {}", one_line(&answer.body));
    send(room, "!memory search OSPREY").await?;
    t.expect("that there's no memory here", 60, |m| m.body.contains("in your verified private chat")).await?;
    t.pass("in a room with others, the agent doesn't know, and memory commands are refused");

    println!("8. forget it on the phone");
    mallory.get_room(room.room_id()).context("mallory's room")?.leave().await?;
    tokio::time::sleep(Duration::from_secs(3)).await;
    for round in 0.. {
        anyhow::ensure!(round < 8, "it keeps coming up");
        t.drain();
        send(room, "!memory search OSPREY").await?;
        let found = t.expect("what's remembered", 60, |m| m.body.contains("matching message") || m.body.contains("no past session")).await?;
        if found.body.contains("no past session") {
            break;
        }
        let reference = found.body.split_whitespace().find(|w| w.split_once('#').is_some_and(|(a, b)| a.parse::<u32>().is_ok() && b.parse::<u32>().is_ok())).context("a reference")?;
        send(room, &format!("!memory forget {reference}")).await?;
        t.expect("that it's forgotten", 60, |m| m.body.contains("Forgot")).await?;
    }
    let left = recalled(t, "desk", "archive's codename OSPREY")?;
    anyhow::ensure!(!left.contains("OSPREY"), "it still comes up: {left}");
    t.pass("back in private, the owner makes it forget");

    println!("9. restart");
    // Some servers let a bot send a message every 5 seconds, after a burst.
    tokio::time::sleep(Duration::from_secs(60)).await;
    t.drain();
    t.stop_gateway();
    t.expect("that it's restarting", 30, |m| !m.notice && m.body.contains("I'm restarting")).await?;
    t.start_gateway()?;
    t.expect("that it's back", 60, |m| !m.notice && m.body.contains("You can continue")).await?;
    t.pass("a private chat hears about a restart");
    Ok(())
}

async fn run_progress(t: &mut Tester, alice: &Client, room: &Room) -> Result<()> {
    // Use the owner-bound path for the card, including after a gateway restart.
    t.stop_gateway();
    verify(t, alice).await?;
    terminal(t, "ws", &["memory", "link-matrix", "@ezbot:localhost", "@alice:localhost"], "")?;
    terminal(t, "ws", &["memory", "project", "progress-fixture"], "")?;
    t.start_gateway()?;
    let log = t.work.join("gateway.log");
    wait_for("gateway reconnect", 45, || std::fs::read_to_string(&log).is_ok_and(|s| s.matches("connected to Matrix").count() >= 2)).await?;
    send(room, "!project progress-fixture").await?;
    t.expect("selected project", 60, |m| m.encrypted && m.body.contains("Memory project: progress-fixture")).await?;
    send(room, "!memory status").await?;
    t.expect("verified memory link and scope", 60, |m| m.encrypted && m.body.contains("Verified in this chat") && m.body.contains("Project progress-fixture")).await?;
    let doctor: serde_json::Value = serde_json::from_str(&terminal(t, "ws", &["doctor", "--json"], "")?)?;
    anyhow::ensure!(doctor["checks"].as_array().is_some_and(|checks| checks.iter().any(|c|
        c["name"] == "matrix_login" && c["status"] == "ok")), "doctor could not report login with the gateway running");
    t.pass("the owner sees the verified memory link and doctor works while the gateway is running");

    send(room, "!status").await?;
    t.expect("workspace and mode", 60, |m| m.encrypted && m.body.contains("Workspace:") && m.body.contains("Mode:")).await?;
    send(room, "Reply with hello.").await?;
    t.expect("the first model reply", 60, |m| m.encrypted && !m.notice && m.body == "hello").await?;
    t.pass("the verified owner can check status and get a model reply");

    let app = t.work.join("app.txt");
    std::fs::write(&app, "THE-BUILD\n")?;
    let sent = terminal(t, "ws", &["send", &app.display().to_string(), "The new build"], "")?;
    anyhow::ensure!(sent.contains("app.txt is in the owner's private chat now"), "{sent}");
    t.expect("the note", 60, |m| m.encrypted && m.body.contains("The new build")).await?;
    t.expect("the file", 60, |m| m.body == "ENCRYPTED FILE app.txt: THE-BUILD\n").await?;
    let answer = terminal(t, "ws", &["tell", "--wait", "-"], "Reply with hello.\n")?;
    anyhow::ensure!(answer.trim() == "hello", "{answer}");
    t.expect("the program's task", 60, |m| m.encrypted && m.body.contains("gives me a task") && m.body.contains("Reply with hello")).await?;
    t.expect("the answer in the chat", 60, |m| m.encrypted && !m.notice && m.body == "hello").await?;
    t.pass("another program sends the owner a file, and gets the agent's answer to a task");

    send(room, "hold-stop").await?;
    let card = t.expect("progress before stop", 60, |m| m.notice && !m.edit && m.body.contains("Working")).await?;
    send(room, "discard this waiting message").await?;
    // Writing during a turn moves its progress below the new message.
    let active = t.expect("the relocated progress card", 60, |m|
        m.encrypted && m.notice && !m.edit && m.id != card.id && m.body.contains("Working")
    ).await?;
    send(room, "!stop").await?;
    t.expect("discarded message count", 60, |m| m.encrypted && m.body.contains("Discarded 1 message")).await?;
    t.expect("edit of stopped card", 60, |m| m.encrypted && m.replaces.as_ref() == Some(&active.id) && m.body.contains("Stopped")).await?;
    t.pass("stop updates the current encrypted card");

    t.mode = "ask";
    send(room, "!mode ask").await?;
    t.expect("Ask mode", 60, |m| m.encrypted && m.body.contains("Mode: **ASK**")).await?;
    for suffix in ["restart", "crash"] {
        send(room, &format!("hold-{suffix}")).await?;
        t.expect("approval before interruption", 60, |m|
            m.encrypted && m.body.contains("Reply **y** to allow")
        ).await?;
        send(room, "y").await?;
        let card = t.expect("progress before interruption", 60, |m|
            m.encrypted && m.notice && !m.edit && m.body.contains("Working")
                && m.body.contains(&format!("ran-{suffix}")) && !m.body.contains("waiting for your answer")
        ).await?;
        let marker = t.work.join(format!("ws/ran-{suffix}"));
        wait_for("side effect and progress card to reach disk", 20, || {
            marker.exists() && std::fs::read_dir(t.work.join("home/projects")).into_iter().flatten().flatten()
                .flat_map(|e| std::fs::read_dir(e.path().join("cards")).into_iter().flatten().flatten())
                .any(|e| std::fs::read_to_string(e.path()).is_ok_and(|s| s.contains(card.id.as_str())))
        }).await?;
        if suffix == "restart" {
            t.stop_gateway();
        } else {
            let mut child = t.gateway.take().context("running gateway")?;
            child.kill()?;
            child.wait()?;
        }
        t.start_gateway()?;
        // The edit may arrive before the restart notice or after it.
        let previous = t.history.len();
        let until = Instant::now() + Duration::from_secs(75);
        loop {
            let seen = &t.history[previous..];
            let edited = seen.iter().any(|m| m.encrypted && m.replaces.as_ref() == Some(&card.id) && m.body.contains("Interrupted"));
            let resumed = seen.iter().any(|m| m.encrypted && m.body.contains("I was restarted in the middle"));
            if edited && resumed { break; }
            t.expect("card recovery and continuation notice", until.saturating_duration_since(Instant::now()).as_secs(),
                |m| m.body.contains("Interrupted") || m.body.contains("I was restarted in the middle")).await?;
        }
        send(room, "continue").await?;
        t.expect("manual continuation", 60, |m| m.encrypted && !m.edit && m.body.contains("CONTINUED")).await?;
        anyhow::ensure!(std::fs::read_to_string(marker)? == "x\n", "the interrupted command ran twice");
    }
    t.pass("graceful shutdown and a process crash recover the original card and preserve manual continuation");

    // Nobody is there: it goes on by itself, and nothing waits for an answer.
    t.stop_gateway();
    std::fs::write(t.work.join("home/config.toml"), "[sandbox]\noutside = true\n")?;
    t.mode = "";
    t.start_gateway()?;
    t.drain();
    send(room, "!mode").await?;
    t.expect("the mode", 60, |m| m.encrypted && m.body.contains("Mode: **AUTO**")).await?;
    send(room, "hold-alone").await?;
    let marker = t.work.join("ws/ran-alone");
    wait_for("the first step", 60, || marker.exists()).await?;
    let previous = t.history.len();
    let mut child = t.gateway.take().context("running gateway")?;
    child.kill()?;
    child.wait()?;
    t.start_gateway()?;
    let done = t.expect("the end of the task", 120, |m| m.encrypted && !m.edit && !m.notice && m.body.contains("CONTINUED")).await?;
    anyhow::ensure!(done.body.contains("I left this for you") && done.body.contains("ALONE-NO") && !done.body.contains("ALONE-YES"), "what's left: {}", done.body);
    let seen = &t.history[previous..];
    anyhow::ensure!(seen.iter().any(|m| m.encrypted && m.body.contains("I'm going on with it")), "it didn't say that it goes on");
    anyhow::ensure!(!seen.iter().any(|m| m.body.contains("Send **continue**") || m.body.contains("Run this")), "it asked");
    anyhow::ensure!(std::fs::read_to_string(marker)? == "x\n", "the interrupted command ran twice");
    let checks = std::fs::read_to_string(t.work.join("home/checks.log"))?;
    anyhow::ensure!(checks.contains("\"said\":\"yes\"") && checks.contains("\"said\":\"no\"") && checks.lines().count() == 2, "checks: {checks}");
    t.pass("in Auto mode, a task goes on after a crash, and the safety check answers instead of the user");

    // The check just said yes to this, because the owner had asked.
    let answer = terminal(t, "ws", &["tell", "--wait", "go on by yourself"], "")?;
    anyhow::ensure!(answer.contains("I left this for you") && answer.contains("echo ALONE-YES"), "{answer}");
    t.pass("a program's task isn't the owner's word");

    // Something is left on its list, so it's asked to go on, and reports again.
    let previous = t.history.len();
    send(room, "leave something on the list").await?;
    let report = |m: &Seen| !m.edit && !m.notice && m.body.contains("REPORT-");
    let last = t.expect("the last report", 60, report).await?;
    t.expect_none("another report", 8, report).await?;
    let reports = t.history[previous..].iter().filter(|m| report(m)).count();
    anyhow::ensure!(last.encrypted && last.body == "REPORT-TWO" && reports == 1, "{reports} reports, the last: {}", last.body);
    t.pass("a task that's asked to go on sends one report");

    let script = t.work.join("check.sh");
    std::fs::write(&script, "echo HOST-JOB-SAYS-HI\n")?;
    let says_hi = |m: &Seen| m.encrypted && m.body.contains("HOST-JOB-SAYS-HI");
    send(room, &format!("!jobs host every 6h /bin/sh {}", script.display())).await?;
    t.expect("the host job", 60, |m| m.encrypted && m.body.contains("#1")).await?;
    send(room, "!jobs run 1").await?;
    let here = room.room_id();
    t.expect("the job's message in the first room", 60, |m| says_hi(m) && m.room == here).await?;
    let second = alice.create_dm(&t.bot).await?;
    let there = second.room_id();
    t.expect("the greeting in the second room", 60, |m| m.room == there && m.body.contains("Hi, I'm")).await?;
    send(&second, "!jobs move all").await?;
    t.expect("the move", 60, |m| m.encrypted && m.room == there && m.body.contains("Moved here:")).await?;
    send(room, "!jobs run 1").await?;
    t.expect("that it replies elsewhere", 60, |m| m.room == here && m.body.contains("in the room it replies in")).await?;
    let hi = t.expect("the job's message", 60, says_hi).await?;
    anyhow::ensure!(hi.room == there, "the job still replies in the first room");
    send(room, "!jobs cancel 1").await?;
    t.expect("the cancellation", 60, |m| m.room == here && m.body.contains("Cancelled job #1")).await?;
    t.pass("a host job moves to another encrypted room of its owner, who manages it from both");
    Ok(())
}

async fn run_jobs(t: &mut Tester, room: &Room) -> Result<()> {
    println!("2. schedule a digest and deliver it encrypted");
    send(room, &format!("!jobs add {} +00:00 jobs-success", next_job_time())).await?;
    let confirmation = t.expect("job creation", 40, |m| m.body.contains("Scheduled job #1")).await?;
    anyhow::ensure!(confirmation.encrypted, "job confirmation was delivered without encryption");
    send(room, "!jobs").await?;
    t.expect("job in the list", 40, |m| m.encrypted && m.body.contains("jobs-success")).await?;
    let digest = t.expect("scheduled digest", 130, |m| m.body.contains("SCHEDULED-DIGEST-FIXTURE")).await?;
    anyhow::ensure!(digest.encrypted && digest.body.contains("https://example.test/jobs"), "scheduled digest lacked encryption or its source");
    t.pass("a scheduled run uses the approved research plugins and delivers an encrypted digest");

    println!("3. restart and cancel the schedule");
    t.stop_gateway();
    t.start_gateway()?;
    // A fresh job chat creates no saved conversation, so the gateway does not
    // send its usual restart announcement to this room.
    let log = t.work.join("gateway.log");
    wait_for("gateway reconnect", 45, || std::fs::read_to_string(&log).is_ok_and(|s| s.matches("connected to Matrix").count() >= 2)).await?;
    send(room, "!jobs").await?;
    t.expect("persisted job", 40, |m| m.encrypted && m.body.contains("jobs-success") && m.body.contains("Next scheduled") && m.body.contains("sent")).await?;
    send(room, "!jobs history 1").await?;
    t.expect("persisted job history", 40, |m| m.encrypted && m.body.contains("recent runs") && m.body.contains("UTC+00:00") && m.body.contains("sent")).await?;
    t.expect_none("replayed scheduled digest", 20, |m| m.body.contains("SCHEDULED-DIGEST-FIXTURE")).await?;
    send(room, "!jobs cancel 1").await?;
    t.expect("job cancellation", 40, |m| m.encrypted && m.body.contains("Cancelled job #1")).await?;
    t.pass("the schedule survives a restart without replay and can be cancelled from Matrix");

    println!("4. refuse delivery after a third user joins");
    let mallory = login(&t.hs, &t.work, "mallory", true).await?;
    send(room, &format!("!jobs add {} +00:00 jobs-private", next_job_time())).await?;
    t.expect("second job creation", 40, |m| m.encrypted && m.body.contains("Scheduled job #2")).await?;
    let held = t.work.join("digest-held");
    wait_for("research reaching its final reply", 130, || held.is_file()).await?;
    room.invite_user_by_id(mallory.user_id().context("mallory's id")?).await?;
    mallory.join_room_by_id(room.room_id()).await?;
    std::fs::write(t.work.join("deliver-digest"), b"")?;
    wait_for("connector refusing the digest", 45, || std::fs::read_to_string(&log)
        .is_ok_and(|s| s.contains("private_send failed: job room is no longer private"))).await?;
    t.expect_none("digest in a room with a stranger", 15, |m| m.body.contains("PRIVATE-DIGEST-FIXTURE")).await?;
    t.pass("the connector checks current membership and refuses the digest after the room changes");
    Ok(())
}

async fn run_reminder(t: &mut Tester, room: &Room) -> Result<()> {
    println!("2. ask for a reminder in plain words");
    send(room, "Hey, can you remind me to water the cactus in one minute?").await?;
    let asked = Instant::now();
    let reply = t.expect("the confirmation", 50, |m| m.encrypted && !m.notice && !m.edit && !m.body.contains("⏰ Reminder:")).await?;
    println!("      · {}", one_line(&reply.body));
    anyhow::ensure!(asked.elapsed() < Duration::from_secs(50), "the agent waited instead of setting a reminder");
    // Meanwhile it's free for something else.
    send(room, "Reply with exactly the word PONG and nothing else. Don't use any tools.").await?;
    t.expect("PONG", 40, |m| !m.notice && m.body.contains("PONG")).await?;
    let reminder = t.expect("the reminder", 100, |m| m.body.contains("Reminder:") && m.body.to_lowercase().contains("cactus")).await?;
    anyhow::ensure!(reminder.encrypted && !reminder.notice && asked.elapsed() > Duration::from_secs(50), "the reminder was early, silent or unencrypted");
    t.pass("the agent sets a reminder at once, stays free, and it comes when it's due");

    send(room, "Also remind me tomorrow at 9am to call the dentist, and every weekday at 7am to take my vitamins.").await?;
    let reply = t.expect("the confirmation", 90, |m| !m.notice && !m.edit).await?;
    println!("      · {}", one_line(&reply.body));
    send(room, "!reminders").await?;
    let list = t.expect("the list", 40, |m| m.encrypted && !m.thread && m.body.contains("r2 · ")).await?;
    anyhow::ensure!(list.body.contains("at 09:00") && list.body.contains("at 07:00, every weekday"), "unexpected reminders: {}", list.body);
    send(room, "Actually, forget about the dentist. And remind me in one minute to feed the cat.").await?;
    let reply = t.expect("the confirmation", 50, |m| !m.notice && !m.edit).await?;
    println!("      · {}", one_line(&reply.body));
    t.pass("several at once, repeating ones, and cancelling, all in plain words");

    println!("3. a restart doesn't lose it");
    t.stop_gateway();
    tokio::time::sleep(Duration::from_secs(60)).await;
    t.start_gateway()?;
    t.expect("the late reminder", 60, |m| m.body.contains("Reminder:") && m.body.to_lowercase().contains("cat")).await?;
    t.expect_none("the same reminder again", 15, |m| m.body.contains("Reminder:")).await?;
    send(room, "!jobs").await?;
    let list = t.expect("the list", 40, |m| !m.thread && m.body.contains("r3 · ")).await?;
    anyhow::ensure!(!list.body.contains("dentist") && !list.body.contains("feed the cat"), "unexpected reminders: {}", list.body);
    t.pass("one that was due during a restart comes late, once, and the others stay");
    Ok(())
}

async fn run_voice(t: &mut Tester, room: &Room) -> Result<()> {
    let clip = std::fs::read(t.work.join("speech.ogg"))?;
    let mime = "audio/ogg".parse()?;
    let info = |secs| BaseAudioInfo { duration: Some(Duration::from_secs(secs)), ..Default::default() };
    send(room, "Remember the voice trial fixture.").await?;
    t.expect("existing chat reply", 45, |m| m.encrypted && m.body.contains("VOICE-SETUP-FIXTURE")).await?;

    println!("2. transcribe an encrypted voice note into the existing chat");
    room.send_attachment("voice.ogg", &mime, clip.clone(),
        AttachmentConfig::new().info(AttachmentInfo::Voice(info(3)))).await?;
    t.expect("text reply to the transcribed speech", 120, |m| m.encrypted && !m.notice && m.body.contains("VOICE-REPLY-FIXTURE")).await?;
    let inbox = t.work.join("home/connectors/matrix/inbox");
    anyhow::ensure!(!inbox.read_dir()?.flatten().any(|e| e.file_name().to_string_lossy().starts_with("voice-")), "voice clip stayed in the inbox");
    anyhow::ensure!(!t.work.join("ws/.ezharness/scratch/inbox").exists(), "raw voice note reached the workspace");
    t.pass("local speech recognition feeds the existing conversation and removes the temporary audio");

    let is_voice = |m: &Seen| m.body.contains(" VOICE ") || m.body.contains(" AUDIO ");
    anyhow::ensure!(!t.history.iter().any(is_voice), "the typed message got a spoken answer");
    let spoken = t.expect("spoken answer", 60, is_voice).await?;
    let long: u32 = spoken.body.rsplit(", ").next().and_then(|s| s.strip_suffix(" ms")).and_then(|s| s.parse().ok()).unwrap_or(0);
    anyhow::ensure!(spoken.encrypted && spoken.body.starts_with("ENCRYPTED VOICE Voice message.ogg: Ogg,") && (800..10_000).contains(&long), "wrong spoken answer: {}", spoken.body);
    send(room, "Remember the voice trial fixture.").await?;
    t.expect("typed answer", 45, |m| m.body.contains("VOICE-SETUP-FIXTURE")).await?;
    t.expect_none("spoken answer to a typed message", 10, is_voice).await?;
    t.pass("a voice note also gets an encrypted spoken answer, and a typed message doesn't");

    send(room, "!voice on").await?;
    t.expect("voice on", 45, |m| m.encrypted && m.body.contains("Voice: **on**")).await?;
    send(room, "Remember the voice trial fixture.").await?;
    t.expect("typed answer", 45, |m| m.body.contains("VOICE-SETUP-FIXTURE")).await?;
    t.expect("spoken answer to a typed message", 60, |m| m.encrypted && m.body.starts_with("ENCRYPTED VOICE")).await?;
    send(room, "!voice off").await?;
    t.expect("voice off", 45, |m| m.body.contains("Voice: **off**")).await?;
    std::fs::write(t.work.join("voice-off"), b"")?;
    room.send_attachment("voice.ogg", &mime, clip.clone(),
        AttachmentConfig::new().info(AttachmentInfo::Voice(info(3)))).await?;
    t.expect("written answer", 120, |m| m.body.contains("VOICE-REPLY-FIXTURE")).await?;
    t.expect_none("spoken answer while it's off", 10, is_voice).await?;
    std::fs::remove_file(t.work.join("voice-off"))?;
    send(room, "!voice auto").await?;
    t.expect("voice auto", 45, |m| m.body.contains("Voice: **auto**")).await?;
    t.pass("!voice turns spoken answers on for typed messages, and off for voice notes");

    println!("3. voice limits and decode failures");
    room.send_attachment("long.ogg", &mime, clip.clone(),
        AttachmentConfig::new().info(AttachmentInfo::Voice(info(121)))).await?;
    t.expect("duration limit", 45, |m| m.encrypted && m.notice && m.body.contains("under 2 minutes")).await?;
    room.send_attachment("invalid.ogg", &mime, b"invalid audio fixture".to_vec(),
        AttachmentConfig::new().info(AttachmentInfo::Voice(info(1)))).await?;
    t.expect("transcription failure", 45, |m| m.encrypted && m.notice && m.body.contains("couldn't transcribe")).await?;
    t.pass("oversized and undecodable notes get a useful reply");

    println!("4. ordinary audio follows the attachment path");
    room.send_attachment("plain-audio.ogg", &mime, clip,
        AttachmentConfig::new().info(AttachmentInfo::Audio(info(3)))).await?;
    t.expect("ordinary audio attachment", 60, |m| m.encrypted && !m.notice && m.body.contains("ORDINARY-AUDIO-FIXTURE")).await?;
    t.pass("ordinary audio attachments keep their existing behavior");

    println!("5. a stranger joins before the spoken answer");
    std::fs::write(t.work.join("hold-voice"), b"")?;
    let mallory = login(&t.hs, &t.work, "mallory", true).await?;
    room.send_attachment("voice.ogg", &mime, std::fs::read(t.work.join("speech.ogg"))?,
        AttachmentConfig::new().info(AttachmentInfo::Voice(info(3)))).await?;
    let held = t.work.join("voice-held");
    wait_for("the model getting the transcript", 120, || held.is_file()).await?;
    room.invite_user_by_id(mallory.user_id().context("mallory's id")?).await?;
    mallory.join_room_by_id(room.room_id()).await?;
    std::fs::write(t.work.join("release-voice"), b"")?;
    let log = t.work.join("gateway.log");
    wait_for("connector refusing the spoken answer", 60, || std::fs::read_to_string(&log)
        .is_ok_and(|s| s.contains("private_voice failed: job room is no longer private"))).await?;
    t.expect_none("spoken answer in a room with a stranger", 10, is_voice).await?;
    let left = t.work.join("home/connectors/matrix").read_dir()?.flatten().any(|e| e.file_name().to_string_lossy().starts_with("outgoing-"));
    anyhow::ensure!(!left, "a spoken answer stayed on disk");
    t.pass("the connector refuses the spoken answer after the room changes");
    Ok(())
}

/// The bot's owner checks alice with emojis. The gateway must not run.
async fn verify(t: &Tester, alice: &Client) -> Result<()> {
    // Alice's app accepts the request and confirms the emojis; the CLI gets "y".
    alice.add_event_handler(|ev: OriginalSyncRoomMessageEvent, client: Client| async move {
        if matches!(ev.content.msgtype, MessageType::VerificationRequest(_))
            && let Some(request) = client.encryption().get_verification_request(&ev.sender, &ev.event_id).await
        {
            tokio::spawn(accept_verification(request));
        }
    });
    let cli = t.ezharness.with_file_name("ezharness-matrix");
    let home = t.work.join("home");
    let child = Command::new(cli)
        .args(["verify", "@alice:localhost"])
        .env("EZHARNESS_HOME", &home)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()?;
    let pid = child.id();
    let mut child = child;
    {
        use std::io::Write;
        child.stdin.take().context("stdin")?.write_all(b"y\n")?;
    }
    let out = match tokio::time::timeout(Duration::from_secs(120), tokio::task::spawn_blocking(move || child.wait_with_output())).await {
        Ok(r) => r??,
        Err(_) => {
            let _ = Command::new("kill").arg("-9").arg(pid.to_string()).status();
            bail!("ezharness-matrix verify timed out");
        }
    };
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    if !out.status.success() || !text.contains("Verified @alice:localhost") {
        bail!("verify failed: {}", text.trim());
    }
    Ok(())
}

/// What a person does in their app: accept, then confirm matching emojis.
async fn accept_verification(request: VerificationRequest) {
    if request.accept().await.is_err() {
        return;
    }
    let mut changes = request.changes();
    while let Some(state) = changes.next().await {
        match state {
            VerificationRequestState::Transitioned { verification: Verification::SasV1(sas) } => {
                if sas.accept().await.is_err() {
                    return;
                }
                let mut sas_changes = sas.changes();
                while let Some(s) = sas_changes.next().await {
                    match s {
                        SasState::KeysExchanged { .. } => {
                            let _ = sas.confirm().await;
                        }
                        SasState::Done { .. } | SasState::Cancelled(_) => return,
                        _ => {}
                    }
                }
                return;
            }
            VerificationRequestState::Done | VerificationRequestState::Cancelled(_) => return,
            _ => {}
        }
    }
}
