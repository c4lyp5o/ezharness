//! `serve`: started by `ezharness gateway`. Bridges Matrix and the gateway's
//! line protocol (stdin: commands, stdout: events). Only allowed users, only
//! private rooms, only encrypted messages from devices their owner signed,
//! from an identity that matches its pin.
use crate::state::{self, Pins};
use anyhow::{Context, Result};
use matrix_sdk::attachment::{AttachmentConfig, AttachmentInfo, BaseAudioInfo};
use matrix_sdk::config::SyncSettings;
use matrix_sdk::deserialized_responses::{AlgorithmInfo, EncryptionInfo, VerificationLevel, VerificationState};
use matrix_sdk::event_handler::Ctx;
use matrix_sdk::media::MediaEventContent;
use matrix_sdk::ruma::api::client::membership::get_member_events;
use matrix_sdk::ruma::api::client::receipt::create_receipt::v3::ReceiptType;
use matrix_sdk::ruma::events::reaction::{OriginalSyncReactionEvent, ReactionEventContent};
use matrix_sdk::ruma::events::receipt::ReceiptThread;
use matrix_sdk::ruma::events::relation::{Annotation, Thread};
use matrix_sdk::ruma::events::room::member::{MembershipState, StrippedRoomMemberEvent};
use matrix_sdk::ruma::events::room::message::{MessageType, OriginalSyncRoomMessageEvent, Relation, ReplacementMetadata, RoomMessageEventContent};
use matrix_sdk::ruma::{EventId, MilliSecondsSinceUnixEpoch, OwnedEventId, OwnedRoomId, OwnedUserId, RoomId, UserId};
use matrix_sdk::{Client, LoopCtrl, Room, RoomMemberships, RoomState};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

/// Longest message text we ask the gateway for. Encrypted events must stay
/// under 64 KiB including the HTML version and base64, so keep a margin.
const MAX_LEN: usize = 6000;
/// Messages older than this when they arrive (e.g. sent while the gateway
/// was down) are not acted on: stale instructions are worse than none.
const MAX_AGE_SECS: u64 = 600;
const MAX_FILE: usize = 50 << 20;
const MAX_VOICE: usize = 8 << 20;
const VOICE_DURATION: Duration = Duration::from_secs(120);
static VOICE_NUMBER: AtomicU64 = AtomicU64::new(0);

/// Writes protocol lines to stdout.
#[derive(Clone)]
struct Wire(Arc<tokio::sync::Mutex<tokio::io::Stdout>>);

impl Wire {
    async fn send(&self, v: Value) {
        let mut line = v.to_string();
        line.push('\n');
        let mut out = self.0.lock().await;
        let _ = out.write_all(line.as_bytes()).await;
        let _ = out.flush().await;
    }
    async fn log(&self, level: &str, message: impl Into<String>) {
        self.send(json!({"type": "log", "level": level, "message": message.into()})).await;
    }
}

struct Shared {
    wire: Wire,
    me: OwnedUserId,
    allow: Vec<OwnedUserId>,
    voice: bool,
    dir: PathBuf,
    allow_unencrypted: bool,
    require_verified: bool,
    /// Let unencrypted reactions approve (Matrix apps don't encrypt them).
    trust_reactions: bool,
    pins: Mutex<Pins>,
    /// (room, reason) warnings already posted, so a problem is explained once.
    warned: Mutex<HashSet<(OwnedRoomId, String)>>,
    /// Events for the worker (see `Incoming`).
    incoming: tokio::sync::mpsc::UnboundedSender<Incoming>,
}

/// Event handlers run inside the sync loop and hold it up, so they only filter
/// cheaply and queue the event here. One worker then does the slow part (trust
/// checks, downloads) in order, so messages reach the gateway as sent.
enum Incoming {
    Message(Box<OriginalSyncRoomMessageEvent>, Room, Option<EncryptionInfo>),
    Reaction(OriginalSyncReactionEvent, Room, Option<EncryptionInfo>),
}

fn truthy(name: &str) -> bool {
    std::env::var(name).is_ok_and(|v| matches!(v.trim().to_lowercase().as_str(), "1" | "true" | "yes" | "on"))
}

pub async fn run(dir: &Path) -> Result<()> {
    let _lock = state::lock(dir)?;
    let saved = state::load(dir)?;
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    let hello: Value = serde_json::from_str(&lines.next_line().await?.context("the gateway closed the connection before saying hello")?).context("bad hello line")?;
    if hello["type"] != "hello" {
        anyhow::bail!("expected hello from the gateway, got {}", hello["type"]);
    }
    let allow: Vec<OwnedUserId> = hello["allow"].as_array().into_iter().flatten().filter_map(|v| v.as_str()).filter_map(|s| UserId::parse(s).ok()).collect();
    let name = hello["name"].as_str().unwrap_or("").trim().to_string();
    let wire = Wire(Arc::new(tokio::sync::Mutex::new(tokio::io::stdout())));
    if allow.is_empty() {
        anyhow::bail!("the gateway sent an empty allowlist; refusing to serve anyone");
    }
    let client = state::client(dir, &saved).await?;
    let me = client.user_id().context("no user id")?.to_owned();
    let (incoming, incoming_rx) = tokio::sync::mpsc::unbounded_channel();
    let shared = Arc::new(Shared {
        wire: wire.clone(),
        me: me.clone(),
        allow,
        voice: hello["voice"].as_bool().unwrap_or(false),
        dir: dir.to_path_buf(),
        allow_unencrypted: truthy("EZHARNESS_MATRIX_ALLOW_UNENCRYPTED"),
        require_verified: truthy("EZHARNESS_MATRIX_REQUIRE_VERIFIED"),
        trust_reactions: truthy("EZHARNESS_MATRIX_TRUST_REACTIONS"),
        pins: Mutex::new(state::load_pins(dir)?),
        warned: Mutex::new(HashSet::new()),
        incoming,
    });
    client.add_event_handler_context(shared.clone());
    client.add_event_handler(on_invite);
    client.add_event_handler(on_message);
    client.add_event_handler(on_reaction);
    if !name.is_empty() {
        let current = client.account().get_display_name().await.ok().flatten();
        if current.as_deref() != Some(name.as_str())
            && let Err(e) = client.account().set_display_name(Some(&name)).await
        {
            wire.log("warn", format!("could not set the display name: {e}")).await;
        }
    }
    let reaction_approvals = shared.trust_reactions || shared.allow_unencrypted;
    wire.send(json!({"type": "ready", "protocol": 1, "account": me.to_string(), "network": "Matrix", "max_len": MAX_LEN, "reaction_approvals": reaction_approvals, "threads": true, "files": true, "jobs": true, "voice": true, "owner_only": true})).await;
    if shared.allow_unencrypted {
        wire.log("warn", "EZHARNESS_MATRIX_ALLOW_UNENCRYPTED is on: messages in unencrypted rooms are accepted").await;
    }
    if shared.trust_reactions {
        wire.log("info", "EZHARNESS_MATRIX_TRUST_REACTIONS is on: ✅ approves, trusting your homeserver for who reacted").await;
    }

    let typing: Typing = Arc::new(Mutex::new(HashMap::new()));
    let worker = tokio::spawn(work(client.clone(), shared.clone(), incoming_rx));
    let mut commands = tokio::spawn(commands(client.clone(), lines, shared.clone(), typing.clone()));
    let mut sync = tokio::spawn(sync_forever(client.clone(), wire.clone()));
    let outcome = tokio::select! {
        r = &mut commands => r.context("command loop crashed").and_then(|r| r),
        r = &mut sync => r.context("sync loop crashed").and_then(|r| r),
    };
    // Stop cleanly: no sync may be halfway through writing the store when we exit.
    for task in [commands, sync] {
        if !task.is_finished() {
            task.abort();
            let _ = task.await;
        }
    }
    worker.abort();
    for (_, task) in typing.lock().unwrap_or_else(|p| p.into_inner()).drain() {
        task.abort();
    }
    outcome
}

/// Keep syncing; back off on errors; stop for good if the login is gone.
async fn sync_forever(client: Client, wire: Wire) -> Result<()> {
    let backoff = Arc::new(AtomicU64::new(1));
    let settings = SyncSettings::default().timeout(Duration::from_secs(30));
    client
        .sync_with_result_callback(settings, |res| {
            let wire = wire.clone();
            let backoff = backoff.clone();
            async move {
                match res {
                    Ok(_) => {
                        backoff.store(1, Ordering::Relaxed);
                        Ok(LoopCtrl::Continue)
                    }
                    Err(e) => {
                        let text = e.to_string();
                        if text.contains("M_UNKNOWN_TOKEN") {
                            wire.log("error", "the bot was logged out (its access token is gone): run `ezharness-matrix login` again").await;
                            return Err(e);
                        }
                        let secs = backoff.load(Ordering::Relaxed);
                        wire.log("warn", format!("sync failed ({text}); retrying in {secs}s")).await;
                        tokio::time::sleep(Duration::from_secs(secs)).await;
                        backoff.store((secs * 2).min(60), Ordering::Relaxed);
                        Ok(LoopCtrl::Continue)
                    }
                }
            }
        })
        .await
        .context("sync stopped")
}

type Typing = Arc<Mutex<HashMap<OwnedRoomId, tokio::task::JoinHandle<()>>>>;

/// Gateway → Matrix, in order (so edits follow their sends). Homeservers
/// rate-limit bots (Synapse's default allows one message per 5 s after a short
/// burst), so while one request waits, a backlog can build up: progress edits
/// and typing changes that a newer queued one replaces are skipped.
async fn commands(client: Client, mut lines: tokio::io::Lines<BufReader<tokio::io::Stdin>>, shared: Arc<Shared>, typing: Typing) -> Result<()> {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Value>();
    let wire = &shared.wire;
    let reader_wire = wire.clone();
    tokio::spawn(async move {
        while let Ok(Some(line)) = lines.next_line().await {
            match serde_json::from_str(&line) {
                Ok(v) => {
                    if tx.send(v).is_err() {
                        break;
                    }
                }
                Err(e) => reader_wire.log("warn", format!("unreadable command ({e})")).await,
            }
        }
    });
    let mut queue: VecDeque<Value> = VecDeque::new();
    loop {
        if queue.is_empty() {
            match rx.recv().await {
                Some(v) => queue.push_back(v),
                None => return Ok(()), // the gateway is gone
            }
        }
        while let Ok(v) = rx.try_recv() {
            queue.push_back(v);
        }
        let Some(v) = queue.pop_front() else { continue };
        if v["type"] == "shutdown" {
            return Ok(());
        }
        if superseded(&v, &queue) {
            continue;
        }
        if let Err(e) = command(&client, &v, &shared, &typing).await {
            wire.send(json!({"type": "error", "req": v["req"], "message": format!("{} failed: {e:#}", v["type"].as_str().unwrap_or("command"))})).await;
        }
    }
}

/// Is `v` an edit or typing change that a later queued command replaces?
fn superseded(v: &Value, later: &VecDeque<Value>) -> bool {
    let same = |w: &Value, keys: &[&str]| w["type"] == v["type"] && keys.iter().all(|k| w[*k] == v[*k]);
    match v["type"].as_str() {
        Some("edit") => later.iter().any(|w| same(w, &["chat", "id"])),
        Some("typing") => later.iter().any(|w| same(w, &["chat"])),
        _ => false,
    }
}

async fn command(client: &Client, v: &Value, shared: &Arc<Shared>, typing: &Typing) -> Result<()> {
    let wire = &shared.wire;
    let room_id = RoomId::parse(v["chat"].as_str().unwrap_or("")).context("bad chat id")?;
    let room = client.get_room(&room_id).context("I'm not in that room")?;
    let text = v["text"].as_str().unwrap_or("");
    let notice = v["notice"].as_bool().unwrap_or(false);
    let content = || if notice { RoomMessageEventContent::notice_markdown(text) } else { RoomMessageEventContent::text_markdown(text) };
    if matches!(v["type"].as_str(), Some("send" | "edit")) {
        check_owner_only(client, shared, &room, v).await?;
    }
    match v["type"].as_str().unwrap_or("") {
        "send" => {
            let mut msg = content();
            if let Some(root) = v["thread"].as_str() {
                let root = EventId::parse(root).context("bad thread id")?;
                msg.relates_to = Some(Relation::Thread(Thread::plain(root.clone(), root)));
            }
            let sent = room.send(msg).await?;
            wire.send(json!({"type": "sent", "req": v["req"], "id": sent.response.event_id.to_string()})).await;
        }
        "file" | "private_send" | "private_voice" => {
            // Membership checks and uploads shouldn't delay ordinary chat replies.
            let (client, shared, v) = (client.clone(), shared.clone(), v.clone());
            tokio::spawn(async move {
                let result = if v["type"] == "file" {
                    send_file(&client, &shared, &room, &v).await
                } else {
                    send_private(&client, &shared, &room, &v).await.with_context(|| format!("{} failed", v["type"].as_str().unwrap_or("")))
                };
                let answer = match result {
                    Ok(id) => json!({"type": "sent", "req": v["req"], "id": id.to_string()}),
                    Err(e) => json!({"type": "error", "req": v["req"], "message": format!("{e:#}")}),
                };
                shared.wire.send(answer).await;
            });
        }
        "edit" => {
            let target = EventId::parse(v["id"].as_str().unwrap_or("")).context("bad event id")?;
            let sent = room.send(content().make_replacement(ReplacementMetadata::new(target, None))).await?;
            wire.send(json!({"type": "sent", "req": v["req"], "id": sent.response.event_id.to_string()})).await;
        }
        "react" => {
            let target = EventId::parse(v["id"].as_str().unwrap_or("")).context("bad event id")?;
            let key = v["key"].as_str().unwrap_or("👍").to_string();
            let sent = room.send(ReactionEventContent::new(Annotation::new(target, key))).await?;
            wire.send(json!({"type": "sent", "req": v["req"], "id": sent.response.event_id.to_string()})).await;
        }
        "typing" => {
            let on = v["on"].as_bool().unwrap_or(false);
            let previous = typing.lock().unwrap_or_else(|p| p.into_inner()).remove(&room_id);
            if let Some(h) = previous {
                h.abort();
            }
            if on {
                // The SDK sends typing with a 4 s timeout; refresh it until told to stop.
                let r = room.clone();
                let task = tokio::spawn(async move {
                    loop {
                        let _ = r.typing_notice(true).await;
                        tokio::time::sleep(Duration::from_secs(3)).await;
                    }
                });
                typing.lock().unwrap_or_else(|p| p.into_inner()).insert(room_id, task);
            } else {
                room.typing_notice(false).await?;
            }
        }
        "read" => {
            let id = EventId::parse(v["id"].as_str().unwrap_or("")).context("bad event id")?;
            room.send_single_receipt(ReceiptType::Read, ReceiptThread::Unthreaded, id).await?;
        }
        _ => {}
    }
    Ok(())
}

/// Post a file the gateway put in our folder. Someone may have joined since the
/// task began, so this checks again who would get it.
/// What's only for the owner is only posted while they're alone with the bot.
async fn check_owner_only(client: &Client, shared: &Shared, room: &Room, v: &Value) -> Result<()> {
    let Some(owner) = v["owner"].as_str() else { return Ok(()) };
    let owner = UserId::parse(owner).context("bad owner")?;
    tokio::time::timeout(Duration::from_secs(30), check_job_room(client, shared, room, &owner)).await.context("private delivery timed out")?
}

async fn send_file(client: &Client, shared: &Shared, room: &Room, v: &Value) -> Result<OwnedEventId> {
    check_owner_only(client, shared, room, v).await?;
    if !private_room(shared, room).await {
        anyhow::bail!("there are people in this room who aren't on the allowlist");
    }
    if !shared.allow_unencrypted && !room.latest_encryption_state().await?.is_encrypted() {
        anyhow::bail!("this room isn't end-to-end encrypted");
    }
    let data = std::fs::read(v["path"].as_str().unwrap_or("")).context("could not read the copy")?;
    let mime = v["mime"].as_str().unwrap_or("").parse().or_else(|_| "application/octet-stream".parse())?;
    let sent = room.send_attachment(v["name"].as_str().unwrap_or("file"), &mime, data, AttachmentConfig::new()).await?;
    Ok(sent.event_id)
}

fn is_allowed(shared: &Shared, user: &UserId) -> bool {
    shared.allow.iter().any(|a| a == user)
}

fn too_old(ts: MilliSecondsSinceUnixEpoch) -> bool {
    let sent = u64::from(ts.0) / 1000;
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    now.saturating_sub(sent) > MAX_AGE_SECS
}

/// Post a short explanation in the room, once per reason.
async fn warn_once(shared: &Shared, room: &Room, reason: String) {
    let first = shared.warned.lock().unwrap_or_else(|p| p.into_inner()).insert((room.room_id().to_owned(), reason.clone()));
    shared.wire.log("warn", format!("{}: {reason}", room.room_id())).await;
    if first {
        let room = room.clone();
        tokio::spawn(async move {
            let _ = room.send(RoomMessageEventContent::notice_markdown(format!("⚠️ I can't act on that: {reason}."))).await;
        });
    }
}

/// Say what went wrong with a message, each time it does.
async fn tell(shared: &Shared, room: &Room, what: String) {
    shared.wire.log("warn", format!("{}: {what}", room.room_id())).await;
    let room = room.clone();
    tokio::spawn(async move {
        let _ = room.send(RoomMessageEventContent::notice_plain(format!("⚠️ {what}."))).await;
    });
}

/// Is the room safe to talk in: only allowed users and the bot?
async fn private_room(shared: &Shared, room: &Room) -> bool {
    match room.members(RoomMemberships::JOIN | RoomMemberships::INVITE).await {
        Ok(members) => members.iter().all(|m| m.user_id() == shared.me || is_allowed(shared, m.user_id())),
        Err(_) => false,
    }
}

async fn check_job_room(client: &Client, shared: &Shared, room: &Room, owner: &UserId) -> Result<()> {
    anyhow::ensure!(is_allowed(shared, owner) && owner != shared.me, "job owner is no longer allowed");
    anyhow::ensure!(room.state() == RoomState::Joined && room.latest_encryption_state().await?.is_encrypted(), "job room is not joined and encrypted");
    let key = crate::setup::master_key(client, owner).await?;
    anyhow::ensure!(shared.pins.lock().unwrap_or_else(|p| p.into_inner()).get(owner.as_str()) == Some(&key), "job owner's pinned identity could not be confirmed");
    let members = client.send(get_member_events::v3::Request::new(room.room_id().to_owned())).await?;
    let members = members.chunk.into_iter().map(|raw| raw.deserialize()).collect::<Result<Vec<_>, _>>()?;
    check_job_members(&shared.me, owner, members.iter().map(|m| (m.state_key().as_ref(), m.membership())))
}

async fn send_private(client: &Client, shared: &Shared, room: &Room, v: &Value) -> Result<OwnedEventId> {
    let owner = UserId::parse(v["owner"].as_str().unwrap_or("")).context("bad job owner")?;
    tokio::time::timeout(Duration::from_secs(30), async {
        check_job_room(client, shared, room, &owner).await?;
        if v["type"] == "private_voice" {
            let data = std::fs::read(v["path"].as_str().unwrap_or("")).context("could not read the copy")?;
            let info = BaseAudioInfo { duration: v["duration"].as_u64().map(Duration::from_millis), size: u32::try_from(data.len()).ok().map(Into::into), waveform: Some(vec![]) };
            let config = AttachmentConfig::new().info(AttachmentInfo::Voice(info));
            return Ok(room.send_attachment("Voice message.ogg", &"audio/ogg".parse()?, data, config).await?.event_id);
        }
        let message = RoomMessageEventContent::text_markdown(v["text"].as_str().unwrap_or(""));
        Ok(room.send(message).await?.response.event_id)
    }).await.context("private delivery timed out")?
}

fn check_job_members<'a>(bot: &UserId, owner: &UserId, members: impl IntoIterator<Item = (&'a UserId, &'a MembershipState)>) -> Result<()> {
    let (mut bot_joined, mut owner_joined) = (false, false);
    for (user, membership) in members {
        match membership {
            MembershipState::Join if user == bot => bot_joined = true,
            MembershipState::Join if user == owner => owner_joined = true,
            MembershipState::Join | MembershipState::Invite | MembershipState::Knock => anyhow::bail!("job room is no longer private"),
            _ => {}
        }
    }
    anyhow::ensure!(bot_joined && owner_joined, "job owner and bot must both be joined");
    Ok(())
}

/// Did this event really come from the allowed user, from a device they
/// signed, with the identity we pinned? Returns the reason when not.
async fn check_sender(shared: &Shared, client: &Client, room: &Room, sender: &UserId, info: Option<&EncryptionInfo>) -> Result<(), String> {
    let Some(info) = info else {
        if shared.allow_unencrypted {
            return Ok(());
        }
        return Err(if room.encryption_state().is_encrypted() {
            "that message wasn't encrypted".into()
        } else {
            "this room isn't end-to-end encrypted. Start an encrypted direct message with me instead".into()
        });
    };
    match &info.verification_state {
        VerificationState::Verified => {}
        VerificationState::Unverified(VerificationLevel::UnverifiedIdentity) if !shared.require_verified => {}
        VerificationState::Unverified(VerificationLevel::UnverifiedIdentity) => {
            return Err("we haven't verified each other yet. Run `ezharness-matrix verify` where I run".into());
        }
        VerificationState::Unverified(VerificationLevel::VerificationViolation) => {
            return Err("your encryption identity changed since you verified me. If you reset it yourself, run `ezharness-matrix verify` again where I run".into());
        }
        VerificationState::Unverified(VerificationLevel::UnsignedDevice) => {
            return Err("it came from a session you haven't verified. Verify it from another session of yours, or set up encryption (secure backup) in your Matrix app if you never did".into());
        }
        VerificationState::Unverified(other) => return Err(format!("I can't confirm it came from you ({other})")),
    }
    let key = match known_master_key(client, sender).await {
        Ok(k) => k,
        Err(e) => return Err(format!("I can't look up your encryption identity ({e})")),
    };
    let mut pins = shared.pins.lock().unwrap_or_else(|p| p.into_inner());
    match pins.get(sender.as_str()) {
        Some(pinned) if *pinned != key => Err("your encryption identity changed since we first talked. If you reset it yourself, run `ezharness-matrix trust` where I run".into()),
        Some(_) => Ok(()),
        None => {
            pins.insert(sender.to_string(), key);
            let _ = state::save_pins(&shared.dir, &pins);
            Ok(())
        }
    }
}

async fn on_invite(ev: StrippedRoomMemberEvent, room: Room, shared: Ctx<Arc<Shared>>) {
    if ev.state_key != shared.me || ev.content.membership != MembershipState::Invite {
        return;
    }
    if !is_allowed(&shared, &ev.sender) {
        shared.wire.log("info", format!("declined an invite from {} (not allowed)", ev.sender)).await;
        tokio::spawn(async move {
            let _ = room.leave().await;
        });
        return;
    }
    let shared = shared.0.clone();
    tokio::spawn(async move {
        // Joining right after an invite can race the server; retry a few times.
        for delay in [0u64, 2, 5, 15, 30] {
            tokio::time::sleep(Duration::from_secs(delay)).await;
            match room.join().await {
                Ok(()) => {
                    shared.wire.send(json!({"type": "joined", "chat": room.room_id().to_string(), "by": ev.sender.to_string()})).await;
                    return;
                }
                Err(e) => shared.wire.log("warn", format!("joining {} failed: {e}", room.room_id())).await,
            }
        }
    });
}

async fn on_message(ev: OriginalSyncRoomMessageEvent, room: Room, info: Option<EncryptionInfo>, shared: Ctx<Arc<Shared>>) {
    if ev.sender == shared.me || room.state() != RoomState::Joined || !is_allowed(&shared, &ev.sender) {
        return;
    }
    if too_old(ev.origin_server_ts) {
        shared.wire.log("info", format!("skipped a message from {} sent while I was offline", ev.sender)).await;
        return;
    }
    if matches!(ev.content.relates_to, Some(Relation::Replacement(_))) {
        return; // edits of earlier messages
    }
    let _ = shared.incoming.send(Incoming::Message(Box::new(ev), room, info));
}

async fn on_reaction(ev: OriginalSyncReactionEvent, room: Room, info: Option<EncryptionInfo>, shared: Ctx<Arc<Shared>>) {
    if ev.sender == shared.me || room.state() != RoomState::Joined || !is_allowed(&shared, &ev.sender) || too_old(ev.origin_server_ts) {
        return;
    }
    let _ = shared.incoming.send(Incoming::Reaction(ev, room, info));
}

async fn work(client: Client, shared: Arc<Shared>, mut rx: tokio::sync::mpsc::UnboundedReceiver<Incoming>) {
    while let Some(item) = rx.recv().await {
        match item {
            Incoming::Message(ev, room, info) => message(&client, &shared, *ev, room, info).await,
            Incoming::Reaction(ev, room, info) => reaction(&client, &shared, ev, room, info).await,
        }
    }
}

async fn message(client: &Client, shared: &Shared, ev: OriginalSyncRoomMessageEvent, room: Room, info: Option<EncryptionInfo>) {
    if let Err(reason) = check_sender(shared, client, &room, &ev.sender, info.as_ref()).await {
        warn_once(shared, &room, reason).await;
        return;
    }
    if !private_room(shared, &room).await {
        warn_once(shared, &room, "there are people in this room who aren't on my allowlist, so I stay quiet here. Talk to me in a direct message".into()).await;
        return;
    }
    let is_reply = matches!(ev.content.relates_to, Some(Relation::Reply { .. }));
    let voice = shared.voice && matches!(&ev.content.msgtype, MessageType::Audio(c) if c.voice.is_some());
    let voice_private = voice && info.is_some() && direct_room(shared, &room, &ev.sender).await;
    let (text, files) = match &ev.content.msgtype {
        MessageType::Text(t) => (strip_reply_fallback(&t.body, is_reply), vec![]),
        MessageType::Emote(t) => (format!("* {}", t.body), vec![]),
        MessageType::File(c) => media(client, shared, &room, c, &c.body, c.filename.as_deref(), c.info.as_ref().and_then(|i| i.mimetype.clone())).await,
        MessageType::Image(c) => media(client, shared, &room, c, &c.body, c.filename.as_deref(), c.info.as_ref().and_then(|i| i.mimetype.clone())).await,
        MessageType::Audio(c) if voice => {
            let files = if voice_private { voice_file(client, shared, c).await.into_iter().collect() } else { vec![] };
            (String::new(), files)
        }
        MessageType::Audio(c) => media(client, shared, &room, c, &c.body, c.filename.as_deref(), c.info.as_ref().and_then(|i| i.mimetype.clone())).await,
        MessageType::Video(c) => media(client, shared, &room, c, &c.body, c.filename.as_deref(), c.info.as_ref().and_then(|i| i.mimetype.clone())).await,
        _ => return, // notices (other bots), locations, …
    };
    if !voice && text.trim().is_empty() && files.is_empty() {
        return;
    }
    // Jobs, reminders and voice replies need this.
    let private = if voice { voice_private } else { info.is_some() && direct_room(shared, &room, &ev.sender).await };
    let verified_dm = match &info {
        Some(info) => private && verified(client, &ev.sender, info).await,
        None => false,
    };
    shared
        .wire
        .send(json!({"type": "message", "chat": room.room_id().to_string(), "from": ev.sender.to_string(), "id": ev.event_id.to_string(), "text": text, "files": files, "private": private, "voice": voice, "verified_dm": verified_dm}))
        .await;
}

/// Is it from a device of someone we verified? (After `check_sender`.) The
/// message only says how that was when its session began, and a session that
/// began before we verified them can go on for a week. So if it says no, go by
/// what we know now about the device whose key it is.
async fn verified(client: &Client, sender: &UserId, info: &EncryptionInfo) -> bool {
    match info.verification_state {
        VerificationState::Verified => return true,
        VerificationState::Unverified(VerificationLevel::UnverifiedIdentity) if info.forwarder.is_none() => {}
        VerificationState::Unverified(_) => return false,
    }
    let (Some(id), AlgorithmInfo::MegolmV1AesSha2 { curve25519_key, .. }) = (&info.sender_device, &info.algorithm_info) else { return false };
    let Ok(Some(device)) = client.encryption().get_device(sender, id).await else { return false };
    device.is_verified_with_cross_signing() && device.curve25519_key().is_some_and(|key| key.to_base64() == *curve25519_key)
}

async fn direct_room(shared: &Shared, room: &Room, peer: &UserId) -> bool {
    room.members(RoomMemberships::JOIN | RoomMemberships::INVITE).await.is_ok_and(|members| {
        members.len() == 2 && members.iter().all(|m| (m.user_id() == peer || m.user_id() == shared.me) && m.membership() == &MembershipState::Join)
    })
}

async fn reaction(client: &Client, shared: &Shared, ev: OriginalSyncReactionEvent, room: Room, info: Option<EncryptionInfo>) {
    if !private_room(shared, &room).await {
        return;
    }
    // Element, Element X and other apps send reactions unencrypted, so most can't
    // be traced to a signed device. Those can still decline an approval, but only
    // an authenticated one (or an operator who trusts the homeserver) approves.
    let trusted = (info.is_none() && shared.trust_reactions) || check_sender(shared, client, &room, &ev.sender, info.as_ref()).await.is_ok();
    let a = &ev.content.relates_to;
    shared
        .wire
        .send(json!({"type": "reaction", "chat": room.room_id().to_string(), "from": ev.sender.to_string(), "id": a.event_id.to_string(), "key": a.key, "trusted": trusted}))
        .await;
}

/// The user's cross-signing master key: from our store, which sync keeps
/// current for people we share encrypted rooms with, else from the server.
async fn known_master_key(client: &Client, user: &UserId) -> Result<String> {
    if let Ok(Some(identity)) = client.encryption().get_user_identity(user).await
        && let Some(key) = identity.master_key().get_first_key()
    {
        return Ok(key.to_base64());
    }
    crate::setup::master_key(client, user).await
}

async fn voice_file(
    client: &Client,
    shared: &Shared,
    audio: &matrix_sdk::ruma::events::room::message::AudioMessageEventContent,
) -> Option<Value> {
    use matrix_sdk::ruma::events::room::MediaSource;
    if !matches!(audio.source, MediaSource::Encrypted(_))
        || audio.info.as_ref().is_some_and(|i| {
            i.duration.is_some_and(|d| d > VOICE_DURATION)
                || i.size.is_some_and(|s| u64::from(s) > MAX_VOICE as u64)
        })
    {
        return None;
    }
    let bytes = tokio::time::timeout(Duration::from_secs(20), client.media().get_file(audio, false))
        .await.ok()?.ok()??;
    if bytes.is_empty() || bytes.len() > MAX_VOICE {
        return None;
    }
    let inbox = shared.dir.join("inbox");
    std::fs::create_dir_all(&inbox).ok()?;
    let sequence = VOICE_NUMBER.fetch_add(1, Ordering::Relaxed);
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()?.as_nanos();
    let path = inbox.join(format!("voice-{stamp}-{sequence}"));
    state::write_private(&path, &bytes).ok()?;
    Some(json!({"path": path.display().to_string(), "name": "voice-note", "mime": audio.info.as_ref().and_then(|i| i.mimetype.as_deref()).unwrap_or_default()}))
}

/// Download an attachment into our inbox; returns (caption, [file]).
async fn media(client: &Client, shared: &Shared, room: &Room, content: &impl MediaEventContent, body: &str, filename: Option<&str>, mime: Option<String>) -> (String, Vec<Value>) {
    // With a separate filename, the body is a caption.
    let caption = match filename {
        Some(f) if f != body => body.to_string(),
        _ => String::new(),
    };
    let name = filename.unwrap_or(body);
    let bytes = match client.media().get_file(content, false).await {
        Ok(Some(b)) if b.len() <= MAX_FILE => b,
        Ok(Some(_)) => {
            tell(shared, room, format!("I didn't take {name}: it's larger than {} MB", MAX_FILE >> 20)).await;
            return (caption, vec![]);
        }
        Ok(None) => {
            tell(shared, room, format!("I couldn't download {name}. Send it again")).await;
            return (caption, vec![]);
        }
        Err(e) => {
            shared.wire.log("warn", format!("could not download {name}: {e}")).await;
            tell(shared, room, format!("I couldn't download {name}. Send it again")).await;
            return (caption, vec![]);
        }
    };
    let dir = shared.dir.join("inbox");
    let _ = std::fs::create_dir_all(&dir);
    let safe: String = Path::new(name).file_name().and_then(|n| n.to_str()).unwrap_or("file").chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') { c } else { '_' }).take(100).collect();
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0);
    let path = dir.join(format!("{stamp}-{}", safe.trim_start_matches('.')));
    if let Err(e) = state::write_private(&path, &bytes) {
        shared.wire.log("warn", format!("could not save {name}: {e}")).await;
        tell(shared, room, format!("I couldn't save {name}")).await;
        return (caption, vec![]);
    }
    (caption, vec![json!({"path": path.display().to_string(), "name": name, "mime": mime.unwrap_or_default()})])
}

/// Older clients quote the replied-to message at the top of a reply.
fn strip_reply_fallback(body: &str, is_reply: bool) -> String {
    if is_reply && body.starts_with("> ")
        && let Some(i) = body.find("\n\n")
    {
        return body[i + 2..].to_string();
    }
    body.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn job_delivery_requires_the_bot_and_owner_alone() {
        let bot = UserId::parse("@bot:test").unwrap();
        let owner = UserId::parse("@owner:test").unwrap();
        let other = UserId::parse("@other:test").unwrap();
        let expected = [(bot.as_ref(), &MembershipState::Join), (owner.as_ref(), &MembershipState::Join)];
        assert!(check_job_members(&bot, &owner, expected).is_ok());
        for membership in [MembershipState::Join, MembershipState::Invite, MembershipState::Knock] {
            assert!(check_job_members(&bot, &owner, expected.into_iter().chain([(other.as_ref(), &membership)])).is_err());
        }
        assert!(check_job_members(&bot, &owner, [(bot.as_ref(), &MembershipState::Join); 2]).is_err());
        assert!(check_job_members(&bot, &owner, [(bot.as_ref(), &MembershipState::Join), (owner.as_ref(), &MembershipState::Leave)]).is_err());
    }

    #[test]
    fn reply_fallbacks_are_removed() {
        assert_eq!(strip_reply_fallback("> <@a:x> earlier\n> more\n\nmy answer", true), "my answer");
        assert_eq!(strip_reply_fallback("> a quote I wrote", false), "> a quote I wrote");
        assert_eq!(strip_reply_fallback("plain", true), "plain");
    }

    #[test]
    fn old_messages_are_stale() {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64;
        let ts = |ms: u64| MilliSecondsSinceUnixEpoch(matrix_sdk::ruma::UInt::new(ms).unwrap());
        assert!(!too_old(ts(now - 5_000)));
        assert!(too_old(ts(now - (MAX_AGE_SECS + 5) * 1000)));
    }
}
