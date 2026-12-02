//! Sub-modes of command mode: an own action set, entered and left by words,
//! with programs run on the way in and out.
//!
//! One file per sub-mode in `~/.config/ears/modes/<name>.toml`:
//!
//! ```toml
//! label = "browse mode"                     # for people; default "<name> mode"
//! enter = ["browse", "browse mode", "start browsing"]
//! leave = ["stop browsing", "done browsing"]
//! on_enter = ["hover-voice", "labels", "on"]
//! on_leave = ["hover-voice", "labels", "off"]
//!
//! [[action]]                                # as in actions.toml
//! name = "click"
//! text = ["click"]
//! run = ["hover-voice", "click"]
//! rest = true                               # "click 12" -> ... "12"
//! ```
//!
//! An enter phrase, said on its own in dictation or command mode, turns
//! command mode on in that sub-mode. Its actions fire by their words only
//! (`exact`; a `rest` action by its first words), ahead of command mode's
//! own, which stay available: colour words, "command" to leave, and every
//! action of `actions.toml`. A leave phrase goes back to dictation, as does
//! anything that ends command mode; `on_leave` runs whichever way it ends,
//! even when ears stops.
//!
//! The sub-mode's name goes out in `mode.json` (`"sub"`) and as the feed's
//! `route`, so the light can give it its own colour (the palette is the
//! light's, RFC 0005).

use crate::command_mode::{Action, ActionSpec};
use serde::Deserialize;
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    label: Option<String>,
    #[serde(default)]
    enter: Vec<String>,
    #[serde(default)]
    leave: Vec<String>,
    #[serde(default)]
    on_enter: Vec<String>,
    #[serde(default)]
    on_leave: Vec<String>,
    /// Program run with a number said on its own, as digits: "twelve"
    /// -> `... "12"` (a label to click).
    #[serde(default)]
    number: Vec<String>,
    #[serde(default, rename = "action")]
    actions: Vec<ActionSpec>,
}

/// A sub-mode as configured.
#[derive(Debug)]
pub struct SubMode {
    /// The file's stem: "browse".
    pub name: String,
    pub label: String,
    pub enter: Vec<String>,
    pub leave: Vec<String>,
    pub on_enter: Vec<String>,
    pub on_leave: Vec<String>,
    pub actions: Vec<Action>,
    /// The `number` program as an action ("number"), if there is one.
    pub number: Option<Action>,
}

/// Where sub-mode files live: `modes/` beside `actions.toml`.
pub fn dir(actions: &Path) -> PathBuf {
    actions
        .parent()
        .map_or_else(|| PathBuf::from("modes"), |d| d.join("modes"))
}

/// Every sub-mode in `dir`, by name. A file that does not parse is skipped
/// with a warning; no directory is no sub-modes.
pub fn load_dir(dir: &Path) -> Vec<Arc<SubMode>> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "toml"))
        .collect();
    paths.sort();
    let mut modes = Vec::new();
    for path in paths {
        let Some(name) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        match std::fs::read_to_string(&path)
            .map_err(|e| e.to_string())
            .and_then(|text| parse(name, &text))
        {
            Ok(mode) => modes.push(Arc::new(mode)),
            Err(e) => tracing::warn!("Sub-mode {}: {}", path.display(), e),
        }
    }
    modes
}

/// A sub-mode named `name` from its file's text.
pub fn parse(name: &str, text: &str) -> Result<SubMode, String> {
    let file: File = toml::from_str(text).map_err(|e| e.to_string())?;
    if file
        .enter
        .iter()
        .all(|p| crate::command_mode::plain(p).is_empty())
    {
        return Err("no `enter` phrases".into());
    }
    let mut actions = Vec::new();
    for spec in &file.actions {
        let mut action = crate::command_mode::action_from_spec(spec)?;
        action.exact = true;
        actions.push(action);
    }
    Ok(SubMode {
        name: name.to_string(),
        label: file.label.unwrap_or_else(|| format!("{name} mode")),
        enter: file.enter,
        leave: file.leave,
        on_enter: file.on_enter,
        on_leave: file.on_leave,
        actions,
        number: (!file.number.is_empty()).then(|| Action {
            name: "number".into(),
            effect: crate::command_mode::Effect::Run(file.number.clone()),
            text: Vec::new(),
            exact: true,
            rest: true,
        }),
    })
}

fn said_is(phrases: &[String], said: &str) -> bool {
    let said = crate::command_mode::plain(said);
    !said.is_empty()
        && phrases
            .iter()
            .any(|p| crate::command_mode::plain(p) == said)
}

/// The sub-mode one of whose enter phrases `said` is.
pub fn entered_by<'a>(modes: &'a [Arc<SubMode>], said: &str) -> Option<&'a Arc<SubMode>> {
    modes.iter().find(|m| said_is(&m.enter, said))
}

impl SubMode {
    pub fn left_by(&self, said: &str) -> bool {
        said_is(&self.leave, said)
    }

    /// The action `said` fires, and for a `rest` action the words after
    /// its phrasing: a whole phrasing first, then the longest `rest` one
    /// the words start with.
    pub fn fires(&self, said: &str) -> Option<(&Action, Option<String>)> {
        let plain = crate::command_mode::plain(said);
        if plain.is_empty() {
            return None;
        }
        if let (Some(action), Some(n)) = (&self.number, number(&plain)) {
            return Some((action, Some(n.to_string())));
        }
        let phrasings = |a: &Action| {
            std::iter::once(a.name.clone())
                .chain(a.text.iter().cloned())
                .map(|t| crate::command_mode::plain(&t))
                .filter(|t| !t.is_empty())
                .collect::<Vec<_>>()
        };
        if let Some(a) = self
            .actions
            .iter()
            .find(|a| !a.rest && phrasings(a).contains(&plain))
        {
            return Some((a, None));
        }
        let mut best: Option<(&Action, usize, String)> = None;
        for a in self.actions.iter().filter(|a| a.rest) {
            for p in phrasings(a) {
                let rest = if plain == p {
                    Some(String::new())
                } else {
                    plain.strip_prefix(&format!("{p} ")).map(str::to_string)
                };
                if let Some(rest) = rest {
                    if best.as_ref().is_none_or(|b| p.len() > b.1) {
                        best = Some((a, p.len(), rest));
                    }
                }
            }
        }
        best.map(|(a, _, rest)| (a, Some(rest)))
    }
}

/// A number from 1 to 999 said on its own: digits, or words ("twelve",
/// "forty two", "one hundred and five").
pub fn number(said: &str) -> Option<u32> {
    let words: Vec<&str> = said.split_whitespace().collect();
    if let [w] = words.as_slice() {
        if let Ok(n) = w.parse::<u32>() {
            return (1..=999).contains(&n).then_some(n);
        }
    }
    const SMALL: [&str; 20] = [
        "zero",
        "one",
        "two",
        "three",
        "four",
        "five",
        "six",
        "seven",
        "eight",
        "nine",
        "ten",
        "eleven",
        "twelve",
        "thirteen",
        "fourteen",
        "fifteen",
        "sixteen",
        "seventeen",
        "eighteen",
        "nineteen",
    ];
    const TENS: [&str; 10] = [
        "", "", "twenty", "thirty", "forty", "fifty", "sixty", "seventy", "eighty", "ninety",
    ];
    let (mut total, mut current, mut any) = (0u32, 0u32, false);
    for w in words {
        if let Some(n) = SMALL.iter().position(|s| *s == w) {
            current += n as u32;
        } else if let Some(n) = TENS.iter().position(|s| !s.is_empty() && *s == w) {
            current += 10 * n as u32;
        } else if w == "hundred" && current > 0 && current < 10 {
            total += current * 100;
            current = 0;
        } else if w == "and" && any {
            continue;
        } else {
            return None;
        }
        any = true;
    }
    let n = total + current;
    (any && (1..=999).contains(&n)).then_some(n)
}

/// A sub-mode that is on. Dropping it (leaving the sub-mode or command
/// mode, or ears stopping) runs its `on_leave`.
#[derive(Debug)]
pub struct Active {
    pub mode: Arc<SubMode>,
}

impl Active {
    /// Turn `mode` on: runs its `on_enter`.
    pub fn enter(mode: Arc<SubMode>) -> Self {
        run(&mode.name, "on_enter", &mode.on_enter);
        tracing::info!("Sub-mode on: {}", mode.label);
        Self { mode }
    }
}

impl Drop for Active {
    fn drop(&mut self) {
        tracing::info!("Sub-mode off: {}", self.mode.label);
        run(&self.mode.name, "on_leave", &self.mode.on_leave);
    }
}

fn run(name: &str, hook: &str, argv: &[String]) {
    if argv.is_empty() {
        return;
    }
    if let Err(e) = crate::commands::spawn_detached(argv) {
        tracing::warn!(
            "Sub-mode {}: {} {:?} did not start: {}",
            name,
            hook,
            argv,
            e
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BROWSE: &str = r#"
enter = ["browse", "browse mode", "start browsing"]
leave = ["stop browsing", "done browsing"]
on_enter = ["true"]
on_leave = ["true"]

number = ["hover-voice", "click"]

[[action]]
name = "click"
text = ["click"]
run = ["hover-voice", "click"]
rest = true

[[action]]
name = "open"
text = ["open", "open in new tab"]
run = ["hover-voice", "open"]
rest = true

[[action]]
name = "back"
text = ["go back"]
keys = "alt+left"
"#;

    #[test]
    fn a_mode_file_parses_with_defaults() {
        let m = parse("browse", BROWSE).unwrap();
        assert_eq!(m.label, "browse mode");
        assert_eq!(m.actions.len(), 3);
        assert!(m.actions.iter().all(|a| a.exact));
        assert!(
            parse("x", "leave = [\"y\"]").is_err(),
            "needs enter phrases"
        );
        assert!(
            parse("x", "enter = [\"x\"]\ncolor = 1").is_err(),
            "unknown key"
        );
    }

    #[test]
    fn enter_leave_and_fire_by_words() {
        let m = Arc::new(parse("browse", BROWSE).unwrap());
        let modes = vec![m.clone()];
        assert!(entered_by(&modes, "Browse.").is_some());
        assert!(entered_by(&modes, "start browsing").is_some());
        assert!(entered_by(&modes, "browse the web").is_none());
        assert!(m.left_by("Stop browsing."));
        assert!(!m.left_by("stop"));
        let fired = |s: &str| m.fires(s).map(|(a, rest)| (a.name.clone(), rest));
        assert_eq!(
            fired("Click 12."),
            Some(("click".into(), Some("12".into())))
        );
        assert_eq!(
            fired("click sign in"),
            Some(("click".into(), Some("sign in".into())))
        );
        assert_eq!(
            fired("open in new tab 7"),
            Some(("open".into(), Some("7".into()))),
            "the longest phrasing wins"
        );
        assert_eq!(fired("go back"), Some(("back".into(), None)));
        assert_eq!(fired("please go back"), Some(("back".into(), None)));
        assert_eq!(fired("Twelve."), Some(("number".into(), Some("12".into()))));
        assert_eq!(fired("42"), Some(("number".into(), Some("42".into()))));
        assert_eq!(
            fired("forty two"),
            Some(("number".into(), Some("42".into())))
        );
        assert_eq!(fired("twelve monkeys"), None);
    }

    #[test]
    fn numbers() {
        assert_eq!(number("7"), Some(7));
        assert_eq!(number("seventeen"), Some(17));
        assert_eq!(number("ninety nine"), Some(99));
        assert_eq!(number("one hundred and five"), Some(105));
        assert_eq!(number("zero"), None);
        assert_eq!(number("1000"), None);
        assert_eq!(number("and"), None);
        assert_eq!(number("go"), None);
    }

    #[test]
    fn hooks_run_on_enter_and_on_drop() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("log");
        let text = format!(
            "enter = [\"browse\"]\non_enter = [\"sh\", \"-c\", \"echo on >> {0}\"]\non_leave = [\"sh\", \"-c\", \"echo off >> {0}\"]\n",
            log.display()
        );
        let m = Arc::new(parse("browse", &text).unwrap());
        drop(Active::enter(m));
        for _ in 0..50 {
            if std::fs::read_to_string(&log).is_ok_and(|s| s.lines().count() == 2) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let mut lines: Vec<String> = std::fs::read_to_string(&log)
            .unwrap()
            .lines()
            .map(str::to_string)
            .collect();
        lines.sort();
        assert_eq!(lines, ["off", "on"]);
    }

    #[test]
    fn load_dir_skips_broken_files() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("browse.toml"), BROWSE).unwrap();
        std::fs::write(dir.path().join("broken.toml"), "enter = 3").unwrap();
        std::fs::write(dir.path().join("notes.txt"), "x").unwrap();
        let modes = load_dir(dir.path());
        assert_eq!(modes.len(), 1);
        assert_eq!(modes[0].name, "browse");
        assert!(load_dir(&dir.path().join("missing")).is_empty());
    }
}
