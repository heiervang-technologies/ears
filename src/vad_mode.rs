//! The VAD mode: what an utterance is for, in one value.
//!
//! | mode      | said as      | LED    | an utterance is                                  |
//! |-----------|--------------|--------|--------------------------------------------------|
//! | dictation | write mode   | blue   | typed (green when typing is off for the stick)   |
//! | ipa       | ipa mode     | orange | typed as IPA by the `ipa` language server; its words still steer |
//! | standby   | idle mode    | white  | captioned, not typed; mode words, wake phrases and run commands act |
//! | mute      | mute mode    | red    | ignored and kept private, except the wake phrase and colour words |
//! | command   | command mode | yellow | routed to an action ([`crate::command_mode`])    |
//! | vision    | vision mode  | pink   | looked for on screen (`ears look`)               |
//!
//! The first column is what files and logs carry; [`ModeKind::label`] is the
//! name people say and see ([`crate::colour_mode`]).
//!
//! The modes exclude each other: [`Mode`] holds exactly one, so ears can no
//! longer stand by while still in command or vision mode. Two things stay
//! outside it on purpose:
//!
//! - an open decision (purple, `ears decide`): it takes every utterance in any
//!   mode and closes back into that mode, so it lies over the mode. Its asker
//!   owns `decision.json`.
//! - where dictation goes (typed, typing off for the talking stick, claimed,
//!   suspended after a typing failure): that is the output, not the mode.
//!
//! The engine changes mode in one place (`StreamingEngine::set_mode`), which
//! leaves the old mode, enters the new one and publishes it. The files other
//! programs read are derived from [`ModeKind`] alone ([`ModeKind::markers`]):
//! the old one-file-per-mode markers, kept for the LED (`haios-ears-led`),
//! `ears-motion`, `ears prompt` and `ears standby|command status`, and
//! [`FILE`], the whole mode in one file.

use crate::wake::Wake;
use std::path::{Path, PathBuf};

/// The whole mode in one file in the state dir: `{"mode":"command"}`.
/// Written while VAD runs; like the markers, it may outlive a VAD that
/// died, so readers check `vad.pid` first.
pub const FILE: &str = "mode.json";

/// A mode, without its state: what is published.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ModeKind {
    Dictation,
    Standby,
    Command,
    Vision,
    Dev,
    Ipa,
    Mute,
}

/// Command mode's state while it is on. Sub-states of command mode go here,
/// so they end when command mode does.
pub struct CommandState {
    pub mode: crate::command_mode::CommandMode,
    /// Chanting ([`crate::chant`]): command mode with fading per-action
    /// meters that fire mid-chant. Leaving command mode drops it, and with
    /// it its files for the light ([`crate::chant::ChantState`]).
    pub chant: Option<crate::chant::ChantState>,
}

impl CommandState {
    /// Command mode, not chanting.
    pub fn new(mode: crate::command_mode::CommandMode) -> Self {
        Self { mode, chant: None }
    }
}

/// The mode VAD is in.
#[derive(Default)]
pub enum Mode {
    /// Utterances are dictated.
    #[default]
    Dictation,
    /// Listening for the wake phrase only (see [`crate::wake`]).
    Standby,
    /// Utterances route to actions by embedding.
    Command(Box<CommandState>),
    /// Utterances go to `ears look`.
    Vision,
    /// Utterances are a letter to the ears repo: a bug or a feature
    /// request, written live and filed as an issue (`ears-dev`).
    Dev,
    /// Dictation typed as IPA by the raw `ipa` language server; the words
    /// of the same utterance still decide commands and modes.
    Ipa,
    /// Nothing is typed, published, logged or captioned; only the wake
    /// phrase and colour words act.
    Mute,
}

impl Mode {
    pub fn kind(&self) -> ModeKind {
        match self {
            Mode::Dictation => ModeKind::Dictation,
            Mode::Standby => ModeKind::Standby,
            Mode::Command(_) => ModeKind::Command,
            Mode::Vision => ModeKind::Vision,
            Mode::Dev => ModeKind::Dev,
            Mode::Ipa => ModeKind::Ipa,
            Mode::Mute => ModeKind::Mute,
        }
    }

    /// Typed into a window: write mode or IPA mode.
    pub fn is_dictating(&self) -> bool {
        matches!(self, Mode::Dictation | Mode::Ipa)
    }

    pub fn is_ipa(&self) -> bool {
        matches!(self, Mode::Ipa)
    }

    pub fn is_mute(&self) -> bool {
        matches!(self, Mode::Mute)
    }

    pub fn is_standby(&self) -> bool {
        matches!(self, Mode::Standby)
    }

    pub fn is_command(&self) -> bool {
        matches!(self, Mode::Command(_))
    }

    pub fn is_vision(&self) -> bool {
        matches!(self, Mode::Vision)
    }

    pub fn is_dev(&self) -> bool {
        matches!(self, Mode::Dev)
    }

    /// Command mode's state, while it is on.
    pub fn command_mut(&mut self) -> Option<&mut crate::command_mode::CommandMode> {
        match self {
            Mode::Command(state) => Some(&mut state.mode),
            _ => None,
        }
    }

    /// Command mode's whole state (with its sub-states), while it is on.
    pub fn command_state_mut(&mut self) -> Option<&mut CommandState> {
        match self {
            Mode::Command(state) => Some(state),
            _ => None,
        }
    }

    /// The sub-mode of command mode that is on ([`crate::submode`]).
    pub fn sub_name(&self) -> Option<&str> {
        match self {
            Mode::Command(state) => state.mode.sub_name(),
            _ => None,
        }
    }

    /// Whether command mode is on and chanting.
    pub fn is_chanting(&self) -> bool {
        matches!(self, Mode::Command(state) if state.chant.is_some())
    }
}

/// One of the old marker files: its name in the state dir, and whether it
/// exists in a mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Marker {
    /// `vad.standby` ([`crate::prompt::STANDBY_MARKER`]).
    Standby,
    /// `vad.command` ([`crate::command_mode::MARKER`]).
    Command,
    /// `vad.vision` ([`crate::streaming_engine::VISION_MARKER`]).
    Vision,
}

impl Marker {
    pub const ALL: [Marker; 3] = [Marker::Standby, Marker::Command, Marker::Vision];

    pub fn name(self) -> &'static str {
        match self {
            Marker::Standby => crate::prompt::STANDBY_MARKER,
            Marker::Command => crate::command_mode::MARKER,
            Marker::Vision => crate::streaming_engine::VISION_MARKER,
        }
    }
}

impl ModeKind {
    pub fn name(self) -> &'static str {
        match self {
            ModeKind::Dictation => "dictation",
            ModeKind::Standby => "standby",
            ModeKind::Command => "command",
            ModeKind::Vision => "vision",
            ModeKind::Dev => "dev",
            ModeKind::Ipa => "ipa",
            ModeKind::Mute => "mute",
        }
    }

    /// The mode's name for people ("write mode"); [`Self::name`] stays the
    /// word in `mode.json` and the logs.
    pub fn label(self) -> &'static str {
        match self {
            ModeKind::Dictation => "write mode",
            ModeKind::Standby => "idle mode",
            ModeKind::Command => "command mode",
            ModeKind::Vision => "vision mode",
            ModeKind::Dev => "dev mode",
            ModeKind::Ipa => "ipa mode",
            ModeKind::Mute => "mute mode",
        }
    }

    /// Whether `marker` exists in this mode: each mode but dictation has
    /// its own, and only one exists at a time.
    pub fn marks(self, marker: Marker) -> bool {
        matches!(
            (self, marker),
            (ModeKind::Standby, Marker::Standby)
                | (ModeKind::Command, Marker::Command)
                | (ModeKind::Vision, Marker::Vision)
        )
    }

    /// The markers that exist in this mode.
    pub fn markers(self) -> Vec<Marker> {
        Marker::ALL.into_iter().filter(|m| self.marks(*m)).collect()
    }

    /// The mode a wake phrase (or `ears standby on|off|toggle`) leads to.
    /// Standby is left for dictation; any other mode is left for standby.
    /// The mode it is already in, when it asks for that (the phrase only
    /// repeats its tone): "ears on" in command mode stays there. Mute
    /// counts as standing by, except that "ears off" keeps it muted.
    pub fn after_wake(self, wake: Wake) -> ModeKind {
        let standby = matches!(self, ModeKind::Standby | ModeKind::Mute);
        match (wake.standby_after(standby), standby) {
            (true, true) | (false, false) => self,
            (true, false) => ModeKind::Standby,
            (false, true) => ModeKind::Dictation,
        }
    }

    /// The mode a colour word leads to (blue and green are both dictation:
    /// they differ in where it goes, the output).
    pub fn of_colour(colour: crate::colour_mode::Colour) -> ModeKind {
        use crate::colour_mode::Colour;
        match colour {
            Colour::White => ModeKind::Standby,
            Colour::Blue | Colour::Green => ModeKind::Dictation,
            Colour::Orange => ModeKind::Ipa,
            Colour::Yellow => ModeKind::Command,
            Colour::Red => ModeKind::Mute,
            Colour::Pink => ModeKind::Vision,
            Colour::Dev => ModeKind::Dev,
        }
    }

    /// [`FILE`]'s contents in this mode.
    pub fn json(self) -> String {
        serde_json::json!({ "mode": self }).to_string()
    }
}

/// Where the mode is published. Each file is optional: `ears ws-listen`
/// publishes none, and tests only some.
#[derive(Debug, Default)]
pub struct ModeFiles {
    /// `vad.standby`, for `ears prompt` and the LED.
    pub standby: Option<PathBuf>,
    /// The state dir, for `vad.command`, `vad.vision` and [`FILE`].
    pub dir: Option<PathBuf>,
}

impl ModeFiles {
    fn path(&self, marker: Marker) -> Option<PathBuf> {
        match marker {
            Marker::Standby => self.standby.clone(),
            Marker::Command | Marker::Vision => self.dir.as_ref().map(|d| d.join(marker.name())),
        }
    }

    /// Make the files show `kind`. A marker that already shows it is left
    /// alone; [`FILE`] is replaced whole, so a reader never sees half of it.
    pub fn publish(&self, kind: ModeKind) {
        self.publish_sub(kind, None);
    }

    /// [`Self::publish`], with the sub-mode of command mode that is on
    /// (`"sub"` in [`FILE`]).
    pub fn publish_sub(&self, kind: ModeKind, sub: Option<&str>) {
        for marker in Marker::ALL {
            let Some(path) = self.path(marker) else {
                continue;
            };
            let result = match (kind.marks(marker), path.exists()) {
                (true, false) => std::fs::write(&path, b""),
                (false, true) => std::fs::remove_file(&path),
                _ => Ok(()),
            };
            if let Err(e) = result {
                tracing::warn!("Cannot update the mode marker {}: {}", path.display(), e);
            }
        }
        if let Some(dir) = &self.dir {
            let json = match sub {
                Some(sub) => serde_json::json!({ "mode": kind, "sub": sub }).to_string(),
                None => kind.json(),
            };
            if let Err(e) = write_atomic(&dir.join(FILE), json.as_bytes()) {
                tracing::warn!("Cannot write {}: {}", dir.join(FILE).display(), e);
            }
        }
    }

    /// The state dir, where a running `ears look` is found.
    pub fn dir(&self) -> Option<&Path> {
        self.dir.as_deref()
    }
}

fn write_atomic(path: &Path, contents: &[u8]) -> std::io::Result<()> {
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, contents)?;
    std::fs::rename(&tmp, path)
}

/// The mode [`FILE`] in `dir` shows, if it is there and reads.
pub fn read(dir: &Path) -> Option<ModeKind> {
    #[derive(serde::Deserialize)]
    struct File {
        mode: ModeKind,
    }
    let text = std::fs::read_to_string(dir.join(FILE)).ok()?;
    serde_json::from_str::<File>(&text).ok().map(|f| f.mode)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::colour_mode::Colour;
    use ModeKind::*;

    const KINDS: [ModeKind; 7] = [Dictation, Standby, Command, Vision, Dev, Ipa, Mute];

    #[test]
    fn wake_transitions() {
        // (from, wake, to)
        let table = [
            (Dictation, Wake::Off, Standby),
            (Dictation, Wake::On, Dictation),
            (Dictation, Wake::Toggle, Standby),
            (Standby, Wake::Off, Standby),
            (Standby, Wake::On, Dictation),
            (Standby, Wake::Toggle, Dictation),
            (Command, Wake::Off, Standby),
            (Command, Wake::On, Command),
            (Command, Wake::Toggle, Standby),
            (Vision, Wake::Off, Standby),
            (Vision, Wake::On, Vision),
            (Vision, Wake::Toggle, Standby),
            (Dev, Wake::Off, Standby),
            (Dev, Wake::On, Dev),
            (Dev, Wake::Toggle, Standby),
            (Ipa, Wake::Off, Standby),
            (Ipa, Wake::On, Ipa),
            (Mute, Wake::On, Dictation),
            (Mute, Wake::Toggle, Dictation),
            (Mute, Wake::Off, Mute),
        ];
        for (from, wake, to) in table {
            assert_eq!(from.after_wake(wake), to, "{from:?} + {wake:?}");
        }
    }

    #[test]
    fn colour_transitions() {
        let table = [
            (Colour::White, Standby),
            (Colour::Blue, Dictation),
            (Colour::Orange, Ipa),
            (Colour::Yellow, Command),
            (Colour::Green, Dictation),
            (Colour::Red, Mute),
            (Colour::Pink, Vision),
            (Colour::Dev, Dev),
        ];
        for (colour, to) in table {
            assert_eq!(ModeKind::of_colour(colour), to, "{colour:?}");
        }
    }

    #[test]
    fn each_mode_has_at_most_one_marker() {
        let names = |k: ModeKind| {
            k.markers()
                .into_iter()
                .map(Marker::name)
                .collect::<Vec<_>>()
        };
        assert_eq!(names(Dictation), Vec::<&str>::new());
        assert_eq!(names(Standby), vec!["vad.standby"]);
        assert_eq!(names(Command), vec!["vad.command"]);
        assert_eq!(names(Vision), vec!["vad.vision"]);
    }

    #[test]
    fn publish_writes_markers_and_mode_json() {
        let dir = tempfile::tempdir().unwrap();
        let files = ModeFiles {
            standby: Some(dir.path().join("vad.standby")),
            dir: Some(dir.path().to_path_buf()),
        };
        for kind in KINDS.into_iter().chain(KINDS.into_iter().rev()) {
            files.publish(kind);
            for marker in Marker::ALL {
                assert_eq!(
                    dir.path().join(marker.name()).exists(),
                    kind.marks(marker),
                    "{kind:?}: {marker:?}"
                );
            }
            assert_eq!(read(dir.path()), Some(kind));
            let text = std::fs::read_to_string(dir.path().join(FILE)).unwrap();
            assert_eq!(text, format!("{{\"mode\":\"{}\"}}", kind.name()));
        }
        assert!(!dir.path().join("mode.json.tmp").exists());
    }

    #[test]
    fn publish_without_a_dir_touches_only_the_standby_marker() {
        let dir = tempfile::tempdir().unwrap();
        let files = ModeFiles {
            standby: Some(dir.path().join("vad.standby")),
            dir: None,
        };
        files.publish(Standby);
        files.publish(Command);
        files.publish(Standby);
        let names: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        assert_eq!(names, vec!["vad.standby"]);
    }
}
