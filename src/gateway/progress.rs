//! Recover acknowledged progress cards without replaying a turn.
use crate::os::Real;
use super::{Gateway, Progress, Purpose, log, render};
use crate::paths::{Paths, write_atomic};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::{self, OpenOptions};
use std::io::Read;
use crate::os::{DirBuilderExt, OpenOptionsExt};
use std::path::PathBuf;

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Card {
    pub(super) account: String,
    pub(super) chat: String,
    pub(super) owner: Option<String>,
    pub(super) id: String,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
pub(super) enum Outcome {
    Working,
    Done,
    Stopped,
    Failed,
    Interrupted,
    /// A newer card took over below the user's message.
    Moved,
}

impl Outcome {
    pub(super) fn message(self) -> &'static str {
        match self {
            Self::Working | Self::Interrupted => {
                "🔁 **Interrupted.** Check the chat for a restart message."
            }
            Self::Done => "✅ **Done.** See the reply in this chat.",
            Self::Stopped => "⏹️ **Stopped.** Send a message when you're ready to continue.",
            Self::Failed => "⚠️ **Failed.** See the error in this chat.",
            Self::Moved => "⤵️ **Continued below.**",
        }
    }
}

fn digest(bytes: impl AsRef<[u8]>) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn folder(paths: &Paths) -> Option<PathBuf> {
    // Workspace files are writable by the agent. Card targets must be trusted.
    let home = paths.home.real().ok()?;
    if home.starts_with(&paths.root) {
        return None;
    }
    let dir = paths.state.join("cards");
    if fs::symlink_metadata(&dir).is_ok_and(|m| !m.is_dir()) {
        return None;
    }
    Some(dir)
}

fn path(paths: &Paths, card: &Card) -> Option<PathBuf> {
    let bytes = serde_json::to_vec(card).ok()?;
    Some(folder(paths)?.join(format!("{}.json", digest(bytes))))
}

fn save(paths: &Paths, card: &Card, outcome: Outcome) -> Option<PathBuf> {
    let file = path(paths, card)?;
    let bytes = serde_json::to_vec(&(card, outcome)).ok()?;
    let dir = file.parent()?;
    match fs::DirBuilder::new().mode(0o700).create(dir) {
        Ok(()) => {}
        Err(e)
            if e.kind() == std::io::ErrorKind::AlreadyExists
                && fs::symlink_metadata(dir).is_ok_and(|m| m.is_dir()) => {}
        Err(e) => {
            log(format!("could not open progress card directory: {e}"));
            return None;
        }
    }
    if let Err(e) = write_atomic(&file, &bytes) {
        log(format!("could not save progress card: {e}"));
        return None;
    }
    Some(file)
}

fn read(file: &std::path::Path) -> Option<(Card, Outcome)> {
    let f = OpenOptions::new()
        .read(true)
        .custom_flags(crate::os::O_NOFOLLOW | crate::os::O_NONBLOCK)
        .open(file)
        .ok()?;
    if !f.metadata().ok()?.is_file() {
        return None;
    }
    serde_json::from_reader(f.take(16 * 1024)).ok()
}

impl Gateway {
    fn can_edit_card(&self, card: &Card) -> bool {
        self.out.conn.ready
            && self.account == card.account
            && card.owner.as_ref().is_none_or(|owner| {
                self.native_matrix
                    && self.out.owner_only
                    && self.allow.contains(owner)
                    && super::memory::matrix_owner(&self.rt.paths, &self.account).as_ref()
                        == Some(owner)
            })
    }

    pub(super) fn remember_card(&self, card: &Card) {
        if self.native_matrix && !card.account.is_empty() {
            save(&self.rt.paths, card, Outcome::Working);
        }
    }

    pub(super) fn finish_card(&mut self, card: &Card, outcome: Outcome, text: String) {
        let file = (self.native_matrix && !card.account.is_empty())
            .then(|| save(&self.rt.paths, card, outcome))
            .flatten();
        if self.can_edit_card(card) {
            self.send_card_edit(card, text, file);
        }
    }

    fn send_card_edit(&mut self, card: &Card, text: String, file: Option<PathBuf>) {
        let req = self
            .out
            .edit_as(&card.chat, &card.id, text, card.owner.clone());
        if let Some(file) = file {
            self.out
                .waiting_for
                .insert(req, (card.chat.clone(), Purpose::CardEdit { file }));
        }
    }

    /// Replay only the final edit. The card text contains no conversation details.
    pub(super) fn recover_cards(&mut self) {
        if !self.native_matrix || self.account.is_empty() {
            return;
        }
        let Some(dir) = folder(&self.rt.paths) else {
            return;
        };
        for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
            let file = entry.path();
            let Some((card, outcome)) = read(&file) else {
                continue;
            };
            if path(&self.rt.paths, &card).as_ref() != Some(&file) || !self.can_edit_card(&card) {
                continue;
            }
            let current = self
                .chats
                .get(&card.chat)
                .and_then(|chat| chat.view.as_ref())
                .is_some_and(
                    |turn| matches!(&turn.progress, Progress::Sent(active) if active == &card),
                );
            let sending = self.out.waiting_for.values().any(|(_, purpose)|
                matches!(purpose, Purpose::CardEdit { file: pending } if pending == &file));
            if current || sending {
                continue;
            }
            self.out.typing(&card.chat, false);
            self.send_card_edit(
                &card,
                render::clip(outcome.message(), self.out.max_len),
                Some(file),
            );
        }
    }

    pub(super) fn progress_disconnected(&mut self) {
        self.out
            .waiting_for
            .retain(|_, (_, p)| !matches!(p, Purpose::Progress { .. } | Purpose::CardEdit { .. }));
        for v in self.chats.values_mut().filter_map(|c| c.view.as_mut()) {
            if matches!(v.progress, Progress::Sending(_)) {
                // The send may have succeeded. Avoid a duplicate card.
                v.progress = Progress::Failed;
            }
        }
    }
}
