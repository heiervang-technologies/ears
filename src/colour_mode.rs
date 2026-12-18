//! Colour words: saying the colour of a mode on its own switches to it, the
//! same colours the ears LED shows. Each mode also has a name, and saying
//! the name switches to it too (whole utterance only, like the colours).
//!
//! | said                                   | name          | mode                                        |
//! |----------------------------------------|---------------|---------------------------------------------|
//! | white, idle (mode), passive (mode), standby (mode) | idle mode | idle: listening and captioned, nothing typed; mode words and the wake phrase act |
//! | blue, cyan, write mode, typing (mode), type mode | write mode | dictation: typed where the cursor is |
//! | orange, ipa mode (also "config ipa", "set language ipa") | ipa mode | IPA: typed as phones by the `ipa` language server; commands still heard as words |
//! | yellow                                 | command mode  | command mode: routed to actions by embedding |
//! | green                                  | stick mode    | the talking stick: typing off, stick listens (green is also a call) |
//! | red, mute mode, mute ears, ears mute   | mute mode     | mute: nothing typed, transcribed for anyone or captioned; only the wake phrase and colour words act |
//! | pink, magenta, vision, look            | vision mode   | vision mode: what is said is found on screen (`ears look`) |
//! | dev (mode), developer mode, bug report, feature request | dev mode | green and purple: a letter to the ears repo, filed as an issue (`ears-dev`) |
//! | (agents only: `ears decide`)           | decision mode | purple: a decision (reply) is open          |
//!
//! "stick mode" is not parsed either: configs already have it as a run
//! command (`haios-voice-route stick`), which a name here would shadow.
//! "command mode" is not parsed here: it is [`crate::command_mode::ENTER_PHRASES`],
//! which toggles command mode. Purple is opened by agents, so it has a name
//! ([`DECISION_MODE`]) but no words that switch. "mute" alone stays a word:
//! configs have it as a command-mode action (the sound).
//!
//! After `vad.idle_after_s` without speech every mode but mute and an open
//! decision fades to white.
//!
//! Blue and green go through `haios-voice-route cursor|stick`, which owns
//! the talking stick listener it starts, so blue always stops it again.

/// Green's name when an agent rings (talking-stick grab, clanker calling).
pub const CALL_MODE: &str = "call mode";
/// Purple's name: an open `ears decide` (also said "reply mode").
pub const DECISION_MODE: &str = "decision mode";

/// A mode, by the colour the LED shows for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Colour {
    /// Idle (standby).
    White,
    /// Write mode.
    Blue,
    /// IPA mode.
    Orange,
    /// Command mode.
    Yellow,
    /// The talking stick.
    Green,
    /// Mute.
    Red,
    /// Vision mode.
    Pink,
    /// Dev mode: green and purple on the LED.
    Dev,
}

impl Colour {
    pub const ALL: [Colour; 8] = [
        Colour::White,
        Colour::Blue,
        Colour::Orange,
        Colour::Yellow,
        Colour::Green,
        Colour::Red,
        Colour::Pink,
        Colour::Dev,
    ];

    /// The colour word or mode name in `heard`, said on its own (a colour
    /// may have " mode" after it).
    pub fn parse(heard: &str) -> Option<Self> {
        let said = crate::commands::normalize(heard);
        // Names, whole: "type" alone stays a word, "type mode" switches.
        match said.as_str() {
            "passive" | "passive mode" | "idle" | "idle mode" | "standby" | "standby mode"
            | "stand by" | "stand by mode" => return Some(Self::White),
            "write mode" | "type mode" | "typing" | "typing mode" => return Some(Self::Blue),
            "ipa mode" | "i p a mode" | "phonetic mode" => return Some(Self::Orange),
            "mute mode" | "mute ears" | "ears mute" => return Some(Self::Red),
            "developer mode" | "development mode" | "bug report" | "report a bug"
            | "feature request" | "request a feature" => return Some(Self::Dev),
            _ => {}
        }
        let word = said.strip_suffix(" mode").unwrap_or(&said);
        match word {
            "white" => Some(Self::White),
            "blue" | "cyan" => Some(Self::Blue),
            "orange" => Some(Self::Orange),
            "yellow" => Some(Self::Yellow),
            "green" => Some(Self::Green),
            "red" => Some(Self::Red),
            "pink" | "magenta" | "vision" | "look" => Some(Self::Pink),
            "dev" => Some(Self::Dev),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::White => "white",
            Self::Blue => "blue",
            Self::Orange => "orange",
            Self::Yellow => "yellow",
            Self::Green => "green",
            Self::Red => "red",
            Self::Pink => "pink",
            Self::Dev => "dev",
        }
    }

    /// The mode's name, for people: "write mode" for blue. [`Self::name`]
    /// (the colour) stays what logs, journals and IPC carry.
    pub fn label(self) -> &'static str {
        match self {
            Self::White => "idle mode",
            Self::Blue => "write mode",
            Self::Orange => "ipa mode",
            Self::Yellow => "command mode",
            Self::Green => "stick mode",
            Self::Red => "mute mode",
            Self::Pink => "vision mode",
            Self::Dev => "dev mode",
        }
    }

    /// A colour or a mode name, as `ears colour` takes it: "write", "write
    /// mode", "idle", "blue", "mute", "ipa"... ("command" too, for yellow).
    pub fn from_cli(arg: &str) -> Option<Self> {
        let said = crate::commands::normalize(arg);
        match said.as_str() {
            "command" | "command mode" => Some(Self::Yellow),
            "write" => Some(Self::Blue),
            "stick" | "stick mode" => Some(Self::Green),
            "mute" => Some(Self::Red),
            "ipa" => Some(Self::Orange),
            _ => Self::parse(&said),
        }
    }
}

/// Switches where dictation goes (cursor or talking stick), from hai-os.
pub const VOICE_ROUTE: &str = "haios-voice-route";

/// `program` is an executable file somewhere on PATH.
pub fn on_path(program: &str) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::env::var_os("PATH").is_some_and(|path| {
        std::env::split_paths(&path).any(|dir| {
            std::fs::metadata(dir.join(program))
                .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colour_words_alone() {
        assert_eq!(Colour::parse("White."), Some(Colour::White));
        assert_eq!(Colour::parse("cyan"), Some(Colour::Blue));
        assert_eq!(Colour::parse("Orange."), Some(Colour::Orange));
        assert_eq!(Colour::parse("Yellow mode"), Some(Colour::Yellow));
        assert_eq!(Colour::parse("green"), Some(Colour::Green));
        assert_eq!(Colour::parse("Red!"), Some(Colour::Red));
        assert_eq!(Colour::parse("Pink."), Some(Colour::Pink));
        assert_eq!(Colour::parse("vision mode"), Some(Colour::Pink));
        assert_eq!(Colour::parse("a blue car"), None);
        assert_eq!(Colour::parse("blue blue"), None);
        // Purple is an agent's decision: no word opens it.
        assert_eq!(Colour::parse("purple"), None);
        assert_eq!(Colour::parse("violet"), None);
    }

    #[test]
    fn mode_names_alone() {
        for said in ["write mode", "Type mode", "typing", "Typing mode."] {
            assert_eq!(Colour::parse(said), Some(Colour::Blue), "{said}");
        }
        for said in [
            "Passive.",
            "passive mode",
            "idle",
            "Idle mode.",
            "standby",
            "stand by",
        ] {
            assert_eq!(Colour::parse(said), Some(Colour::White), "{said}");
        }
        for said in ["IPA mode", "I.P.A. mode", "orange mode"] {
            assert_eq!(Colour::parse(said), Some(Colour::Orange), "{said}");
        }
        for said in ["mute mode", "Mute ears.", "ears mute"] {
            assert_eq!(Colour::parse(said), Some(Colour::Red), "{said}");
        }
    }

    #[test]
    fn mode_names_only_whole() {
        for said in [
            "type",
            // Sounds like "right" (the arrow key): not a switch.
            "Write.",
            "stick",
            // A run command in the live config ("talking stick" phrases).
            "stick mode",
            "write this down",
            "I am typing",
            "passive voice",
            "write write",
            "command mode",
            "call mode",
            "decision mode",
            "reply mode",
            // A command-mode action (the sound) in the live config.
            "mute",
            "ipa",
            "the red car",
        ] {
            assert_eq!(Colour::parse(said), None, "{said}");
        }
    }

    #[test]
    fn dev_mode_words_alone() {
        for said in [
            "Dev mode.",
            "dev",
            "developer mode",
            "Bug report.",
            "feature request",
        ] {
            assert_eq!(Colour::parse(said), Some(Colour::Dev), "{said}");
        }
        for said in [
            "a dev build",
            "I wrote a bug report yesterday",
            "the feature request form",
        ] {
            assert_eq!(Colour::parse(said), None, "{said}");
        }
    }

    #[test]
    fn labels_parse_back() {
        for colour in Colour::ALL {
            assert_eq!(Colour::from_cli(colour.label()), Some(colour));
            assert_eq!(Colour::from_cli(colour.name()), Some(colour));
            assert_eq!(Colour::parse(colour.name()), Some(colour), "IPC");
        }
        assert_eq!(Colour::from_cli("write"), Some(Colour::Blue));
        assert_eq!(Colour::from_cli("passive"), Some(Colour::White));
        assert_eq!(Colour::from_cli("idle"), Some(Colour::White));
        assert_eq!(Colour::from_cli("command"), Some(Colour::Yellow));
        assert_eq!(Colour::from_cli("stick"), Some(Colour::Green));
        assert_eq!(Colour::from_cli("mute"), Some(Colour::Red));
        assert_eq!(Colour::from_cli("ipa"), Some(Colour::Orange));
        assert_eq!(Colour::from_cli("call mode"), None);
    }

    #[test]
    fn finds_programs_on_path() {
        assert!(on_path("sh"));
        assert!(!on_path("surely-no-such-program-here"));
    }
}
