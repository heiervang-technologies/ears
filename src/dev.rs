//! Dev mode (green and purple): what is said is a letter to the ears repo,
//! a bug report or a feature request, drawn live in a window and filed as
//! an issue when you say you are done ("send", "finish", "done"...).
//!
//! ears only hands the words over; `ears-dev` (contrib/dev-mode) owns the
//! letter, the window, the issue and telling an ears agent:
//!
//! | ears runs                | when                                   |
//! |--------------------------|----------------------------------------|
//! | `ears-dev start`         | dev mode is entered (detached)         |
//! | `ears-dev heard "TEXT"`  | each utterance, waited for ([`TIMEOUT`]) |
//! | `ears-dev leave`         | dev mode is left any other way (detached) |
//!
//! The same contract runs the command composer (`ears-compose`,
//! contrib/command-composer): "new command" in command mode opens a form
//! where a command is said into being. It starts with `start VERB [WORDS]`
//! (VERB: new, edit, delete, undo; WORDS: what followed, e.g. the command's
//! name) and, when it ends, ears goes back to command mode with the actions
//! read again.
//!
//! `heard` exits [`FINISHED`] when the letter went off to be filed and
//! [`CANCELLED`] when it was thrown away: either way ears goes back to
//! write mode. The live partials come from the subtitles
//! (`subtitle.json`), which the window reads itself.

use std::time::Duration;

/// The helper's name on PATH.
pub const PROGRAM: &str = "ears-dev";
/// The command composer's name on PATH.
pub const COMPOSE_PROGRAM: &str = "ears-compose";
/// `heard`'s exit code: the letter is done and being filed.
pub const FINISHED: i32 = 10;
/// `heard`'s exit code: the letter was thrown away.
pub const CANCELLED: i32 = 11;
/// How long an utterance may take the helper.
pub const TIMEOUT: Duration = Duration::from_secs(3);

/// What became of an utterance.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Heard {
    /// Added to the letter (or a correction to it).
    Kept,
    /// The letter is done: dev mode ends.
    Finished,
    /// The letter was thrown away: dev mode ends.
    Cancelled,
    /// The helper failed or took too long.
    Failed,
}

impl Heard {
    pub fn from_code(code: Option<i32>) -> Self {
        match code {
            Some(0) => Heard::Kept,
            Some(FINISHED) => Heard::Finished,
            Some(CANCELLED) => Heard::Cancelled,
            _ => Heard::Failed,
        }
    }

    /// Dev mode ends after it.
    pub fn ends(self) -> bool {
        matches!(self, Heard::Finished | Heard::Cancelled)
    }
}

/// The helper to run: `EARS_DEV_COMMAND`, else `ears-dev` when it is on
/// PATH. None: dev mode is off and its words are just words.
pub fn command() -> Option<String> {
    std::env::var("EARS_DEV_COMMAND")
        .ok()
        .filter(|c| !c.trim().is_empty())
        .or_else(|| crate::colour_mode::on_path(PROGRAM).then(|| PROGRAM.to_string()))
}

/// The command composer to run: `EARS_COMPOSE_COMMAND`, else
/// `ears-compose` when it is on PATH. None: "new command" is just words.
pub fn compose_command() -> Option<String> {
    std::env::var("EARS_COMPOSE_COMMAND")
        .ok()
        .filter(|c| !c.trim().is_empty())
        .or_else(|| {
            crate::colour_mode::on_path(COMPOSE_PROGRAM).then(|| COMPOSE_PROGRAM.to_string())
        })
}

/// Which helper has the buffer while [`crate::vad_mode::Mode::Dev`] is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Buffer {
    /// The dev letter (`ears-dev`).
    #[default]
    Letter,
    /// The command composer (`ears-compose`): back to command mode after.
    Compose,
}

/// Run `command verb` detached (start, leave).
pub fn spawn(command: &str, verb: &str) {
    spawn_with(command, &[verb]);
}

/// Run `command args...` detached.
pub fn spawn_with(command: &str, args: &[&str]) {
    let mut argv = vec![command.to_string()];
    argv.extend(args.iter().map(|a| a.to_string()));
    if let Err(e) = crate::commands::spawn_detached(&argv) {
        tracing::warn!("Cannot run {} {:?}: {}", command, args, e);
    }
}

/// Hand one utterance to the helper and wait for what became of it.
pub async fn heard(command: &str, text: &str) -> Heard {
    let child = tokio::process::Command::new(command)
        .arg("heard")
        .arg(text)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .status();
    match tokio::time::timeout(TIMEOUT, child).await {
        Ok(Ok(status)) => Heard::from_code(status.code()),
        Ok(Err(e)) => {
            tracing::warn!("Cannot run {} heard: {}", command, e);
            Heard::Failed
        }
        Err(_) => {
            tracing::warn!("{} heard took over {:?}", command, TIMEOUT);
            Heard::Failed
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exit_codes() {
        assert_eq!(Heard::from_code(Some(0)), Heard::Kept);
        assert_eq!(Heard::from_code(Some(FINISHED)), Heard::Finished);
        assert_eq!(Heard::from_code(Some(CANCELLED)), Heard::Cancelled);
        assert_eq!(Heard::from_code(Some(1)), Heard::Failed);
        assert_eq!(Heard::from_code(None), Heard::Failed);
        assert!(Heard::Finished.ends() && Heard::Cancelled.ends());
        assert!(!Heard::Kept.ends() && !Heard::Failed.ends());
    }

    #[tokio::test]
    async fn a_helper_is_heard_by_its_exit_code() {
        let dir = std::env::temp_dir().join(format!("ears-dev-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let helper = dir.join("helper");
        std::fs::write(
            &helper,
            "#!/bin/sh\ncase \"$2\" in *send*) exit 10;; *cancel*) exit 11;; esac\nexit 0\n",
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o755)).unwrap();
        let h = helper.to_string_lossy();
        assert_eq!(heard(&h, "the light is too dim").await, Heard::Kept);
        assert_eq!(heard(&h, "send it").await, Heard::Finished);
        assert_eq!(heard(&h, "cancel").await, Heard::Cancelled);
        assert_eq!(heard("/surely/not/here", "x").await, Heard::Failed);
        std::fs::remove_dir_all(&dir).ok();
    }
}
