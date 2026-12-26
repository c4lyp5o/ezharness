//! The connector protocol: one JSON object per line over the connector's
//! stdin (gateway → connector) and stdout (connector → gateway).
//! Documented for third-party connectors in docs/connectors.md.
use serde::{Deserialize, Serialize};

pub const PROTOCOL: u32 = 1;

/// Gateway → connector.
#[derive(Serialize, Debug, Clone, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Out {
    /// First line after start: who may talk to the agent, and its name.
    Hello {
        protocol: u32,
        allow: Vec<String>,
        name: String,
        /// Distinguish voice notes from ordinary audio attachments.
        #[serde(skip_serializing_if = "std::ops::Not::not")]
        voice: bool,
    },
    /// Post a Markdown message. Answered with `sent` (or `error`).
    Send {
        req: u64,
        chat: String,
        text: String,
        #[serde(skip_serializing_if = "std::ops::Not::not")]
        notice: bool,
        /// Post it in the thread under this message (only when `ready.threads`).
        #[serde(skip_serializing_if = "Option::is_none")]
        thread: Option<String>,
        /// Only while they're alone with the bot in an encrypted room, as for
        /// `PrivateSend` (only when `ready.owner_only`).
        #[serde(skip_serializing_if = "Option::is_none")]
        owner: Option<String>,
    },
    /// Post only in an encrypted room that currently holds the bot and owner.
    PrivateSend { req: u64, chat: String, owner: String, text: String },
    /// Replace the text of a message the connector sent earlier.
    Edit {
        req: u64,
        chat: String,
        id: String,
        text: String,
        #[serde(skip_serializing_if = "std::ops::Not::not")]
        notice: bool,
        /// As for `Send`.
        #[serde(skip_serializing_if = "Option::is_none")]
        owner: Option<String>,
    },
    /// Post a file (only when `ready.files`). `path` is in the connector's own
    /// folder, until it answers with `sent` or `error`.
    File {
        req: u64,
        chat: String,
        path: String,
        name: String,
        mime: String,
        /// As for `Send`.
        #[serde(skip_serializing_if = "Option::is_none")]
        owner: Option<String>,
    },
    /// Post a voice note (only when `ready.voice`), under the conditions of
    /// `PrivateSend`. `path` is Ogg Opus, as for `File`; `duration` is in ms.
    PrivateVoice { req: u64, chat: String, owner: String, path: String, duration: u64 },
    /// Add a reaction to a message.
    React { req: u64, chat: String, id: String, key: String },
    /// Show (or stop showing) that the agent is typing. The connector keeps it alive.
    Typing { chat: String, on: bool },
    /// Mark a message as read.
    Read { chat: String, id: String },
    Shutdown,
}

/// Connector → gateway.
#[derive(Deserialize, Debug, Clone, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum In {
    Ready {
        #[serde(default)]
        protocol: u32,
        /// The bot's own account, for the log.
        #[serde(default)]
        account: String,
        /// Display name of the network ("Matrix"), used in the agent's prompt.
        #[serde(default)]
        network: String,
        /// Longest message text the network accepts, in characters.
        #[serde(default)]
        max_len: Option<usize>,
        /// Whether reactions it forwards are normally `trusted`, so tapping ✅
        /// can approve (the gateway then pre-reacts ✅ and ❌ on approvals).
        #[serde(default)]
        reaction_approvals: bool,
        /// Whether `send` can post in a thread under another message.
        #[serde(default)]
        threads: bool,
        /// Whether it can post files.
        #[serde(default)]
        files: bool,
        #[serde(default)]
        jobs: bool,
        /// Whether it can post voice notes.
        #[serde(default)]
        voice: bool,
        /// Whether `send`, `edit` and `file` go by their `owner`.
        #[serde(default)]
        owner_only: bool,
    },
    Message {
        chat: String,
        from: String,
        id: String,
        #[serde(default)]
        text: String,
        #[serde(default)]
        files: Vec<File>,
        /// This jobs command or voice note was authenticated in an encrypted room with one peer.
        #[serde(default)]
        private: bool,
        /// This attachment was marked as a voice note by the sender's app.
        #[serde(default)]
        voice: bool,
        #[serde(default)]
        verified_dm: bool,
    },
    Reaction {
        chat: String,
        from: String,
        id: String,
        key: String,
        /// The connector could authenticate this reaction as strongly as a
        /// message. Untrusted reactions can decline an approval, not grant it.
        #[serde(default)]
        trusted: bool,
    },
    /// The connector joined a chat at an allowed user's invitation.
    Joined {
        chat: String,
        #[serde(default)]
        by: String,
    },
    Sent {
        req: u64,
        #[serde(default)]
        id: String,
    },
    Error {
        #[serde(default)]
        req: Option<u64>,
        message: String,
    },
    Log {
        #[serde(default)]
        level: String,
        message: String,
    },
    #[serde(other)]
    Unknown,
}

/// A file the user sent, already downloaded by the connector into its inbox folder.
#[derive(Deserialize, Debug, Clone, PartialEq)]
pub struct File {
    pub path: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub mime: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_the_wire_format() {
        let out = serde_json::to_string(&Out::Send { req: 7, chat: "!r:x".into(), text: "hi".into(), notice: false, thread: None, owner: None }).unwrap();
        assert_eq!(out, r#"{"type":"send","req":7,"chat":"!r:x","text":"hi"}"#);
        assert_eq!(serde_json::to_string(&Out::Shutdown).unwrap(), r#"{"type":"shutdown"}"#);
        let m: In = serde_json::from_str(r#"{"type":"message","chat":"!r:x","from":"@a:x","id":"$1","text":"yo","extra":1}"#).unwrap();
        assert_eq!(m, In::Message { chat: "!r:x".into(), from: "@a:x".into(), id: "$1".into(), text: "yo".into(), files: vec![], private: false, voice: false, verified_dm: false });
        let u: In = serde_json::from_str(r#"{"type":"something_new","x":1}"#).unwrap();
        assert_eq!(u, In::Unknown, "newer connectors may send types we don't know");
        let r: In = serde_json::from_str(r#"{"type":"ready"}"#).unwrap();
        assert!(matches!(r, In::Ready { max_len: None, reaction_approvals: false, threads: false, files: false, jobs: false, voice: false, .. }));
        let t = serde_json::to_string(&Out::Send { req: 1, chat: "!r:x".into(), text: "s".into(), notice: true, thread: Some("$root".into()), owner: None }).unwrap();
        assert_eq!(t, r#"{"type":"send","req":1,"chat":"!r:x","text":"s","notice":true,"thread":"$root"}"#);
        let f = serde_json::to_string(&Out::File { req: 2, chat: "!r:x".into(), path: "/s/outgoing-2".into(), name: "a.txt".into(), mime: "text/plain".into(), owner: None }).unwrap();
        assert_eq!(f, r#"{"type":"file","req":2,"chat":"!r:x","path":"/s/outgoing-2","name":"a.txt","mime":"text/plain"}"#);
        let r: In = serde_json::from_str(r#"{"type":"reaction","chat":"!r:x","from":"@a:x","id":"$1","key":"✅"}"#).unwrap();
        assert!(matches!(r, In::Reaction { trusted: false, .. }), "reactions are untrusted unless the connector says so");
    }
}
