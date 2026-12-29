//! What a co-editing room is told in words.
//!
//! Everybody in a room reads these, a guest of a shared draft too, so none
//! of them may name anything of the server itself: no folder, no SQL and no
//! list of domains. [`RoomText`] can only be made here, and the room keeps
//! and sends nothing else as a `detail`: a new message needs a function in
//! this file, and an [`EngineError`] has one way into a room,
//! [`RoomText::refusal`].
//!
//! That way does not make every text safe. A fault gets a fixed sentence, but
//! a refusal a person can act on keeps the engine's words, and only the
//! domain's own folder is cut out of them. So a refusal must not be built
//! with another path of the server or a library's error in the first place:
//! that belongs in the log. The one exception is a page whose frontmatter
//! does not parse, where the YAML reader's words speak about the text the
//! person typed.

use std::io::ErrorKind;
use std::path::{MAIN_SEPARATOR, Path};

use crate::engine::{Engine, EngineError};

/// A sentence for the people in a room. See the module docs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct RoomText(String);

impl RoomText {
    /// The words, for the frame that carries them.
    pub(super) fn into_string(self) -> String {
        self.0
    }

    /// The words, for the log.
    pub(super) fn as_str(&self) -> &str {
        &self.0
    }

    /// The document is not there to save. `name` is what the room calls it.
    pub(super) fn gone(name: &str) -> RoomText {
        RoomText(format!(
            "'{name}' is not there any more: it was deleted or moved outside this session."
        ))
    }

    /// The document changed under a room with unsaved text.
    pub(super) fn changed_while_typing(name: &str) -> RoomText {
        RoomText(format!(
            "'{name}' was changed outside this session while you were typing"
        ))
    }

    /// The document changed under a room with nothing unsaved.
    pub(super) fn changed_while_idle(name: &str) -> RoomText {
        RoomText(format!(
            "'{name}' changed on disk while this session was idle"
        ))
    }

    /// An agent changed the document while the room was open.
    pub(super) fn changed_by_agent(name: &str) -> RoomText {
        RoomText(format!(
            "'{name}' was changed by an agent while this room was open"
        ))
    }

    /// A restore met another text at `path`, the path inside the domain.
    pub(super) fn there_again(path: &str) -> RoomText {
        RoomText(format!(
            "'{path}' is on disk again with somebody else's text, so restoring \
             would overwrite it; pick again with their version in view"
        ))
    }

    /// Somebody who typed may not change the policy `key`. `err` is why;
    /// `held_back` says that somebody else who typed may.
    ///
    /// A person who lost the domain is refused as if it did not exist, with
    /// the domains they still see. The others in the room read the rule
    /// instead, which holds for that person too.
    pub(super) fn policy_refusal(
        domain: &str,
        key: &str,
        err: &EngineError,
        root: Option<&Path>,
        held_back: bool,
    ) -> RoomText {
        let text = match err {
            EngineError::UnknownDomain { .. } => {
                RoomText::refusal(&Engine::policy_key_refusal(domain, key), root)
            }
            err => RoomText::refusal(err, root),
        };
        if held_back {
            RoomText(format!("{}. {}", text.0, super::session::ROOM_HELD_BACK))
        } else {
            text
        }
    }

    /// `err` stopped a save or a restore.
    ///
    /// A fault of the server becomes a sentence of its own, the same one at
    /// each try, so a repeat is not announced again. A refusal a person can
    /// act on keeps its words, with the path of a file shortened to the one
    /// inside the domain (`root` is its folder). The caller logs the whole
    /// error. Every variant is named, so a new one has to be put on one side.
    pub(super) fn refusal(err: &EngineError, root: Option<&Path>) -> RoomText {
        let what = match err {
            EngineError::Io { source, .. } => match source.kind() {
                ErrorKind::PermissionDenied => {
                    "The server could not write this file: it has no permission.".to_string()
                }
                ErrorKind::StorageFull | ErrorKind::QuotaExceeded => {
                    "The server could not write this file: it has no space left.".to_string()
                }
                ErrorKind::ReadOnlyFilesystem => {
                    "The server could not write this file: its file system is read-only."
                        .to_string()
                }
                _ => "The server could not write this file.".to_string(),
            },
            // Its message is one of our own plain sentences.
            EngineError::Busy(text) => text.clone(),
            // Gone, or hidden from the person whose draft this room is over:
            // the two are never told apart.
            EngineError::UnknownDomain { domain, .. } => {
                format!("The domain '{domain}' cannot be opened any more.")
            }
            EngineError::Internal(_)
            | EngineError::ConfigMaybeStored(_)
            | EngineError::ConfigUnreadable(_)
            | EngineError::Remote(_)
            | EngineError::EnvTokenConnect
            | EngineError::ConnectInProgress => "The server has a problem on its side.".to_string(),
            EngineError::NotFound(_)
            | EngineError::Ambiguous(_)
            | EngineError::Conflict(_)
            | EngineError::Invalid(_)
            | EngineError::ReadOnly
            | EngineError::DomainReadOnly(_)
            | EngineError::Forbidden(_)
            | EngineError::ConfirmationRequired(_)
            | EngineError::Refused(_) => {
                let text = err.to_string();
                return RoomText(match root {
                    Some(root) => text.replace(&format!("{}{MAIN_SEPARATOR}", root.display()), ""),
                    None => text,
                });
            }
        };
        RoomText(format!("{what} Your text is not saved yet."))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_room_reads_a_fault_of_the_server_without_its_details() {
        use std::io::{Error, ErrorKind};
        let io = |kind| EngineError::Io {
            path: "/srv/kb/eng/alpha.md".into(),
            source: Error::from(kind),
        };
        for (err, sentence) in [
            (
                io(ErrorKind::PermissionDenied),
                "The server could not write this file: it has no permission.",
            ),
            (
                io(ErrorKind::StorageFull),
                "The server could not write this file: it has no space left.",
            ),
            (
                io(ErrorKind::ReadOnlyFilesystem),
                "The server could not write this file: its file system is read-only.",
            ),
            (
                io(ErrorKind::Other),
                "The server could not write this file.",
            ),
            (
                EngineError::Internal("SELECT * FROM engrams: no such table".into()),
                "The server has a problem on its side.",
            ),
            (
                EngineError::UnknownDomain {
                    domain: "eng".into(),
                    registered: vec!["secret".into()],
                    config: None,
                },
                "The domain 'eng' cannot be opened any more.",
            ),
        ] {
            assert_eq!(
                RoomText::refusal(&err, None),
                RoomText(format!("{sentence} Your text is not saved yet."))
            );
        }
    }

    #[test]
    fn a_room_reads_a_refusal_it_can_act_on_in_its_own_words() {
        let root = std::path::Path::new("/srv/kb/eng");
        let policy = EngineError::Forbidden("only a manager may change `read_only`".into());
        assert_eq!(
            RoomText::refusal(&policy, Some(root)),
            RoomText("only a manager may change `read_only`".into())
        );
        let file = root.join("notes").join("alpha.md");
        let text = EngineError::Invalid(crate::engine::not_utf8_message(&file));
        let shown = RoomText::refusal(&text, Some(root)).0;
        assert!(!shown.contains("/srv/kb"), "{shown}");
        assert!(shown.contains("alpha.md is not valid UTF-8"), "{shown}");
    }
}
