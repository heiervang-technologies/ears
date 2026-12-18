//! The dictation language, chosen at runtime by voice or `ears language`.
//!
//! A chosen language is persisted in `$XDG_STATE_HOME/ears/language`
//! (override with `EARS_LANGUAGE_STATE`), so every ears process and every
//! restart sees it. It takes precedence over the keyboard layout, which
//! takes precedence over the configured `language`; `auto` (or no file)
//! goes back to the keyboard layout.
//!
//! Choosing a language selects the config compatible with it: its entry in
//! `language_servers` when there is one, otherwise the default server with
//! the language as its hint (the default server already supports it).
//!
//! A language server with `raw_text = true` (IPA from zipa-stream) does not
//! write words, so it is not a language to dictate in but a mode of its
//! own: in VAD choosing it ("set language ipa", "config ipa") switches to
//! IPA mode (orange, [`crate::vad_mode::Mode::Ipa`]), and the chosen word
//! language stays. In IPA mode VAD decodes every utterance twice at once
//! ([`Router::raw`]): the word server hears the words, and those alone
//! decide modes and commands ("command", "over", "set language english");
//! when they are not a command the raw server's text is typed, untouched.
//! `ears language ipa` asks the running VAD for orange the same way.
//!
//! Spoken names: [`NAMES`] plus each language server's `names`.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context, Result};

use crate::config::{Config, LanguageServer};
use crate::whisper::WhisperClient;

/// The selection that follows the keyboard layout again.
pub const AUTO: &str = "auto";

/// Built-in spoken names for language codes. Names are compared after
/// [`crate::commands::normalize`] and also with their spaces removed, so
/// "I.P.A." and "Ipa" both say `ipa`. A language server's `names` extend
/// this.
pub const NAMES: &[(&str, &[&str])] = &[
    ("en", &["english", "engelsk", "inglish"]),
    (
        "no",
        &["norwegian", "norsk", "bokmål", "bokmal", "norweigian"],
    ),
    (
        "ipa",
        &[
            "ipa",
            "phonetic",
            "phonetics",
            "phones",
            "phonemes",
            "international phonetic alphabet",
            "eye pea a",
            "eye pee a",
        ],
    ),
    ("sv", &["swedish", "svensk", "svenska"]),
    ("da", &["danish", "dansk"]),
    ("de", &["german", "deutsch", "tysk"]),
    ("fr", &["french", "français", "francais", "fransk"]),
    ("es", &["spanish", "español", "espanol", "spansk"]),
    ("it", &["italian", "italiano"]),
    ("nl", &["dutch", "nederlands"]),
    ("pt", &["portuguese", "português"]),
    ("fi", &["finnish", "suomi"]),
    ("pl", &["polish", "polski"]),
    ("ru", &["russian"]),
    ("ja", &["japanese"]),
    ("zh", &["chinese", "mandarin"]),
    ("ko", &["korean"]),
];

/// Names for [`AUTO`]. Only after "set language" or "config": alone they
/// are ordinary words.
const AUTO_NAMES: &[&str] = &[
    "auto",
    "automatic",
    "keyboard",
    "keyboard layout",
    "default",
];

/// What a phrase asks for: a language code, or `None` for auto.
pub type Choice = Option<String>;

/// A spoken or typed request to change the language.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Request {
    /// Use this language (`None`: auto).
    Set(Choice),
    /// "set language <name>" with a name ears does not know.
    Unknown(String),
}

/// Spoken names, built in and configured.
#[derive(Debug, Clone, Default)]
pub struct Names {
    /// (normalized name, code)
    names: Vec<(String, String)>,
}

impl Names {
    /// The built-in names plus each `language_servers` entry's `names`.
    pub fn new(servers: &HashMap<String, LanguageServer>) -> Self {
        let mut names: Vec<(String, String)> = NAMES
            .iter()
            .flat_map(|(code, names)| {
                names
                    .iter()
                    .map(move |n| (crate::commands::normalize(n), code.to_string()))
            })
            .collect();
        for (code, server) in servers {
            for name in &server.names {
                names.push((crate::commands::normalize(name), code.clone()));
            }
        }
        Self { names }
    }

    /// The code `name` stands for. With `codes`, a bare code ("ipa", "no",
    /// or any `language_servers` key in `servers`) and the auto names also
    /// count: they are clear after "set language", not on their own.
    fn lookup(&self, name: &str, codes: Option<&[String]>) -> Option<Choice> {
        let name = crate::commands::normalize(name);
        if name.is_empty() {
            return None;
        }
        let squashed: String = name.split_whitespace().collect();
        let same = |candidate: &str| {
            candidate == name || candidate.split_whitespace().collect::<String>() == squashed
        };
        if let Some((_, code)) = self.names.iter().find(|(n, _)| same(n)) {
            return Some(Some(code.clone()));
        }
        let codes = codes?;
        if AUTO_NAMES.iter().any(|n| same(n)) {
            return Some(None);
        }
        codes
            .iter()
            .find(|c| same(&c.to_lowercase()))
            .map(|c| Some(c.clone()))
    }
}

/// Codes accepted as themselves after "set language": the built-in ones and
/// the configured language servers.
fn codes(servers: &HashMap<String, LanguageServer>) -> Vec<String> {
    NAMES
        .iter()
        .map(|(code, _)| code.to_string())
        .chain(servers.keys().cloned())
        .collect()
}

/// The words after a "set language" prefix, if `utterance` starts with one
/// ("Set language: English.", "set the language to IPA").
fn after_set_language(words: &[&str]) -> Option<usize> {
    if words.first() != Some(&"set") {
        return None;
    }
    let mut i = 1;
    if words.get(i) == Some(&"the") {
        i += 1;
    }
    match words.get(i) {
        Some(&"language") | Some(&"languages") => i += 1,
        _ => return None,
    }
    if words.get(i) == Some(&"to") {
        i += 1;
    }
    Some(i)
}

/// Dictation (blue): an utterance that starts with "set language" is a
/// request, never text, whether or not the rest is a known language.
pub fn dictation_request(utterance: &str, names: &Names, codes: &[String]) -> Option<Request> {
    let normalized = crate::commands::normalize(utterance);
    let words: Vec<&str> = normalized.split_whitespace().collect();
    let rest = after_set_language(&words)?;
    Some(request_for(&words[rest..], names, codes))
}

/// Command mode (purple): "set language X", "config X", or a language's
/// name alone ("english", "IPA").
pub fn command_request(utterance: &str, names: &Names, codes: &[String]) -> Option<Request> {
    let normalized = crate::commands::normalize(utterance);
    let words: Vec<&str> = normalized.split_whitespace().collect();
    if let Some(rest) = after_set_language(&words) {
        return Some(request_for(&words[rest..], names, codes));
    }
    if matches!(
        words.first(),
        Some(&"config") | Some(&"configure") | Some(&"configuration")
    ) && words.len() > 1
    {
        return Some(request_for(&words[1..], names, codes));
    }
    names.lookup(&normalized, None).map(Request::Set)
}

fn request_for(words: &[&str], names: &Names, codes: &[String]) -> Request {
    let name = words.join(" ");
    match names.lookup(&name, Some(codes)) {
        Some(choice) => Request::Set(choice),
        None => Request::Unknown(name),
    }
}

/// Parse `ears language CODE|NAME|auto`.
pub fn parse_arg(arg: &str, config: &Config) -> Option<Choice> {
    let names = Names::new(&config.language_servers);
    names.lookup(arg, Some(&codes(&config.language_servers)))
}

/// Where the chosen language is persisted.
pub fn state_path() -> Option<PathBuf> {
    if let Ok(path) = std::env::var("EARS_LANGUAGE_STATE") {
        if !path.is_empty() {
            return Some(PathBuf::from(path));
        }
    }
    directories::ProjectDirs::from("com", "heiervang", "ears")
        .and_then(|p| p.state_dir().map(|d| d.join("language")))
}

/// The chosen language in the file at `path` (`None`: auto, no file, or
/// unreadable).
pub fn load_from(path: &std::path::Path) -> Choice {
    let value = std::fs::read_to_string(path).ok()?;
    let value = value.trim();
    (!value.is_empty() && value != AUTO).then(|| value.to_string())
}

/// The chosen language (`None`: auto).
pub fn load() -> Choice {
    state_path().and_then(|p| load_from(&p))
}

/// Persist `choice` atomically at `path`.
pub fn save_to(path: &std::path::Path, choice: Option<&str>) -> Result<()> {
    let dir = path.parent().context("Language state path has no parent")?;
    std::fs::create_dir_all(dir).with_context(|| format!("Failed to create {}", dir.display()))?;
    let tmp = dir.join(format!(".language.{}.tmp", std::process::id()));
    std::fs::write(&tmp, format!("{}\n", choice.unwrap_or(AUTO)))
        .with_context(|| format!("Failed to write {}", tmp.display()))?;
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        anyhow::anyhow!("Failed to replace {}: {}", path.display(), e)
    })
}

/// Persist `choice` (`None`: auto).
pub fn save(choice: Option<&str>) -> Result<()> {
    let path = state_path().context("No state directory for the language")?;
    save_to(&path, choice)
}

/// The language without a choice: the keyboard layout's, else the
/// configured one.
pub fn detected(config: &Config) -> Option<String> {
    crate::desktop::KeyboardLayout::detect_language().or_else(|| config.language.clone())
}

/// The language in effect: the chosen one, else [`detected`]. A raw
/// language in the file (written before IPA became a mode) counts as none.
pub fn effective(config: &Config) -> Option<String> {
    let chosen = load().filter(|c| !config.is_raw_language(Some(c)));
    pick(chosen, || detected(config))
}

/// Precedence: a choice wins over what is detected.
fn pick(chosen: Choice, detected: impl FnOnce() -> Option<String>) -> Option<String> {
    chosen.or_else(detected)
}

/// How the words are decoded in VAD for a chosen language.
#[derive(Clone)]
pub struct Route {
    /// The language of the words (`None`: the server detects it): for the
    /// hint and the text filters.
    pub language: Option<String>,
    /// The word decoder: every utterance in every mode but IPA dictation's
    /// typed text.
    pub words: Arc<WhisperClient>,
    /// Live preview decoding of the words, when continuous.
    pub continuous: Option<crate::continuous::ContinuousSpec>,
}

impl std::fmt::Debug for Route {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Route")
            .field("language", &self.language)
            .finish()
    }
}

/// A raw (non-word) language's decoder and live preview.
#[derive(Clone)]
pub struct RawRoute {
    pub client: Arc<WhisperClient>,
    pub continuous: Option<crate::continuous::ContinuousSpec>,
}

/// Builds the [`Route`] for a chosen language, from the config.
#[derive(Clone)]
pub struct Router {
    config: Config,
    /// The language when nothing is chosen (keyboard layout at VAD start,
    /// else the configured one).
    detected: Option<String>,
    names: Names,
    codes: Vec<String>,
}

impl Router {
    pub fn new(config: &Config, detected: Option<String>) -> Self {
        Self {
            names: Names::new(&config.language_servers),
            codes: codes(&config.language_servers),
            config: config.clone(),
            detected,
        }
    }

    pub fn names(&self) -> &Names {
        &self.names
    }

    pub fn codes(&self) -> &[String] {
        &self.codes
    }

    /// Whether `code` is a raw (non-word) language: a mode, not a language.
    pub fn is_raw(&self, code: &str) -> bool {
        self.config.is_raw_language(Some(code))
    }

    /// How the words are decoded with `chosen` (a raw language counts as
    /// nothing chosen: it is IPA mode's business).
    pub fn route(&self, chosen: Option<&str>) -> Route {
        let chosen = chosen.filter(|c| !self.is_raw(c));
        let language =
            pick(chosen.map(str::to_string), || self.detected.clone()).filter(|l| !self.is_raw(l));
        let words = Arc::new(self.config.whisper_client(language.as_deref()));
        let continuous = self.spec(language.as_deref(), false);
        Route {
            language,
            words,
            continuous,
        }
    }

    /// The raw language `code`'s decoder (IPA mode), if `language_servers`
    /// has it with `raw_text = true`.
    pub fn raw(&self, code: &str) -> Option<RawRoute> {
        self.is_raw(code).then(|| RawRoute {
            client: Arc::new(self.config.whisper_client(Some(code))),
            continuous: self.spec(Some(code), true),
        })
    }

    fn spec(&self, language: Option<&str>, raw: bool) -> Option<crate::continuous::ContinuousSpec> {
        (self.config.live_decoding == crate::config::LiveDecoding::Continuous).then(|| {
            let (server, model) = self.config.resolve_server(language);
            crate::continuous::ContinuousSpec {
                server_url: server.to_string(),
                api_key: self.config.api_key.clone(),
                model,
                language: if raw {
                    None
                } else {
                    language.map(str::to_string)
                },
                context: if raw {
                    None
                } else {
                    self.config.prompt.clone()
                },
                rollback_words: self.config.live_rollback_words,
                min_step_ms: self.config.min_step_ms(),
            }
        })
    }
}

/// How a choice reads in logs and feedback.
pub fn label(choice: Option<&str>) -> &str {
    choice.unwrap_or(AUTO)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ipa_config() -> Config {
        let mut config = Config::new().unwrap();
        config.language_servers.insert(
            "ipa".into(),
            LanguageServer {
                server: url::Url::parse("http://localhost:30193/").unwrap(),
                model: None,
                raw_text: true,
                names: vec!["sounds".into()],
            },
        );
        config
    }

    fn router() -> Router {
        Router::new(&ipa_config(), Some("en".into()))
    }

    fn dictation(s: &str) -> Option<Request> {
        let r = router();
        dictation_request(s, r.names(), r.codes())
    }

    fn command(s: &str) -> Option<Request> {
        let r = router();
        command_request(s, r.names(), r.codes())
    }

    fn set(code: &str) -> Option<Request> {
        Some(Request::Set(Some(code.into())))
    }

    #[test]
    fn spoken_names_tolerate_asr_spellings() {
        for said in [
            "set language ipa",
            "Set language IPA.",
            "set language I.P.A.",
            "Set language: Ipa",
            "set language i p a",
            "set the language to phonetic",
            "Set languages, IPA!",
            "set language sounds",
        ] {
            assert_eq!(dictation(said), set("ipa"), "{said}");
        }
        assert_eq!(dictation("Set language English."), set("en"));
        assert_eq!(dictation("set language norsk"), set("no"));
        assert_eq!(dictation("set language Norwegian"), set("no"));
        assert_eq!(dictation("set language auto"), Some(Request::Set(None)));
        assert_eq!(
            dictation("set language keyboard layout"),
            Some(Request::Set(None))
        );
    }

    #[test]
    fn set_language_with_an_unknown_name_is_still_a_request() {
        assert_eq!(
            dictation("Set language Klingon."),
            Some(Request::Unknown("klingon".into()))
        );
        assert_eq!(
            dictation("set language"),
            Some(Request::Unknown(String::new()))
        );
    }

    #[test]
    fn dictation_only_takes_the_set_language_prefix() {
        assert_eq!(dictation("English is a language"), None);
        assert_eq!(dictation("IPA"), None);
        assert_eq!(dictation("please set language english"), None);
        assert_eq!(dictation("config ipa"), None);
        assert_eq!(
            dictation("set languages aside"),
            Some(Request::Unknown("aside".into()))
        );
    }

    #[test]
    fn command_mode_takes_config_set_language_and_bare_names() {
        assert_eq!(command("config ipa"), set("ipa"));
        assert_eq!(command("Config IPA."), set("ipa"));
        assert_eq!(command("set language english"), set("en"));
        assert_eq!(command("English."), set("en"));
        assert_eq!(command("IPA"), set("ipa"));
        assert_eq!(command("I.P.A."), set("ipa"));
        assert_eq!(command("norwegian"), set("no"));
        assert_eq!(command("config auto"), Some(Request::Set(None)));
        assert_eq!(
            command("config klingon"),
            Some(Request::Unknown("klingon".into()))
        );
        // Codes and auto words are not names on their own.
        assert_eq!(command("no"), None);
        assert_eq!(command("default"), None);
        assert_eq!(command("open the browser"), None);
        assert_eq!(command("config"), None);
    }

    #[test]
    fn codes_count_after_set_language() {
        assert_eq!(dictation("set language no"), set("no"));
        assert_eq!(dictation("set language EN"), set("en"));
    }

    #[test]
    fn a_choice_wins_over_the_keyboard() {
        assert_eq!(
            pick(Some("ipa".into()), || Some("no".into())),
            Some("ipa".into())
        );
        assert_eq!(pick(None, || Some("no".into())), Some("no".into()));
        assert_eq!(pick(None, || None), None);
    }

    #[test]
    fn state_round_trips_and_auto_is_none() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub/language");
        assert_eq!(load_from(&path), None, "no file: auto");
        save_to(&path, Some("ipa")).unwrap();
        assert_eq!(load_from(&path), Some("ipa".into()));
        save_to(&path, None).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "auto\n");
        assert_eq!(load_from(&path), None);
    }

    #[test]
    fn route_raw_language_is_a_mode_not_a_word_language() {
        let r = router();
        // IPA chosen: the words stay on the detected language.
        let route = r.route(Some("ipa"));
        assert_eq!(route.language.as_deref(), Some("en"));
        assert!(r.is_raw("ipa"));
        assert!(r.raw("ipa").is_some());
        assert!(r.raw("en").is_none());

        // A language without a server of its own: the default server, with
        // the language as its hint.
        assert_eq!(r.route(Some("no")).language.as_deref(), Some("no"));
        // Nothing chosen: the detected language.
        assert_eq!(r.route(None).language.as_deref(), Some("en"));
    }

    #[test]
    fn raw_live_preview_goes_to_the_raw_server() {
        let mut config = ipa_config();
        config.live_decoding = crate::config::LiveDecoding::Continuous;
        let r = Router::new(&config, None);
        let spec = r.raw("ipa").unwrap().continuous.unwrap();
        assert_eq!(spec.server_url, "http://localhost:30193/");
        assert_eq!(spec.language, None);
        assert_eq!(spec.context, None);
        let spec = r.route(Some("en")).continuous.unwrap();
        assert_eq!(spec.server_url, config.whisper_server.to_string());
        assert_eq!(spec.language.as_deref(), Some("en"));
    }

    #[test]
    fn parse_arg_accepts_codes_names_and_auto() {
        let config = ipa_config();
        assert_eq!(parse_arg("ipa", &config), Some(Some("ipa".into())));
        assert_eq!(parse_arg("English", &config), Some(Some("en".into())));
        assert_eq!(parse_arg("no", &config), Some(Some("no".into())));
        assert_eq!(parse_arg("auto", &config), Some(None));
        assert_eq!(parse_arg("klingon", &config), None);
    }
}
