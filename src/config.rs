use crate::desktop::TypingMode;
use crate::text_filters::TextFilters;
use anyhow::{Context, Result};
use directories::ProjectDirs;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use url::Url;

/// Only absence means an optional config file is unset. Corrupt text and I/O
/// failures must remain visible instead of silently selecting another profile.
fn read_optional_config(path: &Path) -> Result<Option<String>> {
    match fs::read_to_string(path) {
        Ok(value) => Ok(Some(value)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("Failed to read {}", path.display())),
    }
}

fn default_filter_silence_artifacts() -> bool {
    true
}

fn default_speech_check_overlap_ms() -> u64 {
    3000
}

fn default_server() -> Url {
    Url::parse("http://127.0.0.1:8178").expect("Default server URL is valid")
}

fn default_device() -> String {
    "default".to_string()
}

fn default_speech_threshold() -> f32 {
    0.5
}

fn default_min_speech_duration_ms() -> u64 {
    300
}

fn default_max_silence_duration_ms() -> u64 {
    1200
}

fn default_pre_speech_buffer_ms() -> u64 {
    500
}

fn default_duck_enabled() -> bool {
    false
}

fn default_duck_percent() -> u8 {
    50
}

fn default_auto_gain() -> bool {
    true
}

fn default_min_mean_probability() -> f32 {
    0.4
}

fn default_auto_enter() -> bool {
    true
}

fn default_restore_focus() -> bool {
    true
}

fn default_progressive_typing() -> bool {
    false
}

fn default_bash_terminal() -> bool {
    true
}

fn default_decide_timeouts() -> bool {
    true
}

fn default_subtitle_modes() -> Vec<crate::subtitles::Mode> {
    crate::subtitles::Mode::ALL.to_vec()
}

fn default_cue_volume() -> u8 {
    100
}

fn default_final_correction() -> bool {
    true
}

/// Largest accepted `live_min_step_ms`: longer steps would leave the ghost
/// without updates for most of an utterance.
pub const MAX_LIVE_MIN_STEP_MS: u64 = 5_000;

/// When the ears stream's last partial may stand in for its `final`
/// (`final_correction = false`, VAD ghost mode).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum FinalFromPartial {
    /// Always wait for the stream's `final`.
    #[default]
    Off,
    /// When the last partial decoded the audio up to the end of speech.
    Covered,
    /// Also when it stopped changing before the end of speech and the
    /// stream kept pace long enough after it to have decoded the end
    /// unchanged.
    Settled,
}

/// How the live ghost preview decodes a growing recording.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum LiveDecoding {
    /// Re-transcribe the whole clip on every tick. Works with any server.
    #[default]
    Repeat,
    /// Qwen3-ASR on vLLM: cached encoder windows plus the settled transcript
    /// as a forced prefix, so each tick costs about the same. Falls back to
    /// `repeat` when the server does not support it.
    Continuous,
}

fn default_save_to_clipboard() -> bool {
    false
}

/// Language-specific ASR server override
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LanguageServer {
    /// ASR server URL for this language
    pub server: Url,
    /// Model name to send with requests (optional)
    pub model: Option<String>,
    /// The server's output is not words (e.g. IPA phones from zipa-stream):
    /// it is typed as it comes, past every word fix (`auto_correction`,
    /// `filter_silence_artifacts`, `text_filters`, command rewriting), and
    /// in VAD the default server still hears each utterance for the mode
    /// words and commands ([`crate::language`]). Default: false.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub raw_text: bool,
    /// More spoken names for this language, for "set language <name>"
    /// (the built-in ones are in [`crate::language`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub names: Vec<String>,
}

/// VAD (Voice Activity Detection) configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VadSettings {
    /// Speech probability threshold (0.0-1.0, default: 0.5)
    /// Higher = fewer false positives, lower = more sensitive
    #[serde(default = "default_speech_threshold")]
    pub speech_threshold: f32,
    /// Minimum speech duration in ms before segment starts (default: 300)
    #[serde(default = "default_min_speech_duration_ms")]
    pub min_speech_duration_ms: u64,
    /// Maximum silence duration in ms before segment ends (default: 1200)
    #[serde(default = "default_max_silence_duration_ms")]
    pub max_silence_duration_ms: u64,
    /// Pre-speech replay buffer in ms (default: 500)
    /// Keeps recent audio so utterance onsets are not clipped
    #[serde(default = "default_pre_speech_buffer_ms")]
    pub pre_speech_buffer_ms: u64,
    /// Enable volume ducking when speech is detected (default: false)
    /// Lowers the system audio sink while you talk, restores when you stop.
    #[serde(default = "default_duck_enabled")]
    pub duck_enabled: bool,
    /// Volume reduction percent when ducking (0-100, default: 50)
    /// 50 = halve current volume; 100 = mute
    #[serde(default = "default_duck_percent")]
    pub duck_percent: u8,
    /// Seconds without speech after which every mode but mute (red) and
    /// an open decision fades to idle (white). 0 never fades. Default: 120.
    #[serde(default = "default_idle_after_s")]
    pub idle_after_s: u64,
    /// Ghost completion in VAD mode (default: false): show the transcript
    /// as inline ghost text while you speak and commit it when the utterance
    /// ends. Applies to the TUI's VAD and to `ears vad`; `ears ghost` always
    /// uses it. Colours come from `[ghost]`.
    #[serde(default)]
    pub ghost: bool,
    /// Probability below which speech that has started counts as silence
    /// (hysteresis). Unset: `speech_threshold - 0.15`. Lower keeps soft
    /// mid-sentence speech in the segment; it must stay below
    /// `speech_threshold`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_threshold: Option<f32>,
    /// Level quiet speech up to a steady volume before detection and
    /// transcription (default: true). The level is measured on speech only
    /// and capped at +12 dB, so silence is never boosted into noise.
    #[serde(default = "default_auto_gain")]
    pub auto_gain: bool,
    /// Drop a segment whose mean speech probability is below this
    /// (default: 0.4): coughs, clicks and music that barely passed the
    /// gate, which the ASR model would otherwise turn into words. 0 disables.
    #[serde(default = "default_min_mean_probability")]
    pub min_mean_probability: f32,
    /// End an utterance after this much silence (ms) when the live
    /// transcript ends in a key command such as "... over" (default: 400).
    /// Needs the live ears stream; 0 waits `max_silence_duration_ms`.
    #[serde(default = "default_command_silence_ms")]
    pub command_silence_ms: u64,
    /// End an utterance after this much silence (ms) when the live
    /// transcript sounds finished: a sentence ends, and not on "and", "the"
    /// or "uh" (default: 700). 0 waits `max_silence_duration_ms`.
    #[serde(default = "default_finished_silence_ms")]
    pub finished_silence_ms: u64,
    /// End an utterance after this much silence (ms) when the live
    /// transcript is exactly a whole command of the current mode (an action
    /// in command mode; "enter", "ears off" in dictation) that does not
    /// start a longer one (default: 150). 0 falls back to
    /// `command_silence_ms`.
    #[serde(default = "default_exact_silence_ms")]
    pub exact_silence_ms: u64,
    /// End an utterance after this much silence (ms) when the live
    /// transcript sounds finished (as for `finished_silence_ms`) and has
    /// settled: the stream heard at least 250 ms of the silence without
    /// changing it. Shorter than `finished_silence_ms` to take effect
    /// (default: 0, off). The log says "(Finished, settled)" when it ended
    /// one, and "Pause of N ms ... speech went on" for each pause that read
    /// finished but was not the end, so the value can be chosen on data.
    #[serde(default)]
    pub early_finish_ms: u64,
}

fn default_command_silence_ms() -> u64 {
    400
}

fn default_exact_silence_ms() -> u64 {
    150
}

fn default_finished_silence_ms() -> u64 {
    700
}

impl Default for VadSettings {
    fn default() -> Self {
        Self {
            speech_threshold: default_speech_threshold(),
            min_speech_duration_ms: default_min_speech_duration_ms(),
            max_silence_duration_ms: default_max_silence_duration_ms(),
            pre_speech_buffer_ms: default_pre_speech_buffer_ms(),
            duck_enabled: default_duck_enabled(),
            duck_percent: default_duck_percent(),
            ghost: false,
            end_threshold: None,
            auto_gain: default_auto_gain(),
            min_mean_probability: default_min_mean_probability(),
            command_silence_ms: default_command_silence_ms(),
            finished_silence_ms: default_finished_silence_ms(),
            exact_silence_ms: default_exact_silence_ms(),
            early_finish_ms: 0,
            idle_after_s: default_idle_after_s(),
        }
    }
}

fn default_idle_after_s() -> u64 {
    120
}

/// Configuration for the ears daemon
///
/// Loaded from `~/.config/ears/config.toml` (or `config.{profile}.toml`).
/// Environment variables override file values.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    /// Whisper server URL
    #[serde(rename = "server", default = "default_server")]
    pub whisper_server: Url,
    /// Audio input device name
    #[serde(default = "default_device")]
    pub device: String,
    /// Devices to try, in order, when `device` is not present in PipeWire,
    /// before PipeWire's default source (e.g. `["ears_aec_mic"]`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub device_fallbacks: Vec<String>,
    /// Language code for transcription (None = auto-detect)
    pub language: Option<String>,
    /// API key for authenticated ASR services (None = no auth)
    pub api_key: Option<String>,
    /// Model name for transcription (None = server default)
    pub model: Option<String>,
    /// Prompt for context biasing (entity names, acronyms, domain terms)
    /// Passed as the `prompt` field in the OpenAI transcription API.
    /// Example: "Soumith Chintala, Safetensors, vLLM, PyTorch"
    pub prompt: Option<String>,
    /// Suppress known whole-transcript silence hallucinations in HTTP transcription.
    #[serde(default = "default_filter_silence_artifacts")]
    pub filter_silence_artifacts: bool,
    /// Segments up to this long (ms) send the no-speech check (the second
    /// request that drops "Okay." heard in a click) together with the
    /// transcription instead of after it: a short utterance then waits for
    /// one round trip, not two. Longer audio rarely comes back short enough
    /// to need the check, so it stays serial there. 0 = always serial.
    /// Timing: "No-speech check took ... (overlapped|serial)" in debug.log.
    #[serde(default = "default_speech_check_overlap_ms")]
    pub speech_check_overlap_ms: u64,
    /// Text filters for transcription output
    #[serde(default)]
    pub text_filters: TextFilters,
    /// Text input method (auto/wtype/paste)
    #[serde(default)]
    pub typing_mode: TypingMode,
    /// Send Enter key after each transcription (default: true)
    #[serde(default = "default_auto_enter")]
    pub auto_enter: bool,
    /// Enable progressive typing in streaming mode (default: false)
    #[serde(default = "default_progressive_typing")]
    pub progressive_typing: bool,
    /// Save transcribed text to clipboard after each segment (default: false)
    #[serde(default = "default_save_to_clipboard")]
    pub save_to_clipboard: bool,
    /// Which window dictation goes to: the keyboard-focused one
    /// (`keyboard`, default) or the one under the mouse pointer (`mouse`,
    /// Hyprland: focused for the utterance). `ears focus-target` overrides
    /// it at runtime ([`crate::focus_target`]).
    #[serde(default)]
    pub focus_target: crate::focus_target::FocusTarget,
    /// With `focus_target = "mouse"`: give focus back to the window that
    /// had it once the utterance is delivered, unless focus moved meanwhile.
    #[serde(default = "default_restore_focus")]
    pub restore_focus: bool,
    /// Enable auto-correction for progressive typing (None = legacy behavior)
    #[serde(default)]
    pub auto_correction: Option<bool>,
    /// Enable bash mode: constrain ASR output to a shell grammar via the
    /// chat-completions endpoint (constrained decoding). When on, spoken
    /// commands are biased toward valid bash syntax. Default: false.
    #[serde(default)]
    pub bash_mode: bool,
    /// Custom guided grammar (GBNF) override. When None and `bash_mode` is on,
    /// the built-in bash grammar ([`Config::BASH_GRAMMAR`]) is used. Default: None.
    #[serde(default)]
    pub guided_grammar: Option<String>,
    /// VAD mode: decode under the bash grammar whenever speech starts while
    /// an Alacritty window at a shell prompt (bash, zsh, fish) is focused,
    /// and as plain dictation everywhere else. `bash_mode` overrides it
    /// (always on). Default: true.
    #[serde(default = "default_bash_terminal")]
    pub bash_terminal: bool,
    /// VAD: turn live subtitles on at start (`ears subtitles on|off` switches
    /// them while running; see [`crate::subtitles`]). Default: false.
    #[serde(default)]
    pub subtitles: bool,
    /// Modes subtitles show in: "standby" (white, also "idle" or "passive"),
    /// "dictation" (blue, orange, green; also "write"), "command" (yellow),
    /// "decide" (purple; also "decision" or "reply"). Mute (red) is never
    /// captioned. Default: all four.
    #[serde(default = "default_subtitle_modes")]
    pub subtitle_modes: Vec<crate::subtitles::Mode>,
    /// `ears decide --timeout`: honour an asker's timeout (a quick time
    /// event, its bar draining). Off: every decision waits for an answer.
    /// Default: true.
    #[serde(default = "default_decide_timeouts")]
    pub decide_timeouts: bool,
    /// Audio cue volume (0-100, default: 100)
    #[serde(default = "default_cue_volume")]
    pub cue_volume: u8,
    /// Language-specific ASR server overrides.
    /// Maps language codes (e.g. "no", "de") to server + optional model.
    /// When the detected keyboard language matches a key, that server is used
    /// instead of the default `server`.
    #[serde(default)]
    pub language_servers: HashMap<String, LanguageServer>,
    /// VAD settings
    #[serde(default)]
    pub vad: VadSettings,
    /// Live preview decoding (`repeat` or `continuous`). Default: repeat.
    #[serde(default)]
    pub live_decoding: LiveDecoding,
    /// Continuous live decoding: words at the end of the hypothesis that stay
    /// open to revision (the rest is frozen). Lower freezes sooner, higher
    /// corrects more. Default: 3.
    #[serde(default)]
    pub live_rollback_words: Option<usize>,
    /// Streaming (vLLM plugin) live decoding: least new audio, in ms, before
    /// the server decodes again. Default: the server's (150).
    #[serde(default)]
    pub live_min_step_ms: Option<u64>,
    /// Re-transcribe the whole recording for the committed text. When false
    /// and continuous live decoding is on, the committed text is the live
    /// hypothesis finished off in one more tick, which is faster: in
    /// push-to-talk one more decode forcing the settled text, in VAD ghost
    /// mode the ears stream's `final` (results of three words or fewer
    /// still get the full transcription and its no-speech check). Default:
    /// true.
    #[serde(default = "default_final_correction")]
    pub final_correction: bool,
    /// With `final_correction` off: commit the ears stream's last partial
    /// instead of waiting for its `final` (about 100 ms) when it already
    /// covers the end of speech: `covered` when it decoded the audio up to
    /// there, `settled` also when it stopped changing earlier and the stream
    /// kept pace. Its `final` is still awaited otherwise. Default: off.
    #[serde(default)]
    pub final_from_partial: FinalFromPartial,
    /// How ghost text looks, written into supported apps (`[ghost]`).
    #[serde(default)]
    pub ghost: crate::ghost_style::GhostStyle,
    /// Spoken commands in VAD mode (`[commands]`).
    #[serde(default)]
    pub commands: crate::commands::VoiceCommands,
    /// Vision mode: pointing at the screen by voice with SAM 3 (`[vision]`).
    #[serde(default)]
    pub vision: crate::vision::VisionConfig,
    /// Dropping agents' `say` lines the mic picked up (`[say_echo]`).
    #[serde(default)]
    pub say_echo: crate::say_echo::SayEchoConfig,
    /// Compensating scaffolding (`[cs]`, RFC 0002). Left out of a saved
    /// config while it holds only defaults.
    #[serde(default, skip_serializing_if = "CsConfig::is_default")]
    pub cs: CsConfig,
    /// Configuration directory (computed, not stored)
    #[serde(skip)]
    pub config_dir: PathBuf,
    /// Active profile name used to load this config (None = default config.toml)
    #[serde(skip)]
    pub active_profile: Option<String>,
    /// State directory (computed, not stored)
    #[serde(skip)]
    pub state_dir: PathBuf,
}

/// `[cs]`: compensating scaffolding (RFC 0002).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CsConfig {
    /// In command mode and standby, pass the phrases that mode listens for
    /// to the ASR as context (see [`crate::cs::context`]). Never in
    /// dictation. Measured in `experiments/cs-context/`.
    #[serde(default = "default_cs_context")]
    pub context: bool,
    /// Longest context, in characters; whole phrases only, in priority order.
    #[serde(default = "default_cs_context_chars")]
    pub context_chars: usize,
    /// Keep the utterance journal for `ears cs mine` (see
    /// [`crate::cs::mine`] and docs/CS_MINING.md). Default: false.
    #[serde(default)]
    pub journal: bool,
    /// Rotate the journal past this size, in KiB (one old file is kept).
    /// Default: 1024.
    #[serde(default = "default_cs_journal_max_kb")]
    pub journal_max_kb: u64,
    /// Drop journal lines older than this many days. Default: 30.
    #[serde(default = "default_cs_journal_max_days")]
    pub journal_max_days: u64,
    /// `ears cs mine`: an unmatched utterance pairs with a matched one at
    /// most this many seconds later. Default: 6.
    #[serde(default = "default_cs_mine_window_s")]
    pub mine_window_s: f64,
    /// `ears cs mine`: least evidence for a proposal. Default: 2.
    #[serde(default = "default_cs_mine_min_count")]
    pub mine_min_count: u32,
    /// Most phonetic distance (0 same sound, 1 unrelated) between what was
    /// heard and the phrase it is taken for: `ears cs mine` pairs no
    /// further apart, and the journal keeps no unmatched standby speech
    /// further from every standby phrase. Default: 0.35.
    #[serde(default = "default_cs_mine_max_distance")]
    pub mine_max_distance: f32,
}

impl CsConfig {
    /// All defaults: nothing to save.
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

fn default_cs_journal_max_kb() -> u64 {
    1024
}

fn default_cs_journal_max_days() -> u64 {
    30
}

fn default_cs_mine_window_s() -> f64 {
    6.0
}

fn default_cs_mine_min_count() -> u32 {
    2
}

fn default_cs_mine_max_distance() -> f32 {
    0.35
}

impl Default for CsConfig {
    fn default() -> Self {
        Self {
            context: default_cs_context(),
            context_chars: default_cs_context_chars(),
            journal: false,
            journal_max_kb: default_cs_journal_max_kb(),
            journal_max_days: default_cs_journal_max_days(),
            mine_window_s: default_cs_mine_window_s(),
            mine_min_count: default_cs_mine_min_count(),
            mine_max_distance: default_cs_mine_max_distance(),
        }
    }
}

fn default_cs_context() -> bool {
    true
}

fn default_cs_context_chars() -> usize {
    crate::cs::context::DEFAULT_CAP
}

impl Config {
    /// Compute config and state directory paths
    fn computed_dirs() -> Result<(PathBuf, PathBuf)> {
        let project_dirs = ProjectDirs::from("com", "heiervang", "ears")
            .context("Failed to determine project directories")?;
        let config_dir = project_dirs.config_dir().to_path_buf();
        let state_dir = std::env::var("XDG_RUNTIME_DIR")
            .map(|p| PathBuf::from(p).join("ears"))
            .unwrap_or_else(|_| project_dirs.cache_dir().join("run"));
        Ok((config_dir, state_dir))
    }

    /// State directory without loading any config (for `ears prompt`).
    pub fn state_dir_path() -> Result<PathBuf> {
        Ok(Self::computed_dirs()?.1)
    }

    /// Get config file path for a given profile
    fn config_file_path(config_dir: &Path, profile: Option<&str>) -> PathBuf {
        match profile {
            Some(name) => config_dir.join(format!("config.{}.toml", name)),
            None => config_dir.join("config.toml"),
        }
    }

    /// Create a new Config with default values
    pub fn new() -> Result<Self> {
        let (config_dir, state_dir) = Self::computed_dirs()?;
        Ok(Self {
            whisper_server: default_server(),
            device: default_device(),
            device_fallbacks: Vec::new(),
            language: None,
            api_key: None,
            model: None,
            prompt: None,
            filter_silence_artifacts: true,
            speech_check_overlap_ms: default_speech_check_overlap_ms(),
            text_filters: TextFilters::new(),
            typing_mode: TypingMode::default(),
            auto_enter: true,
            progressive_typing: false,
            save_to_clipboard: false,
            focus_target: Default::default(),
            restore_focus: true,
            auto_correction: None,
            bash_mode: false,
            guided_grammar: None,
            bash_terminal: default_bash_terminal(),
            subtitles: false,
            subtitle_modes: default_subtitle_modes(),
            decide_timeouts: default_decide_timeouts(),
            cue_volume: default_cue_volume(),
            language_servers: HashMap::new(),
            vad: VadSettings::default(),
            live_decoding: LiveDecoding::default(),
            vision: Default::default(),
            say_echo: Default::default(),
            cs: Default::default(),
            live_rollback_words: None,
            live_min_step_ms: None,
            final_correction: default_final_correction(),
            final_from_partial: FinalFromPartial::default(),
            ghost: Default::default(),
            commands: Default::default(),
            config_dir,
            active_profile: None,
            state_dir,
        })
    }

    /// Load a profile, preserving the legacy fallback to defaults on load errors.
    /// Failure to construct those defaults is an error, never a panic.
    pub fn load_profile_or_defaults(profile: Option<&str>) -> Result<Self> {
        Self::load_profile(profile).or_else(|error| {
            eprintln!("Warning: Failed to load config: {error:#}");
            Self::new().context("Failed to create fallback configuration")
        })
    }

    /// Load configuration with an optional profile name
    ///
    /// Priority: env vars > config file > defaults
    ///
    /// Profile resolution: `profile` arg > `EARS_PROFILE` env var > default.
    /// An explicit empty profile selects config.toml, bypassing saved selections.
    pub fn load_profile(profile: Option<&str>) -> Result<Self> {
        let (config_dir, state_dir) = Self::computed_dirs()?;
        fs::create_dir_all(&config_dir).context("Failed to create config directory")?;

        // Read only the source selected by precedence. An explicit CLI/env
        // profile must not depend on an unreadable saved profile file.
        let profile_name = match profile {
            Some(name) => (!name.is_empty()).then(|| name.to_string()),
            None => {
                let env_profile = match std::env::var("EARS_PROFILE") {
                    Ok(name) => Some(name).filter(|s| !s.trim().is_empty()),
                    Err(std::env::VarError::NotPresent) => None,
                    Err(error) => return Err(error).context("Invalid EARS_PROFILE"),
                };
                match env_profile {
                    Some(name) => Some(name),
                    None => read_optional_config(&config_dir.join("profile"))?
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty()),
                }
            }
        };

        let config_file = Self::config_file_path(&config_dir, profile_name.as_deref());

        let mut config = if let Some(content) = read_optional_config(&config_file)? {
            toml::from_str(&content)
                .with_context(|| format!("Failed to parse {}", config_file.display()))?
        } else if profile_name.is_some() {
            anyhow::bail!("Profile config not found: {}", config_file.display());
        } else {
            // No config.toml — try migrating old files or use defaults
            Self::migrate_old_files(&config_dir)?
        };

        config.config_dir = config_dir;
        config.active_profile = profile_name;
        config.state_dir = state_dir;

        // Apply env var overrides (highest priority)
        config.apply_env_overrides()?;

        // Warn about a common cloud-config mistake: appending /v1 to the server
        // URL. ears adds /v1/audio/transcriptions itself.
        if config.server_has_redundant_v1() {
            tracing::warn!(
                "Server URL '{}' ends in /v1; ears appends /v1/audio/transcriptions itself, \
                 so requests will hit a doubled /v1/v1 path. Drop the trailing /v1.",
                config.whisper_server
            );
        }

        // Ensure state directory exists
        fs::create_dir_all(&config.state_dir).context("Failed to create state directory")?;

        Ok(config)
    }

    /// Load configuration (default profile)
    pub fn load() -> Result<Self> {
        Self::load_profile(None)
    }

    /// Apply environment variable overrides
    fn apply_env_overrides(&mut self) -> Result<()> {
        if let Ok(server) = std::env::var("EARS_SERVER") {
            self.whisper_server = Url::parse(&server)
                .with_context(|| format!("Invalid EARS_SERVER URL: {}", server))?;
        }
        if let Ok(device) = std::env::var("EARS_DEVICE") {
            let device = device.trim().to_string();
            if !device.is_empty() {
                self.device = device;
            }
        }
        if let Ok(language) = std::env::var("EARS_LANGUAGE") {
            let language = language.trim();
            self.language = if language.is_empty() {
                None
            } else {
                Some(language.to_string())
            };
        }
        if let Ok(api_key) = std::env::var("EARS_API_KEY") {
            let api_key = api_key.trim().to_string();
            self.api_key = if api_key.is_empty() {
                None
            } else {
                Some(api_key)
            };
        }
        if let Ok(model) = std::env::var("EARS_MODEL") {
            let model = model.trim().to_string();
            self.model = if model.is_empty() { None } else { Some(model) };
        }
        if let Ok(prompt) = std::env::var("EARS_PROMPT") {
            let prompt = prompt.trim().to_string();
            self.prompt = if prompt.is_empty() {
                None
            } else {
                Some(prompt)
            };
        }
        Ok(())
    }

    /// Migrate from old multi-file config to config.toml
    fn migrate_old_files(config_dir: &Path) -> Result<Self> {
        let mut config = Self {
            whisper_server: default_server(),
            device: default_device(),
            device_fallbacks: Vec::new(),
            language: None,
            api_key: None,
            model: None,
            prompt: None,
            filter_silence_artifacts: true,
            speech_check_overlap_ms: default_speech_check_overlap_ms(),
            text_filters: TextFilters::new(),
            typing_mode: TypingMode::default(),
            auto_enter: true,
            progressive_typing: false,
            save_to_clipboard: false,
            focus_target: Default::default(),
            restore_focus: true,
            auto_correction: None,
            bash_mode: false,
            guided_grammar: None,
            bash_terminal: default_bash_terminal(),
            subtitles: false,
            subtitle_modes: default_subtitle_modes(),
            decide_timeouts: default_decide_timeouts(),
            cue_volume: default_cue_volume(),
            language_servers: HashMap::new(),
            vad: VadSettings::default(),
            live_decoding: LiveDecoding::default(),
            vision: Default::default(),
            say_echo: Default::default(),
            cs: Default::default(),
            live_rollback_words: None,
            live_min_step_ms: None,
            final_correction: default_final_correction(),
            final_from_partial: FinalFromPartial::default(),
            ghost: Default::default(),
            commands: Default::default(),
            config_dir: PathBuf::new(),
            active_profile: None,
            state_dir: PathBuf::new(),
        };

        let mut migrated_any = false;

        if let Some(s) = read_optional_config(&config_dir.join("server"))? {
            config.whisper_server = Url::parse(s.trim()).context("Invalid legacy server URL")?;
            migrated_any = true;
        }
        if let Some(s) = read_optional_config(&config_dir.join("device"))? {
            let d = s.trim().to_string();
            if !d.is_empty() {
                config.device = d;
                migrated_any = true;
            }
        }
        if let Some(s) = read_optional_config(&config_dir.join("language"))? {
            let l = s.trim().to_string();
            if !l.is_empty() {
                config.language = Some(l);
                migrated_any = true;
            }
        }
        if let Some(s) = read_optional_config(&config_dir.join("api_key"))? {
            let k = s.trim().to_string();
            if !k.is_empty() {
                config.api_key = Some(k);
                migrated_any = true;
            }
        }
        if let Some(s) = read_optional_config(&config_dir.join("model"))? {
            let m = s.trim().to_string();
            if !m.is_empty() {
                config.model = Some(m);
                migrated_any = true;
            }
        }
        if let Some(s) = read_optional_config(&config_dir.join("text_filters.json"))? {
            config.text_filters =
                serde_json::from_str(&s).context("Invalid legacy text_filters.json")?;
            migrated_any = true;
        }

        // Write migrated config as config.toml
        if migrated_any {
            let toml_path = config_dir.join("config.toml");
            use std::io::Write;
            let toml_str =
                toml::to_string_pretty(&config).context("Failed to serialize migrated config")?;
            let mut output = tempfile::Builder::new()
                .prefix(".config-migrate-")
                .tempfile_in(config_dir)
                .context("Failed to create migrated config")?;
            output
                .write_all(toml_str.as_bytes())
                .context("Failed to write migrated config")?;
            output.persist_noclobber(&toml_path).with_context(|| {
                format!("Failed to persist migrated config {}", toml_path.display())
            })?;
            tracing::info!("Migrated old config files to {}", toml_path.display());
            eprintln!("Migrated config to {}", toml_path.display());
        }

        Ok(config)
    }

    /// List available profile names by scanning config.*.toml files
    pub fn list_profiles() -> Result<Vec<String>> {
        let (config_dir, _) = Self::computed_dirs()?;
        let mut profiles = Vec::new();
        let entries = match fs::read_dir(&config_dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(profiles),
            Err(error) => return Err(error).context("Failed to list profile directory"),
        };
        for entry in entries {
            let entry = entry.context("Failed to read profile directory entry")?;
            let name = entry.file_name().to_string_lossy().to_string();
            if let Some(profile) = name
                .strip_prefix("config.")
                .and_then(|s| s.strip_suffix(".toml"))
            {
                profiles.push(profile.to_string());
            }
        }
        profiles.sort();
        Ok(profiles)
    }

    /// Get the currently persisted default profile name
    pub fn get_default_profile() -> Result<Option<String>> {
        let (config_dir, _) = Self::computed_dirs()?;
        let profile_file = config_dir.join("profile");
        Ok(read_optional_config(&profile_file)?
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty()))
    }

    /// Set the default profile (persists to ~/.config/ears/profile)
    pub fn set_default_profile(name: &str) -> Result<()> {
        let (config_dir, _) = Self::computed_dirs()?;
        fs::create_dir_all(&config_dir)?;

        if name == "default" || name.is_empty() {
            // Clear the profile
            let profile_file = config_dir.join("profile");
            if profile_file.exists() {
                fs::remove_file(&profile_file)?;
            }
            return Ok(());
        }

        // Validate that the profile config exists
        let config_file = config_dir.join(format!("config.{}.toml", name));
        if !config_file.exists() {
            anyhow::bail!(
                "Profile '{}' not found (expected {})",
                name,
                config_file.display()
            );
        }

        fs::write(config_dir.join("profile"), name)?;
        Ok(())
    }

    /// Save configuration to TOML file
    ///
    /// The file is written with `0600` permissions because it may contain a
    /// plaintext `api_key` for cloud ASR services.
    pub fn save(&self) -> Result<()> {
        fs::create_dir_all(&self.config_dir).context("Failed to create config directory")?;
        let config_file = Self::config_file_path(&self.config_dir, self.active_profile.as_deref());
        let toml_str = toml::to_string_pretty(self).context("Failed to serialize config")?;
        fs::write(&config_file, toml_str)
            .with_context(|| format!("Failed to write {}", config_file.display()))?;
        Self::restrict_permissions(&config_file);
        Ok(())
    }

    /// Restrict a config file to owner read/write only (`0600`).
    ///
    /// Config files can hold a plaintext `api_key`, so they should not be
    /// world- or group-readable. Best-effort: failures are logged, not fatal.
    #[cfg(unix)]
    fn restrict_permissions(path: &Path) {
        use std::os::unix::fs::PermissionsExt;
        if let Err(e) = fs::set_permissions(path, fs::Permissions::from_mode(0o600)) {
            tracing::warn!(
                "Failed to restrict permissions on {}: {}",
                path.display(),
                e
            );
        }
    }

    #[cfg(not(unix))]
    fn restrict_permissions(_path: &Path) {}

    /// Return the resolved config file path this instance reads/writes.
    pub fn config_file(&self) -> PathBuf {
        Self::config_file_path(&self.config_dir, self.active_profile.as_deref())
    }

    /// Built-in bash dictation grammar (GBNF), embedded at compile time.
    ///
    /// Constrains ASR output to valid bash syntax when [`Config::bash_mode`] is
    /// on and no custom [`Config::guided_grammar`] is set. See
    /// `grammars/bash.gbnf` for the grammar and the rationale behind the
    /// `scaffold` rule.
    pub const BASH_GRAMMAR: &'static str = include_str!("../grammars/bash.gbnf");

    /// Resolve the active guided grammar for constrained decoding.
    ///
    /// Returns `Some(grammar)` only when `bash_mode` is enabled (using the
    /// custom `guided_grammar` if set, otherwise the built-in bash grammar).
    /// Returns `None` when bash mode is off, which keeps ears on the plain
    /// transcription endpoint. Constrained decoding is therefore gated on
    /// `bash_mode`.
    pub fn active_grammar(&self) -> Option<String> {
        if !self.bash_mode {
            return None;
        }
        Some(
            self.guided_grammar
                .clone()
                .unwrap_or_else(|| Self::BASH_GRAMMAR.to_string()),
        )
    }

    /// Grammar for speech aimed at a shell prompt ([`Config::bash_terminal`]):
    /// the custom `guided_grammar` if set, else the built-in bash grammar.
    pub fn shell_grammar(&self) -> Option<String> {
        self.bash_terminal.then(|| {
            self.guided_grammar
                .clone()
                .unwrap_or_else(|| Self::BASH_GRAMMAR.to_string())
        })
    }

    /// Resolve effective auto-correction setting with backward compatibility.
    pub fn effective_auto_correction(&self) -> bool {
        self.auto_correction.unwrap_or(self.progressive_typing)
    }

    /// Save text filter settings (saves the full active config file)
    pub fn save_text_filters(&self) -> Result<()> {
        self.save()
    }

    /// Resolve the ASR server URL and model for a given language.
    ///
    /// If `language_servers` contains an entry for the language code, that
    /// server (and optional model) is returned. Otherwise falls back to the
    /// default `whisper_server` and `model`.
    pub fn resolve_server(&self, language: Option<&str>) -> (Url, Option<String>) {
        if let Some(lang) = language {
            if let Some(ls) = self.language_servers.get(lang) {
                tracing::debug!(
                    "Using language-specific server for '{}': {}",
                    lang,
                    ls.server
                );
                // A raw server is another kind of model: the default
                // (word ASR) model name means nothing to it.
                let model = if ls.raw_text {
                    ls.model.clone()
                } else {
                    ls.model.clone().or_else(|| self.model.clone())
                };
                return (ls.server.clone(), model);
            }
        }
        (self.whisper_server.clone(), self.model.clone())
    }

    /// Whether `language` routes to a server whose output is not words
    /// (`raw_text`).
    pub fn is_raw_language(&self, language: Option<&str>) -> bool {
        language
            .and_then(|l| self.language_servers.get(l))
            .is_some_and(|ls| ls.raw_text)
    }

    /// The transcription client for `language`: its server
    /// ([`Self::resolve_server`]) with the language hint, prompt and
    /// silence filter. A raw server gets none of those, which are for words.
    pub fn whisper_client(&self, language: Option<&str>) -> crate::whisper::WhisperClient {
        let (server, model) = self.resolve_server(language);
        let client = crate::whisper::WhisperClient::new(server.to_string())
            .with_api_key(self.api_key.clone())
            .with_model(model)
            .with_speech_check_overlap_ms(self.speech_check_overlap_ms);
        if self.is_raw_language(language) {
            client.with_silence_filter(false)
        } else {
            client
                .with_language(language.map(str::to_string))
                .with_silence_filter(self.filter_silence_artifacts)
                .with_prompt(self.prompt.clone())
        }
    }

    /// Returns true if the configured server URL path ends in a `/v1` segment.
    ///
    /// ears appends `/v1/audio/transcriptions` to the server URL itself, so a
    /// server that already ends in `/v1` (as some cloud provider docs present
    /// their base URL) produces a doubled `/v1/v1/audio/transcriptions` path
    /// that 404s. Used to surface a warning rather than silently rewriting the
    /// URL (which would break servers that legitimately live under `/v1`).
    pub fn server_has_redundant_v1(&self) -> bool {
        self.whisper_server
            .path()
            .trim_end_matches('/')
            .ends_with("/v1")
    }

    /// Words the continuous decoder leaves open to revision.
    pub fn rollback_words(&self) -> usize {
        self.live_rollback_words
            .unwrap_or(crate::continuous::DEFAULT_ROLLBACK_WORDS)
    }

    /// The streaming decode step, capped at [`MAX_LIVE_MIN_STEP_MS`].
    pub fn min_step_ms(&self) -> Option<u64> {
        self.live_min_step_ms.map(|ms| ms.min(MAX_LIVE_MIN_STEP_MS))
    }

    /// Validate the configuration
    #[allow(dead_code)]
    pub fn validate(&self) -> Result<()> {
        if !matches!(self.whisper_server.scheme(), "http" | "https") {
            anyhow::bail!(
                "Invalid server URL scheme: {} (must be http or https)",
                self.whisper_server.scheme()
            );
        }
        if self.whisper_server.host().is_none() {
            anyhow::bail!("Server URL must have a host");
        }
        if self.device.is_empty() {
            anyhow::bail!("Device name cannot be empty");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn setup_test_config() -> (Config, TempDir) {
        let temp_dir = TempDir::new().unwrap();
        let mut config = Config::new().unwrap();
        config.config_dir = temp_dir.path().to_path_buf();
        config.state_dir = temp_dir.path().join("state");
        (config, temp_dir)
    }

    #[test]
    fn test_new_config() {
        let config = Config::new().unwrap();
        assert_eq!(config.whisper_server.as_str(), "http://127.0.0.1:8178/");
    }

    #[test]
    fn test_save_and_load_toml() {
        let (mut config, _temp_dir) = setup_test_config();

        config.whisper_server = Url::parse("http://localhost:9000").unwrap();
        config.device = "test-device".to_string();
        config.model = Some("whisper-large-v3-turbo".to_string());

        config.save().unwrap();

        // Verify TOML file exists and can be parsed
        let toml_path = config.config_dir.join("config.toml");
        assert!(toml_path.exists());
        let content = fs::read_to_string(&toml_path).unwrap();
        let loaded: Config = toml::from_str(&content).unwrap();

        assert_eq!(loaded.whisper_server.as_str(), "http://localhost:9000/");
        assert_eq!(loaded.device, "test-device");
        assert_eq!(loaded.model, Some("whisper-large-v3-turbo".to_string()));
    }

    #[test]
    fn test_save_uses_active_profile_file() {
        let (mut config, _temp_dir) = setup_test_config();
        config.active_profile = Some("work".to_string());
        config.auto_enter = false;
        config.progressive_typing = true;
        config.auto_correction = Some(false);

        config.save().unwrap();

        let profile_path = config.config_dir.join("config.work.toml");
        let default_path = config.config_dir.join("config.toml");

        assert!(profile_path.exists());
        assert!(!default_path.exists());

        let content = fs::read_to_string(profile_path).unwrap();
        let loaded: Config = toml::from_str(&content).unwrap();
        assert!(!loaded.auto_enter);
        assert!(loaded.progressive_typing);
        assert_eq!(loaded.auto_correction, Some(false));
    }

    #[test]
    fn test_validate_valid_config() {
        let config = Config::new().unwrap();
        assert!(config.validate().is_ok());
        assert_eq!(
            config.rollback_words(),
            crate::continuous::DEFAULT_ROLLBACK_WORDS
        );
        assert_eq!(config.min_step_ms(), None);
    }

    #[test]
    fn test_validate_invalid_scheme() {
        let mut config = Config::new().unwrap();
        config.whisper_server = Url::parse("ftp://localhost:8178").unwrap();
        assert!(config.validate().is_err());
    }

    #[test]
    fn test_validate_empty_device() {
        let mut config = Config::new().unwrap();
        config.device = String::new();
        assert!(config.validate().is_err());
    }

    #[test]
    fn optional_config_distinguishes_absence_from_read_errors() {
        let root = TempDir::new().unwrap();
        let path = root.path().join("profile");
        assert!(read_optional_config(&path).unwrap().is_none());
        fs::create_dir(&path).unwrap();
        assert!(read_optional_config(&path).is_err());
        fs::remove_dir(&path).unwrap();
        fs::write(&path, [0xff]).unwrap();
        assert!(read_optional_config(&path).is_err());
    }

    #[test]
    fn migration_rejects_corrupt_or_unreadable_legacy_files() {
        for name in ["server", "text_filters.json", "device"] {
            let root = TempDir::new().unwrap();
            let path = root.path().join(name);
            if name == "device" {
                fs::create_dir(&path).unwrap();
            } else {
                fs::write(&path, "invalid legacy value").unwrap();
            }
            assert!(Config::migrate_old_files(root.path()).is_err());
            assert!(!root.path().join("config.toml").exists());
            assert!(path.exists());
        }
    }

    #[test]
    fn migration_does_not_claim_success_or_overwrite_existing_config() {
        let root = TempDir::new().unwrap();
        fs::write(root.path().join("device"), "legacy-device").unwrap();
        let target = root.path().join("config.toml");
        fs::write(&target, "existing config").unwrap();
        let error = Config::migrate_old_files(root.path()).unwrap_err();
        assert!(format!("{error:#}").contains("Failed to persist migrated config"));
        drop(error);
        assert_eq!(fs::read_to_string(&target).unwrap(), "existing config");
        assert_eq!(
            fs::read_to_string(root.path().join("device")).unwrap(),
            "legacy-device"
        );
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 2);
    }

    #[test]
    fn test_migration_from_old_files() {
        let temp_dir = TempDir::new().unwrap();
        let config_dir = temp_dir.path().to_path_buf();

        // Write old-style config files
        fs::write(config_dir.join("server"), "http://old-server:8080").unwrap();
        fs::write(config_dir.join("device"), "old-device").unwrap();
        fs::write(config_dir.join("language"), "no").unwrap();

        let config = Config::migrate_old_files(&config_dir).unwrap();

        assert_eq!(config.whisper_server.as_str(), "http://old-server:8080/");
        assert_eq!(config.device, "old-device");
        assert_eq!(config.language, Some("no".to_string()));

        // Verify config.toml was created
        assert!(config_dir.join("config.toml").exists());
    }

    #[test]
    fn test_toml_partial_config() {
        // Only some fields specified — others should use defaults
        let toml_str = r#"
server = "http://my-server:9000"
"#;
        let config: Config = toml::from_str(toml_str).unwrap();
        assert_eq!(config.whisper_server.as_str(), "http://my-server:9000/");
        assert_eq!(config.device, "default");
        assert!(config.language.is_none());
        assert!(config.model.is_none());
    }

    #[test]
    fn live_tuning_options_parse_and_step_is_capped() {
        let config: Config =
            toml::from_str("live_rollback_words = 1\nlive_min_step_ms = 60000\n").unwrap();
        assert_eq!(config.rollback_words(), 1);
        assert_eq!(config.min_step_ms(), Some(MAX_LIVE_MIN_STEP_MS));
    }

    #[test]
    #[serial_test::serial]
    fn test_env_overrides() {
        std::env::set_var("EARS_SERVER", "http://env-server:8080");
        std::env::set_var("EARS_DEVICE", "env-mic");
        std::env::set_var("EARS_MODEL", "env-model");

        let mut config = Config::new().unwrap();
        config.apply_env_overrides().unwrap();

        assert_eq!(config.whisper_server.as_str(), "http://env-server:8080/");
        assert_eq!(config.device, "env-mic");
        assert_eq!(config.model, Some("env-model".to_string()));

        std::env::remove_var("EARS_SERVER");
        std::env::remove_var("EARS_DEVICE");
        std::env::remove_var("EARS_MODEL");
    }

    #[test]
    #[serial_test::serial]
    fn test_env_invalid_url() {
        std::env::set_var("EARS_SERVER", "not-a-valid-url");

        let mut config = Config::new().unwrap();
        let result = config.apply_env_overrides();
        assert!(result.is_err());

        std::env::remove_var("EARS_SERVER");
    }

    #[test]
    fn test_toml_invalid_config() {
        let invalid_toml = r#"
server = [[[not valid toml
"#;
        let result: Result<Config, _> = toml::from_str(invalid_toml);
        assert!(result.is_err());
    }

    #[test]
    fn device_fallbacks_are_optional_and_survive_a_save() {
        let old: Config = toml::from_str("device = \"my-mic\"\n").unwrap();
        assert!(old.device_fallbacks.is_empty());
        assert!(!toml::to_string_pretty(&old)
            .unwrap()
            .contains("device_fallbacks"));

        let (mut config, _temp_dir) = setup_test_config();
        config.device_fallbacks = vec!["ears_aec_mic".into(), "second".into()];
        config.save().unwrap();
        let content = fs::read_to_string(config.config_dir.join("config.toml")).unwrap();
        let loaded: Config = toml::from_str(&content).unwrap();
        assert_eq!(loaded.device_fallbacks, ["ears_aec_mic", "second"]);
    }

    #[test]
    fn test_toml_unknown_fields_ignored() {
        let toml_str = r#"
server = "http://localhost:8080"
device = "my-mic"
some_unknown_field = "should be ignored"
another_unknown = 42
"#;
        let config: Config = toml::from_str(toml_str).unwrap();
        assert_eq!(config.whisper_server.as_str(), "http://localhost:8080/");
        assert_eq!(config.device, "my-mic");
    }

    #[test]
    fn test_vad_settings_defaults() {
        let vad = VadSettings::default();
        assert_eq!(vad.speech_threshold, 0.5);
        assert_eq!(vad.min_speech_duration_ms, 300);
        assert_eq!(vad.max_silence_duration_ms, 1200);
        assert_eq!(vad.pre_speech_buffer_ms, 500);
        assert!(!vad.ghost);
        assert_eq!(vad.end_threshold, None);
        assert!(vad.auto_gain);
        assert_eq!(vad.min_mean_probability, 0.4);
    }

    #[test]
    fn test_bash_grammar_embedded() {
        // The built-in grammar must be present and contain its load-bearing rules.
        assert!(!Config::BASH_GRAMMAR.trim().is_empty());
        assert!(Config::BASH_GRAMMAR.contains("root"));
        assert!(Config::BASH_GRAMMAR.contains("::="));
        // The scaffold rule is what keeps audio conditioning alive — guard it.
        assert!(Config::BASH_GRAMMAR.contains("<asr_text>"));
    }

    #[test]
    fn test_active_grammar_gated_on_bash_mode() {
        let mut config = Config::new().unwrap();

        // Off by default → no constrained decoding.
        assert!(config.active_grammar().is_none());

        // A custom grammar set but bash_mode off → still none.
        config.guided_grammar = Some("root ::= \"ls\"".to_string());
        assert!(config.active_grammar().is_none());

        // bash_mode on with a custom grammar → the custom grammar.
        config.bash_mode = true;
        assert_eq!(config.active_grammar().as_deref(), Some("root ::= \"ls\""));

        // bash_mode on without a custom grammar → the built-in bash grammar.
        config.guided_grammar = None;
        assert_eq!(
            config.active_grammar().as_deref(),
            Some(Config::BASH_GRAMMAR)
        );
    }

    #[test]
    fn test_bash_mode_roundtrips_toml() {
        let (mut config, _temp_dir) = setup_test_config();
        config.bash_mode = true;
        config.save().unwrap();

        let content = fs::read_to_string(config.config_dir.join("config.toml")).unwrap();
        let loaded: Config = toml::from_str(&content).unwrap();
        assert!(loaded.bash_mode);
    }

    #[test]
    fn test_effective_auto_correction() {
        let mut config = Config::new().unwrap();

        // When auto_correction is None, falls back to progressive_typing value
        config.auto_correction = None;
        config.progressive_typing = false;
        assert!(!config.effective_auto_correction());

        config.progressive_typing = true;
        assert!(config.effective_auto_correction());

        // When auto_correction is Some, uses that value regardless of progressive_typing
        config.auto_correction = Some(true);
        config.progressive_typing = false;
        assert!(config.effective_auto_correction());

        config.auto_correction = Some(false);
        config.progressive_typing = true;
        assert!(!config.effective_auto_correction());
    }

    #[test]
    fn test_config_file_path_with_profile() {
        let dir = PathBuf::from("/tmp/test-ears-config");
        let path = Config::config_file_path(&dir, Some("work"));
        assert_eq!(path, dir.join("config.work.toml"));
    }

    #[test]
    fn test_config_file_path_default() {
        let dir = PathBuf::from("/tmp/test-ears-config");
        let path = Config::config_file_path(&dir, None);
        assert_eq!(path, dir.join("config.toml"));
    }

    #[test]
    fn test_resolve_server_with_language_match() {
        let mut config = Config::new().unwrap();
        let no_url = Url::parse("http://192.168.8.170:30190/").unwrap();
        config.language_servers.insert(
            "no".to_string(),
            LanguageServer {
                server: no_url.clone(),
                model: Some("nb-asr-model".to_string()),
                raw_text: false,
                names: Vec::new(),
            },
        );

        let (server, model) = config.resolve_server(Some("no"));
        assert_eq!(server, no_url);
        assert_eq!(model, Some("nb-asr-model".to_string()));
    }

    #[test]
    fn test_resolve_server_fallback() {
        let config = Config::new().unwrap();

        // Unknown language falls back to default server
        let (server, model) = config.resolve_server(Some("de"));
        assert_eq!(server, config.whisper_server);
        assert_eq!(model, config.model);

        // No language falls back to default server
        let (server, model) = config.resolve_server(None);
        assert_eq!(server, config.whisper_server);
        assert_eq!(model, config.model);
    }

    #[test]
    #[cfg(unix)]
    fn test_save_restricts_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let (mut config, _temp_dir) = setup_test_config();
        config.api_key = Some("gsk_secret".to_string());
        config.save().unwrap();

        let mode = fs::metadata(config.config_file())
            .unwrap()
            .permissions()
            .mode();
        // Only the owner read/write bits should be set.
        assert_eq!(
            mode & 0o777,
            0o600,
            "config should be 0600, got {:o}",
            mode & 0o777
        );
    }

    #[test]
    fn test_server_has_redundant_v1() {
        let mut config = Config::new().unwrap();

        config.whisper_server = Url::parse("https://api.groq.com/openai/v1").unwrap();
        assert!(config.server_has_redundant_v1());

        config.whisper_server = Url::parse("https://api.groq.com/openai/v1/").unwrap();
        assert!(config.server_has_redundant_v1());

        // Correct Groq base — ears appends /v1/audio/transcriptions.
        config.whisper_server = Url::parse("https://api.groq.com/openai").unwrap();
        assert!(!config.server_has_redundant_v1());

        // Local server with no path.
        config.whisper_server = Url::parse("http://127.0.0.1:8178").unwrap();
        assert!(!config.server_has_redundant_v1());
    }

    #[test]
    fn test_resolve_server_inherits_default_model() {
        let mut config = Config::new().unwrap();
        config.model = Some("default-model".to_string());
        config.language_servers.insert(
            "no".to_string(),
            LanguageServer {
                server: Url::parse("http://localhost:9999/").unwrap(),
                model: None, // No model override
                raw_text: false,
                names: Vec::new(),
            },
        );

        let (_server, model) = config.resolve_server(Some("no"));
        // Should inherit the default model when language server has no model
        assert_eq!(model, Some("default-model".to_string()));
    }

    #[test]
    fn test_raw_language_server_parses_and_keeps_its_own_model() {
        let config: Config = toml::from_str(
            r#"
            model = "Qwen/Qwen3-ASR-1.7B"
            [language_servers.ipa]
            server = "http://localhost:30193/"
            raw_text = true
            names = ["phonemes"]
            "#,
        )
        .unwrap();
        let ipa = &config.language_servers["ipa"];
        assert!(ipa.raw_text);
        assert_eq!(ipa.names, vec!["phonemes".to_string()]);
        assert!(config.is_raw_language(Some("ipa")));
        assert!(!config.is_raw_language(Some("en")));
        assert!(!config.is_raw_language(None));
        let (server, model) = config.resolve_server(Some("ipa"));
        assert_eq!(server.as_str(), "http://localhost:30193/");
        assert_eq!(
            model, None,
            "the word model name is not sent to a raw server"
        );
    }
}
