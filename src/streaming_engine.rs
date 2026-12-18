//! Streaming transcription engine
//!
//! This module coordinates all components for real-time streaming transcription:
//! - Audio buffering
//! - VAD (Voice Activity Detection)
//! - Whisper transcription
//! - LocalAgreement policy
//! - Progressive typing

mod ghost;
use ghost::GhostState;

use crate::desktop::{TextInput, TypingMode};
use crate::progressive_typing::{ProgressiveTypingConfig, ProgressiveTypingEngine};
use crate::streaming::{AudioBuffer, LocalAgreementPolicy, StreamingConfig};
use crate::text_filters::TextFilters;
use crate::vad::{SpeechSegment, VadConfig, VadSegmentDetector};
use crate::whisper::WhisperClient;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;
use thiserror::Error;
use tokio::sync::mpsc;
use tracing::{debug, info, warn};

/// Errors that can occur in the streaming engine
#[derive(Error, Debug)]
pub enum StreamingEngineError {
    #[error("VAD error: {0}")]
    VadError(String),

    #[error("Transcription error: {0}")]
    TranscriptionError(String),

    #[error("Audio error: {0}")]
    AudioError(String),

    #[error("Progressive typing error: {0}")]
    ProgressiveTypingError(String),

    #[error("Engine not running")]
    NotRunning,
}

/// Events emitted by the streaming engine
#[derive(Debug, Clone, serde::Serialize)]
pub enum StreamingEvent {
    /// VAD detected probable speech (first frames above threshold, before min duration met)
    SpeechProbable,

    /// VAD confirmed speech (min duration threshold met)
    SpeechStarted,

    /// VAD detected end of speech
    SpeechEnded,

    /// A probable-speech candidate (after `SpeechProbable`) dropped below the
    /// threshold before it was confirmed. No segment is produced. Consumers
    /// that reacted to `SpeechProbable` (e.g. volume ducking) should undo
    /// that reaction here. Carries no audio cue.
    SpeechRejected,

    /// A confirmed speech segment produced nothing to type: dropped as
    /// unlikely speech, heard as silence, filtered out, or failed to
    /// transcribe. `reason` says which. Consumers play the discard cue so
    /// an utterance never vanishes silently.
    SegmentDiscarded { reason: String },

    /// Audio capture ended without being asked to (device unplugged,
    /// PipeWire restart, pw-record exit). No further audio will arrive; the
    /// owner must stop claiming to listen.
    CaptureStopped { reason: String },

    /// New transcript chunk received
    TranscriptUpdate {
        committed: String,
        uncommitted: String,
    },

    /// The utterance in progress as heard so far, published instead of drawn
    /// as ghost text while a client holds the input claim (`ears claim`) or
    /// `ws-listen --live` is on, so it can show its own preview. The first
    /// `settled` bytes of `text` will not change; the rest may still be
    /// revised (0 when the decoder does not say).
    Partial { text: String, settled: usize },

    /// Transcription segment completed. `audio_path` is the utterance as a
    /// 16 kHz mono WAV, present only when the engine keeps audio
    /// ([`StreamingEngine::set_keep_audio_dir`]); the consumer owns the file.
    SegmentCompleted {
        text: String,
        duration_ms: u64,
        #[serde(skip_serializing_if = "Option::is_none")]
        audio_path: Option<String>,
    },

    /// A whole utterance was a spoken command (see `crate::commands`) and
    /// was executed instead of typed. `text` is what was heard. No
    /// `SegmentCompleted` follows: the words are not dictation.
    VoiceCommand { name: String, text: String },

    /// Error occurred
    Error(String),

    /// Stats update
    StatsUpdate {
        segments_processed: usize,
        avg_latency_ms: u64,
    },
}

/// How many utterances "scratch that" can delete in a row.
const UNDO_DEPTH: usize = 20;
/// Marker of vision mode in the state dir, for the LED.
pub const VISION_MARKER: &str = "vad.vision";

/// Segments scoring from this fraction of `min_mean_probability` up to it are
/// transcribed and kept only if the ASR model hears speech (0.4 -> 0.24).
pub const BORDERLINE_FRACTION: f32 = 0.6;

/// Longest utterance "scratch that" deletes; longer ones are refused rather
/// than holding Backspace for seconds.
const UNDO_MAX_CHARS: usize = 1000;

/// A dictated utterance that reached the focused window.
#[derive(Debug, Clone, PartialEq)]
struct UndoMark {
    /// Characters typed for it, including its leading space.
    chars: usize,
    /// Length of `accumulated_text` before it.
    accumulated_len: usize,
    /// Window it was typed into.
    window: Option<String>,
}

/// Statistics for the streaming engine
#[derive(Debug, Clone, Default)]
pub struct StreamingStats {
    /// Total number of segments processed
    pub segments_processed: usize,
    /// Total latency in milliseconds (sum of all segments)
    pub total_latency_ms: u64,
    /// Average latency in milliseconds
    pub avg_latency_ms: u64,
    /// Number of characters typed
    pub chars_typed: usize,
    /// Number of corrections made
    pub corrections_made: usize,
}

/// Run a blocking, subprocess-driving closure without stalling the async
/// runtime's worker thread.
///
/// Typing helpers (`wtype`, `ydotool`) block on child processes. On the
/// multi-threaded runtime this hands the current worker to the closure via
/// `block_in_place`, so other tasks (capture reader, event loop, IPC) keep
/// running. On a current-thread runtime (tests) it just runs inline.
/// The children themselves are bounded by `desktop::run_bounded`, so the
/// closure is guaranteed to return.
/// Command mode waits this long for the words; after it, the embedding decides alone.
/// A partial may arrive this long before the last voiced frame and still
/// end the utterance early: the closing word is decoded while its sound is
/// still fading above the end threshold.
const PARTIAL_LEAD_MS: u64 = 250;
/// How much of the silence the stream must hear after a finished-sounding
/// partial, without changing it, before `early_finish_ms` may end the
/// utterance: it decodes every 150 ms of new audio and a decode takes about
/// 40-60 ms, so a change (a last word still being decoded, a "the" or "uh"
/// replacing the full stop) would have arrived by then.
const SETTLE_MS: u64 = 250;
/// A stream partial that trailed the audio sent by more than this when it
/// arrived says the stream is not keeping pace: its silence after it proves
/// nothing.
const STREAM_PACE_MS: u64 = 300;
/// Slack on top of a decode step and the stream's lag before a reading
/// that stopped changing counts as decoded to the end unchanged.
const PACE_MARGIN_MS: u64 = 100;
/// The server's decode step when the config does not set one.
const DEFAULT_MIN_STEP_MS: u64 = 150;
/// Pauses shorter than this inside an utterance are not logged.
const PAUSE_LOG_MS: u64 = 150;
/// Between committing an utterance's text and pressing the key its closing
/// command asks for.
const TAIL_KEY_DELAY: std::time::Duration = std::time::Duration::from_millis(40);
const COMMAND_ASR_BUDGET: std::time::Duration = std::time::Duration::from_millis(1500);

fn run_blocking<T>(f: impl FnOnce() -> T) -> T {
    match tokio::runtime::Handle::try_current() {
        Ok(handle) if handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread => {
            tokio::task::block_in_place(f)
        }
        _ => f(),
    }
}

/// Main streaming transcription engine
pub struct StreamingEngine {
    /// Audio buffer for continuous capture
    audio_buffer: AudioBuffer,

    /// VAD segment detector
    vad_detector: VadSegmentDetector,

    /// LocalAgreement policy for stable text
    local_agreement: LocalAgreementPolicy,

    /// Progressive typing engine
    progressive_typing: ProgressiveTypingEngine,

    /// Whisper client for transcription
    whisper_client: Arc<WhisperClient>,

    /// Configuration
    config: StreamingConfig,

    /// Statistics
    stats: StreamingStats,

    /// Event sender
    event_tx: Option<mpsc::UnboundedSender<StreamingEvent>>,

    /// Temporary directory for audio segments
    temp_dir: PathBuf,

    /// Accumulated committed text across all segments (for progressive typing)
    accumulated_text: String,

    /// Track previous speaking state to emit SpeechStarted only on transition
    was_speaking: bool,

    health: Option<crate::health::PipelineHealth>,

    /// Track previous probable-speaking state to emit SpeechProbable only on transition
    was_probably_speaking: bool,

    /// Whether to send Enter key after each segment
    auto_enter: bool,

    /// Current typing mode (needed for send_enter)
    typing_mode: TypingMode,

    /// Text filters (lowercase, remove punctuation, etc.)
    text_filters: TextFilters,

    /// Language for text filter alphabet checking
    language: Option<String>,

    /// Where command mode keeps its files; None: command mode is off.
    command_paths: Option<crate::command_mode::Paths>,
    /// What an utterance is for: dictation, standby, command or vision.
    /// Changed only by [`StreamingEngine::set_mode`].
    mode: crate::vad_mode::Mode,
    /// Where the mode is published for other programs.
    mode_files: crate::vad_mode::ModeFiles,
    /// Pink is a mode only when `[vision] enabled`: otherwise "look" and
    /// "pink" are just words.
    vision_enabled: bool,
    /// The dev mode helper ([`crate::dev`]): dev mode is a mode only with
    /// one, otherwise "dev mode" and "bug report" are just words.
    dev_command: Option<String>,
    /// The command composer ([`crate::dev::compose_command`]): "new command"
    /// in command mode opens it in the same buffer mode as the dev letter.
    compose_command: Option<String>,
    /// Which helper has the buffer while dev mode is on.
    buffer: crate::dev::Buffer,
    /// Utterances in a row the buffer's helper failed on.
    buffer_failures: u32,
    /// Dev mode ended because the helper said so (the letter went off or
    /// was thrown away): its window still animates, so no `leave`.
    dev_ended_by_helper: bool,
    /// Decisions asked by `ears decide` (the red mode); None until VAD sets
    /// a runtime dir.
    decisions: Option<crate::decide::Decisions>,
    /// The open decision's options embedded (its id, their vectors).
    decision_vectors: Option<(String, Vec<Vec<f32>>)>,
    /// Live subtitles for an overlay; None until VAD sets a runtime dir.
    subtitles: Option<crate::subtitles::Subtitles>,

    /// Active guided grammar (bash mode). When set, transcription is routed to
    /// the constrained chat-completions path and text filters are bypassed.
    /// Either the configured grammar (`bash_mode`, always on) or, per
    /// utterance, `shell_grammar` while a shell prompt is focused.
    guided_grammar: Option<String>,
    /// Grammar from `bash_mode`: applies to every utterance.
    configured_grammar: Option<String>,
    /// Grammar for utterances aimed at a shell prompt (`bash_terminal`).
    shell_grammar: Option<String>,
    /// Is a terminal at a shell prompt focused? Replaced in tests.
    shell_probe: fn() -> bool,

    /// Set after a typing failure. While suspended, transcription and
    /// transcript events continue but nothing is injected and Enter is never
    /// sent, because the target may hold a partial command. Cleared only by
    /// an explicit [`StreamingEngine::resume_typing`] or a fresh engine
    /// (i.e. restarting listening).
    typing_suspended: bool,

    /// Ghost completion state; `Some` when output goes to the fcitx5 ghost
    /// addon as inline preedit instead of being typed.
    ghost: Option<GhostState>,
    /// Segments with a lower mean speech probability are dropped.
    min_mean_probability: f32,
    /// Level each segment before its final transcription.
    normalize_segments: bool,
    /// Spoken commands (whole utterances only).
    commands: crate::commands::VoiceCommands,
    /// Re-transcribe each segment in full even when the live stream has a
    /// final for it.
    final_correction: bool,
    /// Drops agents' `say` lines the mic picked up (`[say_echo]`).
    say_echo: crate::say_echo::SayEchoConfig,
    /// An agent's `say` was playing when this utterance began.
    say_playing: Option<Vec<String>>,
    /// Utterances "scratch that" can delete, oldest first.
    undo_marks: Vec<UndoMark>,
    /// Focused window id (Hyprland address), to keep undo in its window.
    focus_probe: fn() -> Option<String>,
    /// Decode ghost partials continuously (issue #144) instead of
    /// re-transcribing the growing utterance: over the ears stream when the
    /// server has it, else per tick over HTTP.
    continuous: Option<crate::continuous::ContinuousSpec>,
    /// The per-tick HTTP decoder still works (false: repeat instead).
    continuous_http: bool,
    /// How the live transcript of the utterance in progress ends: ghost
    /// utterance, ending, when that partial arrived, and how much silence
    /// VAD had counted then ([`crate::endpoint`]).
    ending: Option<(u64, crate::endpoint::Ending, Instant, u64)>,
    /// The early end currently asked of VAD: ending, silence (ms), and the
    /// rule beyond the ending's own wait, for the log: "settled"
    /// (`early_finish_ms`), "unchanged" (a reading older than the pause that
    /// the stream decoded to the end unchanged), or "".
    early_end: Option<(crate::endpoint::Ending, u64, &'static str)>,
    /// When the stream's last partial may stand in for its final.
    final_from_partial: crate::config::FinalFromPartial,
    /// Where the last dictated utterance's text came from
    /// ([`crate::command_mode::Timing::final_by`]).
    final_by: Option<&'static str>,
    /// Why no early end is asked of VAD right now, for the log line of an
    /// utterance that waits `max_silence_duration_ms`.
    no_early: &'static str,
    /// The pause in progress while the transcript read as an ending: that
    /// ending, the silence (ms) when it first did, and the silence so far.
    /// Logged when speech goes on, as the data for choosing the waits.
    pause: Option<(crate::endpoint::Ending, u64, u64)>,
    /// The whole commands of the mode they were built for
    /// ([`crate::endpoint::Ending::Exact`]); rebuilt when the mode or the
    /// commands change.
    exact_phrases: Option<(
        crate::vad_mode::ModeKind,
        Option<Arc<crate::endpoint::Phrases>>,
    )>,
    /// When the last segment was called ended, and after how much silence:
    /// the zero of the stage timing ([`crate::command_mode::Timing`]).
    ended: Option<(Instant, u64)>,
    /// Route every command-mode utterance after its audio embedding, even
    /// one its words already decide: how it was before words fired first.
    /// Only the latency tests set it, to measure the difference.
    wait_for_embedding: bool,
    /// Keep each transcribed utterance as a WAV here and report it on
    /// `SegmentCompleted` (ws-listen `--keep-audio`).
    keep_audio_dir: Option<PathBuf>,
    /// A client holds the input claim: nothing is typed or drawn, and
    /// partials are published as `Partial` events for it to show.
    claimed: bool,
    wake: Box<dyn crate::wake::WakeDetector>,
    /// `[cs]`: ASR context in command mode and standby. Off until set.
    cs: crate::config::CsConfig,
    /// The opt-in utterance journal for `ears cs mine` ([`crate::cs::mine`]).
    cs_journal: Option<crate::cs::mine::Journal>,
    /// `focus_target` / `restore_focus`; None (tests, ws-listen): focus is
    /// never touched.
    focus: Option<crate::focus_target::FocusSettings>,
    /// Focus lent to the window under the pointer for the utterance in
    /// progress; dropping it gives focus back.
    focus_borrow: Option<crate::focus_target::FocusBorrow>,
    /// Runtime language selection ([`crate::language`]); None: the
    /// language and server are fixed (tests, ws-listen).
    languages: Option<Languages>,
    /// In IPA mode: the raw language's decoder, whose text is typed in
    /// place of the words `whisper_client` hears.
    raw_client: Option<Arc<WhisperClient>>,
    /// Fade to idle (white) after this long without speech
    /// (`vad.idle_after_s`); None: never.
    idle_after: Option<std::time::Duration>,
    /// The last speech, mode switch or start: the zero of `idle_after`.
    last_activity: Instant,
    /// Blue, orange and green switch the route (`haios-voice-route`);
    /// tests turn that off.
    voice_route: bool,
}

/// The engine's runtime language selection.
struct Languages {
    router: crate::language::Router,
    /// Where the choice is persisted (`ears language`, other processes).
    state: Option<PathBuf>,
    /// The choice applied now (`None`: auto); `None` before the first.
    applied: Option<crate::language::Choice>,
    /// Live decoding is continuous: the preview follows the route.
    continuous: bool,
    /// The words' live preview for the chosen language.
    word_spec: Option<crate::continuous::ContinuousSpec>,
    /// IPA mode's decoder: `language_servers.ipa` with `raw_text`.
    ipa: Option<crate::language::RawRoute>,
}

/// The language server IPA mode (orange) types with.
pub const IPA: &str = "ipa";

/// A task aborted when dropped: an utterance that turns out to be a
/// command does not keep its raw decode running.
struct AbortOnDrop<T>(tokio::task::JoinHandle<T>);

impl<T> Drop for AbortOnDrop<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

impl StreamingEngine {
    /// Create a new StreamingEngine
    pub fn new(
        whisper_client: Arc<WhisperClient>,
        config: StreamingConfig,
        vad_config: VadConfig,
        typing_config: ProgressiveTypingConfig,
        temp_dir: PathBuf,
    ) -> Result<Self, StreamingEngineError> {
        let audio_buffer = AudioBuffer::new(config.buffer_size_seconds, vad_config.sample_rate);

        let min_mean_probability = vad_config.min_mean_probability;
        let normalize_segments = vad_config.auto_gain;
        let vad_detector = VadSegmentDetector::new(vad_config)
            .map_err(|e| StreamingEngineError::VadError(e.to_string()))?;
        let local_agreement = LocalAgreementPolicy::new(config.agreement_threshold);
        let progressive_typing = ProgressiveTypingEngine::new(typing_config);

        Ok(Self {
            audio_buffer,
            vad_detector,
            local_agreement,
            progressive_typing,
            whisper_client,
            config,
            stats: StreamingStats::default(),
            event_tx: None,
            temp_dir,
            accumulated_text: String::new(),
            was_speaking: false,
            health: None,
            min_mean_probability,
            normalize_segments,
            commands: Default::default(),
            final_correction: true,
            say_echo: crate::say_echo::SayEchoConfig {
                enabled: false,
                ..Default::default()
            },
            say_playing: None,
            undo_marks: Vec::new(),
            focus_probe: crate::ghost::hyprland_active_address,
            was_probably_speaking: false,
            auto_enter: false,
            typing_mode: TypingMode::Auto,
            text_filters: TextFilters::default(),
            language: None,
            guided_grammar: None,
            configured_grammar: None,
            shell_grammar: None,
            shell_probe: crate::shell_focus::focused_shell,
            command_paths: None,
            mode: crate::vad_mode::Mode::Dictation,
            mode_files: Default::default(),
            vision_enabled: false,
            dev_command: None,
            compose_command: None,
            buffer: crate::dev::Buffer::Letter,
            buffer_failures: 0,
            dev_ended_by_helper: false,
            subtitles: None,
            decisions: None,
            decision_vectors: None,
            typing_suspended: false,
            ghost: None,
            continuous: None,
            continuous_http: false,
            ending: None,
            exact_phrases: None,
            ended: None,
            wait_for_embedding: false,
            early_end: None,
            no_early: "no finished reading",
            final_from_partial: crate::config::FinalFromPartial::Off,
            final_by: None,
            pause: None,
            keep_audio_dir: None,
            claimed: false,
            wake: Box::new(crate::wake::NoWake),
            cs: crate::config::CsConfig {
                context: false,
                ..Default::default()
            },
            cs_journal: None,
            focus: None,
            focus_borrow: None,
            languages: None,
            raw_client: None,
            idle_after: None,
            last_activity: Instant::now(),
            // Never from a test: it would switch the desktop's route.
            voice_route: !cfg!(test),
        })
    }

    /// Choose the dictation language at runtime: by voice ("set language
    /// ipa"), and by `ears language` through the file at `state`, read as
    /// each utterance begins. Applies the persisted choice now.
    pub fn set_language_router(
        &mut self,
        router: crate::language::Router,
        state: Option<PathBuf>,
        continuous: bool,
    ) {
        let ipa = router.raw(IPA);
        self.languages = Some(Languages {
            router,
            state,
            applied: None,
            continuous,
            word_spec: self.continuous.clone(),
            ipa,
        });
        self.refresh_language();
    }

    /// Pick up a choice made elsewhere (`ears language`, another process).
    fn refresh_language(&mut self) {
        let Some(languages) = &self.languages else {
            return;
        };
        let chosen = languages
            .state
            .as_deref()
            .and_then(crate::language::load_from);
        if languages.applied.as_ref() != Some(&chosen) {
            self.apply_language(chosen);
        }
    }

    /// Decode the words in `chosen` (`None`: auto; a raw language counts
    /// as none, it is IPA mode's): their server, hint and live preview.
    fn apply_language(&mut self, chosen: crate::language::Choice) {
        let Some(languages) = self.languages.as_mut() else {
            return;
        };
        let route = languages.router.route(chosen.as_deref());
        info!(
            "Language: {} ({:?})",
            crate::language::label(chosen.as_deref()),
            route
        );
        languages.applied = Some(chosen);
        languages.word_spec = route.continuous;
        self.whisper_client = route.words;
        self.language = route.language;
        self.route_preview();
    }

    /// Point the live preview at the server whose text is shown: the raw
    /// one in IPA mode, the words' otherwise. Reconnects only on a change.
    fn route_preview(&mut self) {
        let Some(languages) = self.languages.as_ref() else {
            return;
        };
        if !languages.continuous {
            return;
        }
        let spec = match (&self.raw_client, &languages.ipa) {
            (Some(_), Some(ipa)) => ipa.continuous.clone(),
            _ => languages.word_spec.clone(),
        };
        let changed = match (&self.continuous, &spec) {
            (Some(a), Some(b)) => a.server_url != b.server_url || a.language != b.language,
            (a, b) => a.is_some() != b.is_some(),
        };
        if changed {
            self.set_continuous(spec);
        }
    }

    /// Fade to idle after `after` without speech (`vad.idle_after_s`);
    /// None never fades.
    pub fn set_idle_after(&mut self, after: Option<std::time::Duration>) {
        self.idle_after = after.filter(|d| !d.is_zero());
        self.last_activity = Instant::now();
    }

    /// Fade to idle (white) when nothing was said for `idle_after`: every
    /// mode but idle itself, mute and an open decision.
    fn fade_when_idle(&mut self) {
        let Some(after) = self.idle_after else {
            return;
        };
        if self.vad_detector.is_probably_speaking() || self.vad_detector.is_speaking() {
            self.last_activity = Instant::now();
            return;
        }
        if self.last_activity.elapsed() < after
            || self.mode.is_standby()
            || self.mode.is_mute()
            || self.claimed
            || self.deciding()
        {
            return;
        }
        info!(
            "Nothing said for {:?}: {} fades to idle",
            after,
            self.mode.kind().label()
        );
        self.set_mode(crate::vad_mode::Mode::Standby);
        self.ghost_clear();
        crate::desktop::AudioFeedback::beep_toggle_off().ok();
        self.send_event(StreamingEvent::VoiceCommand {
            name: "idle".into(),
            text: String::new(),
        });
    }

    /// The language choice heard in `heard`: persisted, applied, and
    /// confirmed like other commands (cue, subtitle, event, log). A raw
    /// language ("set language ipa") is IPA mode instead; a word language
    /// said in IPA mode goes back to write mode.
    async fn select_language(&mut self, request: crate::language::Request, heard: &str) {
        use crate::language::Request;
        let chosen = match request {
            Request::Set(chosen) => chosen,
            Request::Unknown(name) => {
                warn!("Set language: no language called {:?}", name);
                crate::desktop::AudioFeedback::beep_error().ok();
                self.discard_showing(heard, &format!("unknown language {name:?}"));
                return;
            }
        };
        let raw = chosen
            .as_deref()
            .zip(self.languages.as_ref())
            .is_some_and(|(code, l)| l.router.is_raw(code));
        if raw {
            if self.colour_available(crate::colour_mode::Colour::Orange) {
                self.switch_to_colour(crate::colour_mode::Colour::Orange, heard)
                    .await;
            } else {
                warn!(
                    "Set language {:?}: no [language_servers.ipa] with raw_text",
                    chosen
                );
                crate::desktop::AudioFeedback::beep_error().ok();
                self.discard_showing(heard, "no IPA language server");
            }
            return;
        }
        let label = crate::language::label(chosen.as_deref()).to_string();
        info!("Set language {} ({:?})", label, heard);
        if let Some(path) = self.languages.as_ref().and_then(|l| l.state.as_deref()) {
            if let Err(e) = crate::language::save_to(path, chosen.as_deref()) {
                warn!("Failed to persist the language: {}", e);
            }
        }
        self.apply_language(chosen);
        if self.mode.is_ipa() {
            self.set_mode(crate::vad_mode::Mode::Dictation);
        }
        crate::desktop::AudioFeedback::beep_done().ok();
        self.send_event(StreamingEvent::VoiceCommand {
            name: format!("language:{label}"),
            text: heard.to_string(),
        });
    }

    /// Whether `heard` asks for a language: in dictation only "set
    /// language ...", in command mode also "config X" and a bare name.
    fn language_request(&self, heard: &str, command: bool) -> Option<crate::language::Request> {
        let router = &self.languages.as_ref()?.router;
        if command {
            crate::language::command_request(heard, router.names(), router.codes())
        } else {
            crate::language::dictation_request(heard, router.names(), router.codes())
        }
    }

    /// The raw decoder, when this utterance is IPA dictation.
    fn raw_dictation(&mut self) -> Option<Arc<WhisperClient>> {
        let ipa = self.mode.is_ipa() && self.guided_grammar.is_none() && !self.deciding();
        self.raw_client.clone().filter(|_| ipa)
    }

    pub fn set_health(&mut self, health: crate::health::PipelineHealth) {
        health.set_typing_paused(self.typing_suspended);
        self.vad_detector.set_health(health.clone());
        self.health = Some(health);
        self.ghost_report_stream();
    }

    /// Set event sender for receiving streaming events
    pub fn set_event_sender(&mut self, tx: mpsc::UnboundedSender<StreamingEvent>) {
        self.event_tx = Some(tx);
    }

    /// Process audio samples
    ///
    /// # Arguments
    /// * `samples` - Audio samples (mono, f32, -1.0 to 1.0, 16kHz)
    pub async fn process_audio(&mut self, samples: &[f32]) -> Result<(), StreamingEngineError> {
        self.ghost_report_stream();
        let _stage = self
            .health
            .as_ref()
            .map(|h| h.enter(crate::health::Stage::Detecting));
        // Add to audio buffer
        self.audio_buffer.write(samples);

        // Process with VAD to detect speech segments
        let outcome = match self.vad_detector.process(samples) {
            Ok(outcome) => outcome,
            Err(e) => {
                warn!("VAD error: {}", e);
                self.send_event(StreamingEvent::Error(format!("VAD error: {}", e)));
                return Ok(());
            }
        };

        let segment = self.handle_vad_outcome(outcome);
        if self.chanting() && !self.deciding() {
            self.chant_listen(samples.len()).await;
        }

        // While a decision is open nothing is typed, not even a ghost; nor
        // in vision mode, where words describe what to find.
        if self.ghost.is_some()
            && !self.mode.is_standby()
            && !self.mode.is_mute()
            && !self.deciding()
            && !self.mode.is_vision()
        {
            self.ghost_poll_partials();
            if segment.is_none() {
                self.ghost_maybe_start_partial();
            }
        } else if self.ghost.is_some() && self.deciding() {
            self.decide_listen(segment.is_some());
        }
        // Keep the stream connection current in every mode (standby and
        // command mode feed it nothing): a lost one is reconnected before
        // dictation needs it again.
        self.ghost_stream_link();
        self.aim_early_end();
        self.fade_when_idle();

        if let Some(segment) = segment {
            let processed = self.process_segment(segment).await;
            // A segment cut at the maximum length while speech goes on
            // keeps the borrow for the rest of the utterance.
            if !self.vad_detector.is_speaking() {
                self.focus_restore();
            }
            processed?;
        }

        Ok(())
    }

    /// `focus_target` / `restore_focus` for the utterances to come.
    pub fn set_focus_target(&mut self, settings: crate::focus_target::FocusSettings) {
        self.focus = Some(settings);
    }

    /// At the start of an utterance that will be dictated into a window:
    /// with `focus_target = "mouse"`, focus the window under the pointer.
    fn focus_borrow(&mut self) {
        let Some(settings) = self.focus else {
            return;
        };
        if self.focus_borrow.is_some()
            || self.typing_mode == TypingMode::None
            || self.claimed
            || self.typing_suspended
            || !self.mode.is_dictating()
            || self.deciding()
        {
            return;
        }
        self.focus_borrow = run_blocking(|| crate::focus_target::FocusBorrow::begin(settings));
        if self.focus_borrow.is_some() {
            // The shell-prompt probe ran at speech onset, on the window
            // that had focus then.
            self.aim_grammar();
        }
    }

    /// After the utterance's final delivery: give focus back.
    fn focus_restore(&mut self) {
        if let Some(borrow) = self.focus_borrow.take() {
            run_blocking(|| borrow.restore());
        }
    }

    /// Let VAD end the utterance in progress early when its live transcript
    /// ends in a command or a finished sentence. Only a partial from about
    /// the last voiced frame on counts ([`PARTIAL_LEAD_MS`]): an older one
    /// may be missing the last words. The streamed decoder pushes every
    /// change within about 150 ms, so words said after it would replace it
    /// before the shortest early end. Never while chanting: a chant is one
    /// command said again and again, and ending its breath at the first
    /// pause would make each repeat a breath of its own (heard whole and
    /// missed) instead of filling the meters mid-chant ([`crate::chant`]).
    ///
    /// A finished sentence ends after `finished_silence_ms`, or after
    /// `early_finish_ms` once it has settled: the stream heard [`SETTLE_MS`]
    /// of the silence and did not change it.
    ///
    /// Command mode and decisions never wait `max_silence_duration_ms`:
    /// with no reading (command mode is not streamed) an utterance there
    /// ends after `command_silence_ms`, or `finished_silence_ms` while a
    /// decision leaves room for an answer of your own ([`Self::mode_wait`]).
    fn aim_early_end(&mut self) {
        use crate::endpoint::Ending;
        let silence = self.vad_detector.silence_ms();
        let utterance = self.ghost.as_ref().map(|g| g.utterance);
        let chanting = self.chanting();
        let mode_wait = self.mode_wait(chanting);
        let exact = self.exact_phrases();
        let config = self.vad_detector.config();
        let mut why = "no finished reading";
        // A reading older than the pause stopped changing before the speech
        // ended: still the whole transcript once the stream, keeping pace,
        // has had time to decode the end unchanged. This much silence.
        let unchanged_after = self.unchanged_after();
        // How the transcript ends now, whatever the configured waits, and
        // the least silence it needs.
        let reading = match self.ending {
            _ if chanting => {
                why = "chanting";
                None
            }
            Some((u, ending, at, heard)) if silence > 0 && Some(u) == utterance => {
                if (at.elapsed().as_millis() as u64) < silence + PARTIAL_LEAD_MS {
                    Some((ending, heard, 0))
                } else if let Some(floor) = unchanged_after {
                    Some((ending, heard, floor))
                } else {
                    why = "reading older than the pause";
                    None
                }
            }
            _ if silence > 0
                && !self.mode.is_standby()
                && !self.mode.is_vision()
                && self.guided_grammar.is_none() =>
            {
                unchanged_after.and_then(|floor| {
                    let settled_clause = self
                        .ghost
                        .as_ref()
                        .and_then(|g| g.stream_tail.as_ref())
                        .is_some_and(|tail| {
                            Some(tail.utterance) == utterance
                                && crate::endpoint::is_clause_settled(&tail.text)
                                && !exact.as_ref().is_some_and(|p| p.starts_open(&tail.text))
                        });
                    settled_clause.then_some((Ending::Clause, 0, floor))
                })
            }
            _ => None,
        };
        let max = config.max_silence_duration_ms;
        let early = reading.and_then(|(ending, heard, floor)| {
            let (ms, settled) = match ending {
                Ending::Exact if config.exact_silence_ms > 0 => (config.exact_silence_ms, false),
                Ending::Exact | Ending::Command => (config.command_silence_ms, false),
                Ending::Finished => {
                    let finished = match config.finished_silence_ms {
                        0 => max,
                        ms => ms,
                    };
                    let settled = config.early_finish_ms.max(heard + SETTLE_MS).max(floor);
                    if config.early_finish_ms > 0 && settled < finished {
                        (settled, true)
                    } else {
                        (config.finished_silence_ms, false)
                    }
                }
                Ending::Clause => (config.finished_silence_ms, false),
            };
            if ms == 0 || ms >= max {
                why = "early end off";
            }
            let rule = match (settled, floor > 0) {
                (true, true) => "settled, unchanged",
                (true, false) => "settled",
                (false, true) => "unchanged",
                (false, false) => "",
            };
            let ms = if ms > 0 { ms.max(floor) } else { ms };
            (ms > 0 && ms < max).then_some((ending, ms, rule))
        });
        // The mode's own wait, when there is no reading or it is sooner.
        let mode_wait = mode_wait.filter(|&(_, ms, _)| ms > 0 && ms < max);
        let early = match (early, mode_wait) {
            (Some(e), Some(m)) if m.1 < e.1 => Some(m),
            (None, m) => m,
            (e, _) => e,
        };
        if early != self.early_end {
            debug!("Early end: {:?}", early);
            self.early_end = early;
            self.vad_detector.end_early(early.map(|(_, ms, _)| ms));
        }
        self.no_early = why;
        self.track_pause(silence, reading.map(|(ending, ..)| ending));
    }

    /// The wait of a mode that never waits `max_silence_duration_ms`:
    /// command mode (`command_silence_ms`; its actions are short and it is
    /// not streamed, so there is no reading) and an open decision
    /// (`command_silence_ms` for its short option answers, or
    /// `finished_silence_ms` when it leaves room for an answer of your own,
    /// as dictation waits for an unread sentence end). Never while
    /// chanting. With the rule for the log.
    fn mode_wait(
        &mut self,
        chanting: bool,
    ) -> Option<(crate::endpoint::Ending, u64, &'static str)> {
        use crate::endpoint::Ending;
        if chanting {
            return None;
        }
        let config = self.vad_detector.config().clone();
        if self.deciding() {
            let other = (self.decisions.as_ref())
                .and_then(|d| d.current())
                .is_some_and(|d| d.other);
            return Some(if other {
                (
                    Ending::Finished,
                    config.finished_silence_ms,
                    "no reading, decision with an answer of your own",
                )
            } else {
                (
                    Ending::Command,
                    config.command_silence_ms,
                    "no reading, decision",
                )
            });
        }
        self.mode.is_command().then_some((
            Ending::Command,
            config.command_silence_ms,
            "no reading, command mode",
        ))
    }

    /// While a decision is open: feed the utterance to the ears stream and
    /// read how its live transcript ends, as dictation does, so an answer
    /// ends at a short pause. Nothing is drawn or typed. A whole option
    /// (or its number, or cancel) reads as [`crate::endpoint::Ending::Exact`],
    /// or as a command where an answer of your own may still go on ("yes,
    /// but later"); other text by the dictation rule (a finished sentence).
    /// `ended`: the segment just ended; nothing more to feed.
    fn decide_listen(&mut self, ended: bool) {
        use crate::endpoint::Ending;
        let Some(decision) = (self.decisions.as_ref()).and_then(|d| d.current()).cloned() else {
            return;
        };
        self.ghost_stream_events();
        let heard = self.vad_detector.silence_ms();
        let speaking = self.vad_detector.is_speaking();
        let probable = self.vad_detector.is_probably_speaking();
        if let Some(ghost) = self.ghost.as_mut() {
            let mut ready = Vec::new();
            if speaking {
                if let Some(pending) = ghost.pending_partial.take() {
                    ready.push(pending);
                }
            }
            while let Ok(partial) = ghost.partial_rx.try_recv() {
                if !partial.streamed {
                    ghost.partial_in_flight = false;
                }
                if !partial.streamed || partial.utterance != ghost.utterance {
                    continue;
                }
                if !speaking {
                    if probable && partial.result.is_ok() {
                        ghost.pending_partial = Some(partial);
                    }
                    continue;
                }
                ready.push(partial);
            }
            for partial in ready {
                if !partial.streamed || partial.utterance != ghost.utterance || !speaking {
                    continue;
                }
                let Ok(raw) = partial.result else {
                    continue;
                };
                let ending = if decision.is_whole(&raw) {
                    Some(if decision.other {
                        Ending::Command
                    } else {
                        Ending::Exact
                    })
                } else {
                    crate::endpoint::ending(&raw, &raw, None)
                };
                self.ending = ending.map(|e| (ghost.utterance, e, Instant::now(), heard));
            }
        }
        if !ended {
            self.ghost_stream_feed();
        }
    }

    /// The stream's decode step, in milliseconds.
    fn min_step_ms(&self) -> u64 {
        (self.continuous.as_ref())
            .and_then(|spec| spec.min_step_ms)
            .unwrap_or(DEFAULT_MIN_STEP_MS)
    }

    /// The silence after which the stream, if it kept pace at its latest
    /// partial for this utterance, has decoded the end of speech: a decode
    /// step, its lag then, and [`PACE_MARGIN_MS`]. Nothing pushed since
    /// means nothing changed. None when it was not keeping pace.
    fn unchanged_after(&self) -> Option<u64> {
        let ghost = self.ghost.as_ref()?;
        let tail = ghost.stream_tail.as_ref()?;
        (tail.utterance == ghost.utterance && tail.lag_ms <= STREAM_PACE_MS)
            .then(|| self.min_step_ms() + tail.lag_ms + PACE_MARGIN_MS)
    }

    /// The stream's last partial for stream utterance `id`, to commit
    /// instead of waiting for its final (`final_from_partial`), with how it
    /// covers the end of speech; `speech_end_ms` from the segment's start,
    /// after `waited` ms of silence. None: wait for the final. Short results
    /// (`<= NO_SPEECH_CHECK_MAX_WORDS`) require full coverage
    /// (`tail.audio_ms >= speech_end_ms`) so an incomplete first word is never
    /// committed via a stale `Settled` lag estimate, and are still checked by
    /// the model's in-memory no-speech check in `process_segment`.
    fn final_from_partial(
        &self,
        id: u64,
        speech_end_ms: u64,
        waited: u64,
    ) -> Option<(String, &'static str)> {
        use crate::config::FinalFromPartial as F;
        if self.final_from_partial == F::Off {
            return None;
        }
        let tail = self.ghost.as_ref()?.stream_tail.as_ref()?;
        if tail.id != id {
            return None;
        }
        let filtered = self.whisper_client.filter_silence(&tail.text);
        if filtered.is_empty() {
            return None;
        }
        let is_short =
            filtered.split_whitespace().count() <= crate::whisper::NO_SPEECH_CHECK_MAX_WORDS;
        let how = if tail.audio_ms >= speech_end_ms {
            "decoded to the end of speech"
        } else if !is_short
            && self.final_from_partial == F::Settled
            && tail.lag_ms <= STREAM_PACE_MS
            && waited >= self.min_step_ms() + tail.lag_ms + PACE_MARGIN_MS
        {
            "unchanged to the end of speech"
        } else {
            debug!(
                "Stream partial covers {} ms of {} ms of speech; waiting for the final",
                tail.audio_ms, speech_end_ms
            );
            return None;
        };
        Some((filtered, how))
    }

    /// Follow a pause inside the utterance; when speech goes on after one
    /// that read as an ending, log it: every such pause at least as long as
    /// a wait is an utterance that wait would have cut in two.
    fn track_pause(&mut self, silence: u64, reading: Option<crate::endpoint::Ending>) {
        if silence == 0 {
            if let Some((ending, armed_at, longest)) = self.pause.take() {
                if self.vad_detector.is_speaking() && longest >= PAUSE_LOG_MS {
                    info!(
                        "Pause of {} ms reading {:?} from {} ms; speech went on",
                        longest, ending, armed_at
                    );
                }
            }
            return;
        }
        match (self.pause.as_mut(), reading) {
            (Some(pause), Some(ending)) => {
                pause.0 = ending;
                pause.2 = silence;
            }
            (Some(pause), None) => pause.2 = silence,
            (None, Some(ending)) => self.pause = Some((ending, silence, silence)),
            (None, None) => {}
        }
    }

    /// Translate the detector's state after a chunk into transition events.
    ///
    /// Returns the completed segment (if any) for downstream processing.
    /// Emits exactly one of the speech transition events per edge:
    /// `SpeechProbable` (candidate started), `SpeechStarted` (confirmed),
    /// `SpeechEnded` (segment complete) or `SpeechRejected` (candidate
    /// dropped before confirmation).
    fn handle_vad_outcome(&mut self, outcome: Option<SpeechSegment>) -> Option<SpeechSegment> {
        if let Some(segment) = outcome {
            let waited = match self.early_end.take() {
                Some((ending, ms, rule)) => {
                    let sep = if rule.is_empty() { "" } else { ", " };
                    // A kept short word never waited (the mode's wait is
                    // set all along in command mode and decisions).
                    if !segment.verify {
                        info!(
                            "Utterance ended after {} ms of silence ({:?}{}{})",
                            ms, ending, sep, rule
                        );
                    }
                    ms
                }
                None => {
                    let ms = self.vad_detector.config().max_silence_duration_ms;
                    // A short word kept from a rejected candidate never
                    // waited for silence.
                    if !segment.verify {
                        info!(
                            "Utterance ended after {} ms of silence (no early end: {})",
                            ms, self.no_early
                        );
                    }
                    ms
                }
            };
            self.pause = None;
            self.ended = Some((Instant::now(), waited));
            // Complete speech segment detected. A short word kept from a
            // rejected candidate was never announced as started.
            if !self.was_speaking {
                self.focus_borrow();
                self.send_event(StreamingEvent::SpeechStarted);
            }
            self.was_speaking = false;
            self.was_probably_speaking = false;
            self.send_event(StreamingEvent::SpeechEnded);
            return Some(segment);
        }

        let is_probable = self.vad_detector.is_probably_speaking();
        let is_speaking = self.vad_detector.is_speaking();

        // Fire SpeechProbable on first speech frames (before min duration met)
        if is_probable && !self.was_probably_speaking {
            // An utterance begins: pick its language and grammar before
            // any partial.
            self.refresh_language();
            self.aim_grammar();
            if self.say_echo.enabled {
                self.say_playing = self.say_echo.playing();
            }
            self.send_event(StreamingEvent::SpeechProbable);
        }

        // Fire SpeechStarted only on the false→true transition (confirmed)
        if is_speaking && !self.was_speaking {
            // Before any ghost partial: the preedit must land in the target.
            self.focus_borrow();
            self.send_event(StreamingEvent::SpeechStarted);
        }

        // A candidate we announced fell back to silence without ever being
        // confirmed: tell listeners so they can undo the probable reaction.
        if self.was_probably_speaking && !is_probable && !is_speaking && !self.was_speaking {
            debug!("Speech candidate rejected before confirmation");
            self.send_event(StreamingEvent::SpeechRejected);
            if let Some(ghost) = self.ghost.as_mut() {
                ghost.next_utterance();
                ghost.clear();
            }
        }

        self.was_probably_speaking = is_probable;
        self.was_speaking = is_speaking;
        None
    }

    /// Process a complete speech segment
    async fn process_segment(
        &mut self,
        mut segment: SpeechSegment,
    ) -> Result<(), StreamingEngineError> {
        // Below the minimum but not far below, the ASR model decides: quiet,
        // distant or one-word speech often scores here. Far below, it is
        // dropped unheard.
        let borderline = segment.mean_probability < self.min_mean_probability
            && segment.mean_probability >= self.min_mean_probability * BORDERLINE_FRACTION;
        let verify = segment.verify || borderline;
        let dropped = !segment.samples.is_empty()
            && segment.mean_probability < self.min_mean_probability
            && !(verify && self.guided_grammar.is_none());
        if let Some(ref health) = self.health {
            health.segment(segment.mean_probability, dropped);
        }
        if dropped {
            // Barely speech (a cough, a click, music): the ASR model would
            // only invent words for it.
            info!(
                "Dropping segment {}-{} ms: mean speech probability {:.3} < {:.3}",
                segment.start_ms,
                segment.end_ms,
                segment.mean_probability,
                self.min_mean_probability
            );
            if let Some(ghost) = self.ghost.as_mut() {
                ghost.stream_cancel();
                ghost.next_utterance();
            }
            self.ghost_clear();
            self.chant_breath_dropped();
            self.discard("not speech-like enough");
            return Ok(());
        }
        // Skip segments with no audio data — sending an empty WAV crashes
        // some ASR backends (e.g., Qwen3-ASR ValueError on empty array).
        let mut streamed_id = None;
        // Take what the stream pushed up to now: its last partial may stand
        // in for the final (`final_from_partial`).
        self.ghost_stream_events();
        if let Some(ghost) = self.ghost.as_mut() {
            streamed_id = ghost.stream_end(&segment.samples);
            // Partials still in flight belong to this finished utterance.
            ghost.next_utterance();
        }
        if segment.samples.is_empty() {
            debug!("Skipping empty speech segment");
            self.ghost_clear();
            self.discard("no audio");
            return Ok(());
        }

        let start_time = Instant::now();
        if verify {
            info!(
                "Unsure segment {}-{} ms (mean probability {:.3}{}): keeping it only if the model hears speech",
                segment.start_ms,
                segment.end_ms,
                segment.mean_probability,
                if segment.verify { ", short word" } else { "" }
            );
        }

        debug!(
            "Processing speech segment: {} - {} ms ({} samples)",
            segment.start_ms,
            segment.end_ms,
            segment.samples.len()
        );

        match self.wake.check_audio(&segment.samples) {
            crate::wake::AudioVerdict::Wake(wake) => {
                self.apply_wake(wake, "");
                return Ok(());
            }
            crate::wake::AudioVerdict::NotWake
                if self.mode.is_mute() || (self.mode.is_standby() && !self.deciding()) =>
            {
                return Ok(())
            }
            _ => {}
        }

        if self.normalize_segments {
            let gain = crate::agc::normalize_segment(&mut segment.samples);
            debug!("Segment normalized by {:.2}x", gain);
        }

        // Helper: create and write a unique temporary WAV file in `temp_dir`.
        // Deferred past live-stream final resolution in dictation mode so
        // utterances satisfied by the live stream avoid disk I/O completely.
        let save_temp_wav =
            |engine: &Self, samples: &[f32]| -> Result<tempfile::TempPath, StreamingEngineError> {
                let wav_start = Instant::now();
                // A unique owned path survives the request and is removed on success,
                // failure, or cancellation. A deterministic name races other engines.
                let file = tempfile::Builder::new()
                    .prefix("segment_")
                    .suffix(".wav")
                    .tempfile_in(&engine.temp_dir)
                    .map_err(|e| StreamingEngineError::AudioError(e.to_string()))?
                    .into_temp_path();
                let saving = engine
                    .health
                    .as_ref()
                    .map(|h| h.enter(crate::health::Stage::Saving));
                engine
                    .save_wav(&file, samples)
                    .map_err(|e| StreamingEngineError::AudioError(e.to_string()))?;
                debug!("WAV save took {:?}", wav_start.elapsed());
                drop(saving);
                Ok(file)
            };

        if self.chanting() && !self.deciding() {
            self.chant_segment(&segment.samples).await;
            return Ok(());
        }
        if self.mode.is_command() && !self.deciding() {
            let segment_file = save_temp_wav(self, &segment.samples)?;
            self.command_segment(&segment_file).await;
            return Ok(());
        }
        // A decision also hears by embedding: keep the audio.
        let mut segment_file: Option<tempfile::TempPath> = None;
        // Mute keeps even a decision waiting: nothing is heard for anyone.
        let decision_audio = if !self.mode.is_mute() && self.deciding() {
            let file = save_temp_wav(self, &segment.samples)?;
            let audio = std::fs::read(&file).ok();
            segment_file = Some(file);
            audio
        } else {
            None
        };

        // A raw language (IPA): the raw server hears the utterance at the
        // same time as the word server below. The words decide modes and
        // commands; when they are none, the raw text is typed.
        let raw_decode = match self.raw_dictation() {
            Some(client) => {
                let file = save_temp_wav(self, &segment.samples)?;
                Some(AbortOnDrop(tokio::spawn(async move {
                    let text = client.transcribe(&file).await;
                    drop(file);
                    text
                })))
            }
            None => None,
        };

        // Transcribe with Whisper. In bash mode a guided grammar routes the
        // request to the constrained chat-completions path.
        let transcribe_start = Instant::now();
        let transcribing = self
            .health
            .as_ref()
            .map(|h| h.enter(crate::health::Stage::Transcribing));
        // With final_correction off, the live stream's final is the
        // committed text: no second decode, and nothing jumps at the end.
        // A bash utterance only streams when the server applies its grammar.
        // The stream's last partial when it covers the end of speech:
        // nothing to wait for (`final_from_partial`).
        let waited = self.ended.map_or(0, |(_, ms)| ms);
        let segment_ms = segment.samples.len() as u64 * 1000 / u64::from(crate::pcm::SAMPLE_RATE);
        let speech_end_ms = segment_ms.saturating_sub(waited);
        let mut final_by = "http";
        let mut early_heard: Option<Option<bool>> = None;
        let live_final = match streamed_id {
            // The live stream decodes the raw language, not the words.
            Some(id) if !self.final_correction && !verify && raw_decode.is_none() => {
                match self.final_from_partial(id, speech_end_ms, waited) {
                    Some((text, how)) => {
                        info!(
                            "Committing the stream's last partial ({}); its final not awaited",
                            how
                        );
                        final_by = "partial";
                        Some(text)
                    }
                    None => {
                        let overlap_ms = self.whisper_client.speech_check_overlap_ms();
                        let overlap = overlap_ms > 0
                            && self.guided_grammar.is_none()
                            && self.whisper_client.filters_silence_artifacts()
                            && segment_ms <= overlap_ms;
                        let text = if overlap {
                            let wav = crate::pcm::wav_bytes_f32(&segment.samples);
                            let client = self.whisper_client.clone();
                            let (text, heard) = tokio::join!(
                                self.ghost_stream_final(id),
                                client.hears_speech_wav(&wav, true),
                            );
                            early_heard = Some(heard);
                            text
                        } else {
                            self.ghost_stream_final(id).await
                        };
                        if text.is_some() {
                            info!(
                                "The live stream's final came in {} ms",
                                transcribe_start.elapsed().as_millis()
                            );
                            final_by = "final";
                        }
                        text
                    }
                }
            }
            _ => None,
        };
        // A context written out is not what was said: transcribe in full,
        // which falls back to no context.
        let live_final = match live_final {
            Some(text)
                if self
                    .asr_context()
                    .is_some_and(|c| crate::cs::context::is_echo(&text, &c)) =>
            {
                info!("The live stream wrote out the context; transcribing in full");
                final_by = "http";
                None
            }
            other => other,
        };
        self.final_by = Some(final_by);
        let transcript = match live_final {
            Some(text) => {
                let needs_check = self.guided_grammar.is_none()
                    && self.whisper_client.filters_silence_artifacts()
                    && text.split_whitespace().count() <= crate::whisper::NO_SPEECH_CHECK_MAX_WORDS;
                let heard = match (needs_check, early_heard) {
                    (false, Some(_)) => {
                        debug!("Overlapped no-speech check not needed: {:?}", text);
                        None
                    }
                    (false, None) => None,
                    (true, Some(heard)) => heard,
                    (true, None) => {
                        let wav = crate::pcm::wav_bytes_f32(&segment.samples);
                        self.whisper_client.hears_speech_wav(&wav, false).await
                    }
                };
                if needs_check && heard == Some(false) {
                    info!("Dropping {:?}: the model hears no speech", text);
                    Err(crate::whisper::WhisperError::EmptyTranscription)
                } else {
                    if final_by == "final" {
                        info!("Committing the live stream's final");
                    }
                    Ok(text)
                }
            }
            None => {
                let segment_file = match segment_file.take() {
                    Some(file) => file,
                    None => save_temp_wav(self, &segment.samples)?,
                };
                let result = match self.asr_context() {
                    Some(context) => {
                        self.whisper_client
                            .transcribe_with_context(&segment_file, verify, Some(&context))
                            .await
                    }
                    None => {
                        self.whisper_client
                            .transcribe_checked(
                                &segment_file,
                                self.guided_grammar.as_deref(),
                                verify,
                            )
                            .await
                    }
                };
                if let Some(health) = &self.health {
                    use crate::whisper::WhisperError as E;
                    match &result {
                        Ok(_) | Err(E::EmptyTranscription) => {
                            health.asr_ok(crate::health::AsrPath::Http)
                        }
                        Err(
                            e
                            @ (E::ConnectionError(_) | E::HttpError(_) | E::TranscriptionError(_)),
                        ) => health.asr_failed(&e.to_string()),
                        Err(_) => {}
                    }
                }
                result
            }
        };
        let transcript = match transcript {
            Ok(text) => text,
            // An empty reply is silence or noise, not a failure.
            Err(crate::whisper::WhisperError::EmptyTranscription) => String::new(),
            // ASR down: a decision can still be heard by embedding.
            Err(e) if decision_audio.is_some() => {
                warn!("Transcription error during a decision: {}", e);
                self.decision_heard("", decision_audio).await;
                return Ok(());
            }
            Err(e) => {
                warn!("Transcription error: {}", e);
                self.send_event(StreamingEvent::Error(format!("Transcription error: {}", e)));
                self.ghost_clear();
                self.discard("transcription failed");
                return Err(StreamingEngineError::TranscriptionError(e.to_string()));
            }
        };

        drop(transcribing);
        let asr_done = (Instant::now(), self.mode.kind());
        info!("Transcription took {:?}", transcribe_start.elapsed());

        // Clean up temp file (if one was created)
        drop(segment_file);

        if self.mode.is_mute() {
            self.muted_heard(&transcript).await;
            return Ok(());
        }

        // An agent's own voice from the speakers, not the user's.
        let transcript = if self.say_echo.enabled && !transcript.is_empty() {
            use crate::say_echo::{self, Echo};
            let now = say_echo::now();
            let said = say_echo::recent(
                std::path::Path::new(&self.say_echo.log),
                now - self.say_echo.window_s,
            );
            match say_echo::check(&transcript, &said, now, self.say_playing.as_deref()) {
                Echo::None => transcript,
                Echo::All => {
                    info!("Heard an agent's say, dropped: {:?}", transcript);
                    self.ghost_clear();
                    self.discard("an agent speaking");
                    return Ok(());
                }
                Echo::Part(rest) => {
                    info!("Cut an agent's say from {:?}: {:?}", transcript, rest);
                    rest
                }
            }
        } else {
            transcript
        };

        // An open decision takes every utterance, in any mode.
        if decision_audio.is_some() && self.deciding() {
            self.decision_heard(&transcript, decision_audio).await;
            return Ok(());
        }
        if transcript.is_empty() {
            debug!("Empty transcript, skipping");
            self.ghost_clear();
            self.discard("no words heard");
            return Ok(());
        }

        // Checked before the filters, which strip what tells languages apart.
        // Only with commands on: the wake phrases are the way back.
        // Not while dictating a raw language: IPA is for any language.
        if self.commands.enabled
            && !self.mode.is_standby()
            && self.guided_grammar.is_none()
            && raw_decode.is_none()
        {
            let heard = &transcript;
            if let Some(language) = self
                .commands
                .sleep_on_language
                .iter()
                .find(|language| crate::wake::sounds_like(language, heard))
            {
                info!("Heard {}, standing by: {:?}", language, transcript);
                self.apply_wake(crate::wake::Wake::Off, &transcript);
                return Ok(());
            }
        }

        // Apply text filters (lowercase, remove punctuation, strict alphabet).
        // Bash mode bypasses them: the grammar already guarantees valid shell
        // syntax, and the filters would mangle it (lowercase/strip punctuation).
        let transcript = if self.guided_grammar.is_some() {
            crate::bash::clean(&transcript)
        } else if let Some(command) = crate::bash::at_prompt(&transcript)
            .filter(|_| self.typing_mode != TypingMode::None && run_blocking(self.shell_probe))
        {
            // Plain dictation into a shell prompt (bash_terminal off): a
            // misheard "tmux" is still tmux, "tmux attach" still `ts`.
            info!("Shell prompt: {:?} as {:?}", transcript, command);
            command
        } else if self.mode.is_dev() {
            // The dev letter and the command composer take the words as
            // said: "wait 0.5 seconds", "run ls -la", a letter's own commas.
            transcript.trim().to_string()
        } else {
            self.text_filters
                .apply(&transcript, self.language.as_deref())
        };
        if transcript.is_empty() {
            debug!("Transcript filtered out (empty after filters)");
            self.ghost_clear();
            self.discard("filtered out");
            return Ok(());
        }
        if let Some(journal) = &self.cs_journal {
            let ctx = crate::cs::mine::Context {
                commands: &self.commands,
                mode: self.mode.kind(),
                command_mode: self.command_paths.is_some(),
                vision: self.vision_enabled,
                guided: self.guided_grammar.is_some(),
                max_distance: self.cs.mine_max_distance,
            };
            journal.transcript(&ctx, &transcript);
        }

        // A sub-mode's enter phrase ("browse"): command mode, in that
        // sub-mode. Not from standby: only "command" wakes.
        if let Some(sub) = self
            .command_paths
            .as_ref()
            .filter(|_| !self.mode.is_standby())
            .and_then(|paths| {
                let modes = crate::submode::load_dir(&crate::submode::dir(&paths.actions));
                crate::submode::entered_by(&modes, &transcript).map(|m| m.name.clone())
            })
        {
            let decided = Instant::now();
            self.subtitle_command(&transcript);
            if !self.mode.is_command() {
                self.enter_command_mode(&transcript).await;
            }
            self.enter_sub_mode(&sub);
            self.dictation_command_timed(&format!("{sub}-mode"), &transcript, asr_done, decided);
            return Ok(());
        }
        // Also from standby: "command" is a way back in, like a wake phrase.
        if self.command_paths.is_some()
            && crate::command_mode::ENTER_PHRASES
                .contains(&crate::commands::normalize(&transcript).as_str())
        {
            let decided = Instant::now();
            if self.mode.is_standby() {
                self.apply_wake(crate::wake::Wake::On, &transcript);
            }
            self.subtitle_command(&transcript);
            self.enter_command_mode(&transcript).await;
            self.dictation_command_timed("command-mode", &transcript, asr_done, decided);
            return Ok(());
        }
        // "chant": command mode, chanting.
        if self.command_paths.is_some()
            && crate::chant::PHRASES.contains(&crate::commands::normalize(&transcript).as_str())
        {
            let decided = Instant::now();
            if self.mode.is_standby() {
                self.apply_wake(crate::wake::Wake::On, &transcript);
            }
            self.subtitle_command(&transcript);
            if !self.mode.is_command() {
                self.enter_command_mode(&transcript).await;
            }
            self.set_chant(Some(true));
            self.dictation_command_timed("chant-mode", &transcript, asr_done, decided);
            return Ok(());
        }
        // A colour said alone switches to the mode the LED shows in it.
        if let Some(colour) =
            crate::colour_mode::Colour::parse(&transcript).filter(|c| self.colour_available(*c))
        {
            let decided = Instant::now();
            self.subtitle_command(&transcript);
            self.switch_to_colour(colour, &transcript).await;
            let label = format!("colour:{}", colour.name());
            self.dictation_command_timed(&label, &transcript, asr_done, decided);
            return Ok(());
        }

        // "Set language ...": the language changes, nothing is typed.
        if !self.mode.is_standby() && !self.mode.is_dev() && !self.mode.is_vision() {
            if let Some(request) = self.language_request(&transcript, false) {
                let decided = Instant::now();
                self.subtitle_command(&transcript);
                self.select_language(request, &transcript).await;
                self.dictation_command_timed("language", &transcript, asr_done, decided);
                return Ok(());
            }
        }

        // A run command with `resume = true` is a wake phrase that also acts,
        // so it comes before the wake phrases: config can't remove a built-in
        // one ("ears on"), but can give it an action this way.
        if let Some(command @ crate::commands::Command::Run { .. }) =
            self.commands.parse(&transcript)
        {
            if self.run_resumes(&command) {
                let decided = Instant::now();
                self.run_command(&command, &transcript).await;
                self.apply_wake(crate::wake::Wake::On, &transcript);
                self.dictation_command_timed(&command.label(), &transcript, asr_done, decided);
                return Ok(());
            }
        }
        if let Some(wake) = self.wake.check_transcript(&transcript) {
            let decided = Instant::now();
            self.subtitle_command(&transcript);
            self.apply_wake(wake, &transcript);
            let label = format!("wake:{wake:?}").to_lowercase();
            self.dictation_command_timed(&label, &transcript, asr_done, decided);
            return Ok(());
        }
        if self.mode.is_standby() {
            // Only run commands act in standby; they do not resume typing.
            if let Some(command @ crate::commands::Command::Run { .. }) =
                self.commands.parse(&transcript)
            {
                let decided = Instant::now();
                self.subtitle_command(&transcript);
                self.run_command(&command, &transcript).await;
                self.dictation_command_timed(&command.label(), &transcript, asr_done, decided);
                return Ok(());
            }
            // Not typed, published or logged: standby hears everything.
            // Only captioned when subtitles are asked for in standby.
            self.subtitle_finished(&transcript);
            debug!("Standby: utterance ignored");
            return Ok(());
        }

        info!("Transcribed: {}", transcript);
        // What was said, commands included: viewers see why a key was pressed.
        self.subtitle_finished(&transcript);

        if self.mode.is_vision() {
            self.look(&transcript);
            return Ok(());
        }
        if self.mode.is_dev() {
            self.dev_heard(&transcript).await;
            return Ok(());
        }

        let guided_command = self.guided_grammar.is_some();
        // "... over": typed, then Enter, all from one utterance.
        let mut tail = None;
        let transcript = match self.commands.parse(&transcript) {
            _ if guided_command => transcript,
            Some(crate::commands::Command::Literal(rest)) => rest,
            // A raw language types the whole utterance: its text cannot be
            // cut where the words' tail command begins.
            None if raw_decode.is_some() => transcript,
            None => match self.commands.parse_tail(&transcript) {
                Some((body, crate::commands::Command::Literal(_))) => body,
                Some((body, command)) => {
                    info!("Ends in {} ({:?})", command.label(), transcript);
                    tail = Some((command, transcript, Instant::now()));
                    body
                }
                None => transcript,
            },
            Some(command) => {
                let decided = Instant::now();
                self.subtitle_command(&transcript);
                self.run_command(&command, &transcript).await;
                if command == crate::commands::Command::SignOff {
                    self.apply_wake(crate::wake::Wake::Off, &transcript);
                }
                self.dictation_command_timed(&command.label(), &transcript, asr_done, decided);
                return Ok(());
            }
        };
        if self.typing_mode != TypingMode::None && !self.typing_suspended && !guided_command {
            if tail.is_none() && self.commands.steer(&transcript).await {
                info!("Steered: {}", transcript);
                self.subtitle_command(&transcript);
                self.ghost_accept(&transcript).await;
                self.send_event(StreamingEvent::VoiceCommand {
                    name: "steer".into(),
                    text: transcript,
                });
                return Ok(());
            }
            if self.commands.text_fields_only {
                let field = self.text_field_focused();
                let class = crate::ghost::hyprland_active_class();
                if self.commands.route(field, class.as_deref()) == crate::commands::Route::Drop {
                    let reason = format!(
                        "no text field in {}",
                        class.as_deref().unwrap_or("the focused window")
                    );
                    self.ghost_clear();
                    self.discard_showing(&transcript, &reason);
                    return Ok(());
                }
            }
        }
        // The words were no command: type the raw language's text instead,
        // as its server wrote it (no word filters).
        let transcript = match raw_decode {
            Some(task) => match self.raw_text(task, &transcript).await {
                Some(text) => text,
                None => return Ok(()),
            },
            None => transcript,
        };
        let accumulated_before = self.accumulated_text.len();
        let accumulated_chars_before = self.accumulated_text.chars().count();
        let newly_committed = self.commit_transcript(&transcript);

        let typing = self
            .health
            .as_ref()
            .map(|h| h.enter(crate::health::Stage::Typing));
        let mut delivered = false;

        // Update progressive typing with the full accumulated text
        if self.ghost.is_some() {
            if self.typing_suspended {
                debug!("Typing suspended after earlier failure; ghost cleared, nothing committed");
                self.ghost_clear();
            } else if let Some(chars) = self.ghost_commit(&transcript) {
                self.note_typed(chars, accumulated_before);
                delivered = true;
            }
        } else if self.typing_suspended {
            debug!("Typing suspended after earlier failure; transcript kept, nothing injected");
        } else if guided_command {
            // Guided output is one complete command per VAD segment. Type it
            // directly even when progressive typing is disabled, while keeping
            // TypingMode::None as the explicit no-input mode (ws-listen,
            // `ears typing off`).
            if self.typing_mode != TypingMode::None && !newly_committed.is_empty() {
                let typing_start = Instant::now();
                let mode = self.typing_mode;
                let chars = newly_committed.chars().count();
                let outcome = run_blocking(|| TextInput::type_text(&newly_committed, mode))
                    .map(|()| chars)
                    .map_err(|e| {
                        crate::progressive_typing::ProgressiveTypingError::TextInputError(
                            e.to_string(),
                        )
                    });
                delivered = self.handle_typing_outcome(outcome, typing_start);
                self.send_enter_if_delivered(delivered, typing_start);
            }
        } else if self.config.progressive_typing && !newly_committed.is_empty() {
            let typing_start = Instant::now();
            let progressive_typing = &mut self.progressive_typing;
            let accumulated = &self.accumulated_text;
            let outcome = run_blocking(|| progressive_typing.update(accumulated));
            delivered = self.handle_typing_outcome(outcome, typing_start);
            if delivered {
                let chars = self.accumulated_text.chars().count() - accumulated_chars_before;
                self.note_typed(chars, accumulated_before);
            }
            self.send_enter_if_delivered(delivered, typing_start);
        }

        drop(typing);
        if let Some((command, heard, decided)) = tail {
            if delivered {
                if self.ghost.is_some() {
                    // The commit goes through the input method, the key
                    // through the compositor: let the text land first.
                    tokio::time::sleep(TAIL_KEY_DELAY).await;
                }
                self.subtitle_command(&heard);
                // Auto-Enter already pressed it after the text.
                if !(self.auto_enter && self.ghost.is_none()) {
                    self.press_command(&command, &heard);
                }
                if command == crate::commands::Command::SignOff {
                    self.apply_wake(crate::wake::Wake::Off, &heard);
                }
                self.dictation_command_timed(&command.label(), &heard, asr_done, decided);
            } else {
                info!(
                    "{} not pressed: the text before it was not typed",
                    command.label()
                );
            }
        }

        // Update stats
        let latency_ms = start_time.elapsed().as_millis() as u64;
        self.stats.segments_processed += 1;
        self.stats.total_latency_ms += latency_ms;
        if self.stats.segments_processed > 0 {
            self.stats.avg_latency_ms =
                self.stats.total_latency_ms / self.stats.segments_processed as u64;
        }

        // Send events
        self.send_event(StreamingEvent::TranscriptUpdate {
            committed: self.accumulated_text.clone(),
            uncommitted: String::new(),
        });

        let audio_path = self
            .keep_audio_dir
            .as_deref()
            .and_then(|dir| keep_segment_audio(dir, &segment.samples));

        self.send_event(StreamingEvent::SegmentCompleted {
            text: transcript,
            duration_ms: segment.end_ms - segment.start_ms,
            audio_path,
        });

        self.send_event(StreamingEvent::StatsUpdate {
            segments_processed: self.stats.segments_processed,
            avg_latency_ms: self.stats.avg_latency_ms,
        });

        info!(
            "Segment #{} total: {:?} (avg latency: {}ms)",
            self.stats.segments_processed,
            start_time.elapsed(),
            self.stats.avg_latency_ms
        );

        Ok(())
    }

    /// Mute (red): only the wake phrase and colour words act. Nothing else
    /// of what was heard is logged, captioned or published.
    async fn muted_heard(&mut self, transcript: &str) {
        if transcript.is_empty() {
            return;
        }
        if let Some(wake) = self.wake.check_transcript(transcript) {
            self.apply_wake(wake, transcript);
            return;
        }
        if let Some(colour) =
            crate::colour_mode::Colour::parse(transcript).filter(|c| self.colour_available(*c))
        {
            self.switch_to_colour(colour, transcript).await;
            return;
        }
        debug!("Muted: utterance ignored");
    }

    /// The raw decode's text for an utterance whose words (`heard`) were
    /// not a command; None (and the utterance discarded) when it failed or
    /// heard nothing.
    async fn raw_text(
        &mut self,
        mut task: AbortOnDrop<Result<String, crate::whisper::WhisperError>>,
        heard: &str,
    ) -> Option<String> {
        let started = Instant::now();
        let result = (&mut task.0).await;
        match result {
            Ok(Ok(text)) if !text.trim().is_empty() => {
                let text = text.trim().to_string();
                info!(
                    "Raw text (waited {} ms): {:?} for {:?}",
                    started.elapsed().as_millis(),
                    text,
                    heard
                );
                Some(text)
            }
            Ok(Ok(_)) | Ok(Err(crate::whisper::WhisperError::EmptyTranscription)) => {
                self.ghost_clear();
                self.discard_showing(heard, "the raw server heard nothing");
                None
            }
            Ok(Err(e)) => {
                warn!("Raw transcription error: {}", e);
                self.send_event(StreamingEvent::Error(format!(
                    "Raw transcription error: {}",
                    e
                )));
                self.ghost_clear();
                self.discard_showing(heard, "raw transcription failed");
                None
            }
            Err(e) => {
                warn!("Raw transcription task failed: {}", e);
                self.ghost_clear();
                self.discard_showing(heard, "raw transcription failed");
                None
            }
        }
    }

    /// Execute a spoken command in place of typing the utterance.
    /// Whether a run command also leaves standby (`resume = true`).
    fn run_resumes(&self, command: &crate::commands::Command) -> bool {
        let crate::commands::Command::Run { name, .. } = command else {
            return false;
        };
        self.commands
            .run
            .resolved()
            .iter()
            .any(|r| &r.name == name && r.resume)
    }

    async fn run_command(&mut self, command: &crate::commands::Command, heard: &str) {
        use crate::commands::Command;
        if let Command::Run { argv, .. } = command {
            self.run_program(command, argv, heard).await;
            return;
        }
        if self.typing_mode == TypingMode::None || self.typing_suspended {
            // No key is pressed, but the command is still published, so
            // socket consumers (talking-stick, fay) never lose an utterance.
            self.ghost_clear();
            info!(
                "Voice command {} not pressed: typing is off",
                command.label()
            );
            self.send_event(StreamingEvent::VoiceCommand {
                name: command.label(),
                text: heard.to_string(),
            });
            return;
        }
        // The ghost shows the command word; it must not be committed. When
        // `accept_ms == 0`, clear it immediately with zero visual hold; when
        // configured non-zero, flash the accept colour before pressing the key.
        if self.commands.accept_ms == 0 {
            self.ghost_clear();
        } else {
            self.ghost_accept(heard).await;
        }
        self.press_command(command, heard);
    }

    /// Press a key command's keys (or delete, for the delete commands).
    fn press_command(&mut self, command: &crate::commands::Command, heard: &str) {
        use crate::commands::Command;
        if matches!(
            command,
            Command::Undo | Command::Back(_) | Command::Backtrack
        ) {
            self.delete_typed(command, heard);
            return;
        }
        if let Command::Rewrite(rewrite) = command {
            self.rewrite_typed(rewrite, heard);
            return;
        }
        let start = Instant::now();
        let outcome = match command {
            Command::Enter | Command::SignOff => run_blocking(TextInput::send_enter),
            Command::NewLine => run_blocking(TextInput::send_new_line),
            Command::Keys(combo) => match crate::commands::key_sequence(
                self.commands
                    .keys_in(combo, crate::ghost::hyprland_active_class().as_deref()),
            ) {
                Some(sequence) => run_blocking(move || TextInput::send_key_sequence(&sequence)),
                None => return,
            },
            Command::Literal(_)
            | Command::Rewrite(_)
            | Command::Undo
            | Command::Back(_)
            | Command::Backtrack
            | Command::Run { .. } => return,
        }
        .map(|()| 0)
        .map_err(|e| {
            crate::progressive_typing::ProgressiveTypingError::TextInputError(e.to_string())
        });
        if self.handle_typing_outcome(outcome, start) {
            // Enter submitted (or a key changed) what was typed: nothing
            // before this point can be scratched any more.
            self.undo_marks.clear();
            info!("Voice command: {} ({:?})", command.label(), heard);
            crate::desktop::AudioFeedback::beep_done().ok();
            self.send_event(StreamingEvent::VoiceCommand {
                name: command.label(),
                text: heard.to_string(),
            });
        }
    }

    /// Start a run command's program (`[commands.run]`). Nothing is typed;
    /// the command is published in every mode, standby included, even if
    /// the program cannot be started.
    async fn run_program(
        &mut self,
        command: &crate::commands::Command,
        argv: &[String],
        heard: &str,
    ) {
        // Clear (or hold the accept colour) before spawning so we never flash
        // preedit into a window focused by the newly-launched program.
        if self.mode.is_standby()
            || self.typing_mode == TypingMode::None
            || self.typing_suspended
            || self.commands.accept_ms == 0
        {
            self.ghost_clear();
        } else {
            self.ghost_accept(heard).await;
        }
        match crate::commands::spawn_detached(argv) {
            Ok(pid) => {
                info!(
                    "Voice command: {} ran {:?} (pid {}, {:?})",
                    command.label(),
                    argv,
                    pid,
                    heard
                );
                crate::desktop::AudioFeedback::beep_done().ok();
            }
            Err(e) => warn!(
                "Voice command {}: cannot run {:?}: {}",
                command.label(),
                argv,
                e
            ),
        }
        self.send_event(StreamingEvent::VoiceCommand {
            name: command.label(),
            text: heard.to_string(),
        });
    }

    /// Report a segment that typed nothing.
    /// Whether a text field has keyboard focus, from the ears fcitx5 addon.
    /// None when the addon can't be asked.
    fn text_field_focused(&mut self) -> Option<bool> {
        let shown = match self.ghost.as_mut() {
            Some(ghost) => ghost.client.probe(),
            None => crate::ghost::GhostClient::new(crate::ghost::default_socket_path()).probe(),
        };
        shown
            .ok()
            .map(|shown| shown != crate::ghost::GhostDisplay::None)
    }

    fn discard(&mut self, reason: &str) {
        info!("Segment discarded: {}", reason);
        if let Some(subtitles) = self.subtitles.as_mut() {
            subtitles.clear();
        }
        self.send_event(StreamingEvent::SegmentDiscarded {
            reason: reason.to_string(),
        });
    }

    fn discard_showing(&mut self, heard: &str, reason: &str) {
        info!("Segment discarded: {}", reason);
        if let Some(subtitles) = self.subtitles.as_mut() {
            subtitles.dropped(crate::subtitles::Mode::Dictation, heard, reason);
        }
        self.send_event(StreamingEvent::SegmentDiscarded {
            reason: reason.to_string(),
        });
    }

    /// Commit the live stream's final instead of transcribing each VAD
    /// segment again (`final_correction = false`). Default: true.
    pub fn set_final_correction(&mut self, enabled: bool) {
        self.final_correction = enabled;
    }

    /// When the stream's last partial may stand in for its final
    /// (`final_from_partial`). Default: off.
    pub fn set_final_from_partial(&mut self, mode: crate::config::FinalFromPartial) {
        self.final_from_partial = mode;
    }

    /// Drop what agents said with `say` from what the mic heard.
    pub fn set_say_echo(&mut self, config: crate::say_echo::SayEchoConfig) {
        self.say_echo = config;
    }

    /// Remember a dictated utterance that reached the focused window, so
    /// "scratch that" can delete it. Typing into another window starts over.
    fn note_typed(&mut self, chars: usize, accumulated_len: usize) {
        if chars == 0 {
            return;
        }
        let window = (self.focus_probe)();
        if self.undo_marks.last().is_some_and(|m| m.window != window) {
            self.undo_marks.clear();
        }
        self.undo_marks.push(UndoMark {
            chars,
            accumulated_len,
            window,
        });
        if self.undo_marks.len() > UNDO_DEPTH {
            self.undo_marks.remove(0);
        }
    }

    /// Where the text ears may delete now begins in `accumulated_text`:
    /// the oldest remembered utterance. Only in the window it was typed
    /// into, and only when that window is known.
    fn deletable_start(&self) -> Result<usize, &'static str> {
        let (Some(first), Some(last)) = (self.undo_marks.first(), self.undo_marks.last()) else {
            return Err("nothing to delete");
        };
        let window = (self.focus_probe)();
        if window.is_none() || window != last.window {
            return Err("deleting only works in the window it was typed into");
        }
        if !self
            .accumulated_text
            .is_char_boundary(first.accumulated_len)
        {
            return Err("nothing to delete");
        }
        Ok(first.accumulated_len)
    }

    /// Where `accumulated_text` is cut to carry out a delete command.
    fn delete_cut(&self, command: &crate::commands::Command) -> Result<usize, &'static str> {
        use crate::commands::Command;
        let floor = self.deletable_start()?;
        let text = &self.accumulated_text;
        let cut = match command {
            Command::Undo => self.undo_marks.last().map_or(floor, |m| m.accumulated_len),
            Command::Back(n) => cut_words(text, floor, *n),
            Command::Backtrack => cut_sentence(text, floor),
            _ => return Err("not a delete command"),
        };
        let chars = text[cut..].chars().count();
        if chars == 0 {
            return Err("nothing to delete");
        }
        if chars > UNDO_MAX_CHARS {
            return Err("too long to delete");
        }
        Ok(cut)
    }

    /// "Scratch that", "back N" and "backtrack": delete dictated text with
    /// Backspace.
    fn delete_typed(&mut self, command: &crate::commands::Command, heard: &str) {
        let cut = match self.delete_cut(command) {
            Ok(cut) => cut,
            Err(reason) => {
                self.discard(reason);
                return;
            }
        };
        let start = Instant::now();
        let chars = self.accumulated_text[cut..].chars().count();
        let outcome = run_blocking(move || TextInput::send_backspaces(chars))
            .map(|()| 0)
            .map_err(|e| {
                crate::progressive_typing::ProgressiveTypingError::TextInputError(e.to_string())
            });
        if self.handle_typing_outcome(outcome, start) {
            self.forget_typed_after(cut);
            info!(
                "Voice command: {}, {} characters ({:?})",
                command.label(),
                chars,
                heard
            );
            crate::desktop::AudioFeedback::beep_done().ok();
            self.send_event(StreamingEvent::VoiceCommand {
                name: command.label(),
                text: heard.to_string(),
            });
        }
    }

    /// Where a correction's words start ([`crate::rewrite::Scope`]).
    fn rewrite_cut(&self, rewrite: &crate::rewrite::Rewrite) -> Result<usize, &'static str> {
        use crate::commands::Command;
        use crate::rewrite::Scope;
        let utterance = || self.delete_cut(&Command::Undo);
        match rewrite.scope {
            Scope::That => utterance(),
            Scope::Words(n) => self.delete_cut(&Command::Back(n)),
            Scope::Auto if !rewrite.joins() => utterance(),
            Scope::Auto => {
                // A join: a short utterance whole ("fore ground er"); a
                // single word joins the word before it (words said one at a
                // time); a longer sentence, its last two words.
                let words = utterance()
                    .map(|cut| self.accumulated_text[cut..].split_whitespace().count())
                    .unwrap_or(0);
                if (2..=crate::rewrite::WHOLE_UTTERANCE).contains(&words) {
                    utterance()
                } else {
                    self.delete_cut(&Command::Back(2))
                }
            }
        }
    }

    /// A correction said on its own ("no spaces", "camel case", "change
    /// that to ..."): erase the words it is about and type them rewritten.
    fn rewrite_typed(&mut self, rewrite: &crate::rewrite::Rewrite, heard: &str) {
        let cut = match self.rewrite_cut(rewrite) {
            Ok(cut) => cut,
            Err(reason) => {
                self.discard(reason);
                return;
            }
        };
        let region = self.accumulated_text[cut..].to_string();
        let core = region.trim();
        if core.is_empty() {
            self.discard("nothing to correct");
            return;
        }
        if rewrite.joins() && core.split_whitespace().count() < 2 {
            self.discard("nothing to join");
            return;
        }
        let lead = &region[..region.len() - region.trim_start().len()];
        let trail = &region[region.trim_end().len()..];
        let replacement = format!("{lead}{}{trail}", crate::rewrite::apply(&rewrite.op, core));
        if replacement == region {
            self.discard("already so");
            return;
        }
        // Only what changed is erased and typed: the common start stays.
        let same = region
            .chars()
            .zip(replacement.chars())
            .take_while(|(a, b)| a == b)
            .count();
        let erase = region.chars().count() - same;
        let retyped: String = replacement.chars().skip(same).collect();
        let mode = self.typing_mode;
        let start = Instant::now();
        let typed = retyped.clone();
        let outcome = run_blocking(move || {
            TextInput::send_backspaces(erase)?;
            if typed.is_empty() {
                Ok(())
            } else {
                TextInput::type_text(&typed, mode)
            }
        })
        .map(|()| 0)
        .map_err(|e| {
            crate::progressive_typing::ProgressiveTypingError::TextInputError(e.to_string())
        });
        if self.handle_typing_outcome(outcome, start) {
            self.forget_typed_after(cut);
            let before = self.accumulated_text.len();
            self.accumulated_text.push_str(&replacement);
            self.progressive_typing
                .set_typed_text(&self.accumulated_text);
            self.note_typed(replacement.chars().count(), before);
            info!(
                "Voice command: {}, {:?} as {:?}",
                rewrite.label(),
                core,
                replacement.trim()
            );
            crate::desktop::AudioFeedback::beep_done().ok();
            self.send_event(StreamingEvent::VoiceCommand {
                name: rewrite.label(),
                text: heard.to_string(),
            });
        }
    }

    /// Text from byte `cut` on is gone from the screen: drop it from the
    /// text ears believes it typed, and from the remembered utterances.
    fn forget_typed_after(&mut self, cut: usize) {
        self.accumulated_text.truncate(cut);
        self.undo_marks.retain(|m| m.accumulated_len < cut);
        if let Some(last) = self.undo_marks.last_mut() {
            last.chars = self.accumulated_text[last.accumulated_len..]
                .chars()
                .count();
        }
        self.progressive_typing
            .set_typed_text(&self.accumulated_text);
        if self.undo_marks.is_empty() && self.accumulated_text.is_empty() {
            if let Some(ghost) = self.ghost.as_mut() {
                ghost.committed_any = false;
            }
        }
    }

    /// Spoken commands to recognize.
    /// Also sets the wake phrases (`standby`) when commands are enabled.
    pub fn set_commands(&mut self, commands: crate::commands::VoiceCommands) {
        self.wake = if commands.enabled {
            Box::new(crate::wake::PhraseWake::new(
                &commands.standby,
                &commands.wake,
                &commands.sleep,
            ))
        } else {
            Box::new(crate::wake::NoWake)
        };
        self.commands = commands;
        self.exact_phrases = None;
    }

    /// `[cs]` settings: whether command mode and standby pass the phrases
    /// they listen for to the ASR as context.
    pub fn set_cs(&mut self, cs: crate::config::CsConfig) {
        self.cs = cs;
    }

    /// The ASR context for the utterance in progress: the phrases the mode
    /// listens for, in command mode and standby only (see
    /// [`crate::cs::context`]). None in dictation, bash mode and while a
    /// decision is open.
    pub(crate) fn asr_context(&mut self) -> Option<String> {
        if !self.cs.context || self.guided_grammar.is_some() || self.deciding() {
            return None;
        }
        crate::cs::context::for_mode(
            &self.mode,
            &self.commands,
            self.command_paths.is_some(),
            &self.cs,
        )
    }

    /// Keep the utterance journal for `ears cs mine` (`[cs] journal`).
    pub fn set_cs_journal(&mut self, journal: Option<crate::cs::mine::Journal>) {
        self.cs_journal = journal;
    }

    /// The whole commands of the current mode, for ending an utterance
    /// that is one of them at a short pause. None where partials do not
    /// decide anything (standby, vision) or nothing qualifies.
    pub(crate) fn exact_phrases(&mut self) -> Option<Arc<crate::endpoint::Phrases>> {
        use crate::vad_mode::Mode;
        let kind = self.mode.kind();
        if let Some((built, phrases)) = &self.exact_phrases {
            if *built == kind {
                return phrases.clone();
            }
        }
        let phrases = match &self.mode {
            Mode::Dictation => Some(crate::endpoint::dictation_phrases(
                &self.commands,
                self.command_paths.is_some(),
            )),
            Mode::Command(state) => Some(state.mode.phrases()),
            Mode::Ipa => Some(crate::endpoint::dictation_phrases(
                &self.commands,
                self.command_paths.is_some(),
            )),
            Mode::Standby | Mode::Vision | Mode::Dev | Mode::Mute => None,
        }
        .filter(|p| !p.is_empty())
        .map(Arc::new);
        self.exact_phrases = Some((kind, phrases.clone()));
        phrases
    }

    /// Replace the wake detector (e.g. with a wake word model).
    pub fn set_wake(&mut self, wake: Box<dyn crate::wake::WakeDetector>) {
        self.wake = wake;
    }

    /// Keep `path` in existence while in standby, so the shell prompt can
    /// show it. Removes a stale one now.
    pub fn set_standby_marker(&mut self, path: PathBuf) {
        self.mode_files.standby = Some(path);
        self.mode_files
            .publish_sub(self.mode.kind(), self.mode.sub_name());
    }

    pub fn is_standby(&self) -> bool {
        self.mode.is_standby()
    }

    /// The mode VAD is in.
    pub fn mode(&self) -> crate::vad_mode::ModeKind {
        self.mode.kind()
    }

    /// Change mode. Every change goes through here: it leaves the old mode
    /// (command mode's state, a look still running), takes the new one and
    /// publishes it ([`crate::vad_mode::ModeFiles`]). The cue and the
    /// switch published for the new mode are the caller's, as they depend
    /// on what asked for it (a wake phrase, a colour, `ears command`).
    fn set_mode(&mut self, to: crate::vad_mode::Mode) {
        use crate::vad_mode::ModeKind;
        let from = std::mem::replace(&mut self.mode, to);
        self.exact_phrases = None;
        self.last_activity = Instant::now();
        let (old, new) = (from.kind(), self.mode.kind());
        // IPA mode types the raw server's text, and previews it.
        let ipa = self
            .mode
            .is_ipa()
            .then(|| {
                self.languages
                    .as_ref()?
                    .ipa
                    .as_ref()
                    .map(|r| r.client.clone())
            })
            .flatten();
        if ipa.is_some() != self.raw_client.is_some() {
            self.raw_client = ipa;
            if self.raw_client.is_some() {
                // Typed as the raw server writes it: no shell grammar.
                self.use_grammar(None);
            }
            self.route_preview();
        }
        // Dropping command mode's state also stops loading its anchors.
        drop(from);
        let sub = match (new, self.buffer) {
            (ModeKind::Dev, crate::dev::Buffer::Compose) => Some("compose"),
            _ => self.mode.sub_name(),
        };
        self.mode_files.publish_sub(new, sub);
        if old == new {
            return;
        }
        info!("Mode: {} -> {}", old.label(), new.label());
        match old {
            ModeKind::Command => {
                info!("Command mode off: dictating again");
                self.send_event(StreamingEvent::VoiceCommand {
                    name: "dictation-mode".into(),
                    text: String::new(),
                });
            }
            ModeKind::Vision => {
                // A look still asking would take the next words as its answer.
                self.stop_look();
                info!("Vision mode off");
            }
            ModeKind::Dev => {
                info!("Dev mode off");
                if !std::mem::take(&mut self.dev_ended_by_helper) {
                    if let Some(command) = self.buffer_command() {
                        crate::dev::spawn(&command, "leave");
                    }
                }
            }
            ModeKind::Dictation | ModeKind::Standby | ModeKind::Ipa | ModeKind::Mute => {}
        }
    }

    /// Switch standby the way a wake phrase would, asked for over IPC
    /// (`ears standby on|off|toggle`), e.g. by a voice call that needs the
    /// words. The switch is cued and published like a spoken one.
    pub fn request_wake(&mut self, wake: crate::wake::Wake) {
        // A tool asking for the mode ears is already in (a call answered
        // while awake) gets no cue: only a spoken phrase is confirmed.
        if self.mode.kind().after_wake(wake) == self.mode.kind() {
            return;
        }
        self.apply_wake(wake, "");
    }

    /// Act on a wake phrase. One that asks for the current mode only
    /// repeats its tone, so it is confirmed but never typed. Standing by
    /// leaves any mode; waking goes back to dictation.
    fn apply_wake(&mut self, wake: crate::wake::Wake, heard: &str) {
        use crate::vad_mode::{Mode, ModeKind};
        let to = self.mode.kind().after_wake(wake);
        if to == self.mode.kind() {
            debug!("Wake phrase for the current mode: {:?}", wake);
            if self.mode.is_standby() {
                crate::desktop::AudioFeedback::beep_toggle_off().ok();
            } else {
                crate::desktop::AudioFeedback::beep_toggle_on().ok();
            }
            return;
        }
        self.set_mode(match to {
            ModeKind::Standby => Mode::Standby,
            ModeKind::Mute => Mode::Mute,
            _ => Mode::Dictation,
        });
        self.ghost_clear();
        let name = if self.mode.is_standby() {
            "standby"
        } else {
            "resume"
        };
        info!(
            "VAD {}",
            if self.mode.is_standby() {
                "in standby: listening for the wake phrase only"
            } else {
                "resumed typing"
            }
        );
        if self.mode.is_standby() {
            crate::desktop::AudioFeedback::beep_toggle_off().ok();
        } else {
            crate::desktop::AudioFeedback::beep_toggle_on().ok();
        }
        // Sent after the switch: always published, in either direction.
        self.send_event(StreamingEvent::VoiceCommand {
            name: name.to_string(),
            text: heard.to_string(),
        });
    }

    /// Commit a completed VAD transcript according to the active mode.
    ///
    /// Dictation mode preserves the historical space-separated accumulation
    /// used by progressive typing. Guided (bash) mode treats each segment as a
    /// fresh command and never carries text or typing agreement across
    /// segments.
    fn commit_transcript(&mut self, transcript: &str) -> String {
        self.local_agreement.reset();
        if self.guided_grammar.is_some() {
            self.progressive_typing.reset();
            self.accumulated_text.clear();
            self.accumulated_text.push_str(transcript);
            return transcript.to_string();
        }

        // Each VAD segment is a discrete utterance. Reset agreement state so
        // the previous segment's text doesn't interfere, then feed the
        // transcript twice to force LocalAgreement to commit it immediately.
        self.local_agreement.process(transcript.to_string());
        let (newly_committed, _uncommitted) = self.local_agreement.process(transcript.to_string());

        // Accumulate committed text across segments (space-separated)
        if !newly_committed.is_empty() {
            if !self.accumulated_text.is_empty() {
                self.accumulated_text.push(' ');
            }
            self.accumulated_text.push_str(&newly_committed);
        }

        newly_committed
    }

    /// Send Enter after typing when auto-Enter is on.
    ///
    /// Only after typing that we know completed: after a failure (including
    /// a timeout) the screen may hold a partial command, and submitting it
    /// would execute something nobody said.
    fn send_enter_if_delivered(&mut self, delivered: bool, typing_start: Instant) {
        if !(self.auto_enter && delivered) {
            return;
        }
        if let Err(e) = run_blocking(TextInput::send_enter) {
            // A failed Enter leaves target state uncertain too: the next
            // utterance must not append to and submit this one.
            self.handle_typing_outcome(
                Err(
                    crate::progressive_typing::ProgressiveTypingError::TextInputError(format!(
                        "Enter key failed: {e}"
                    )),
                ),
                typing_start,
            );
        }
    }

    /// Account for a progressive-typing attempt. Returns whether the text is
    /// known to have been delivered.
    ///
    /// On failure typing is *suspended*, not retried: a timed-out child may
    /// have delivered part of the text, so neither the engine nor the
    /// progressive typer can know what is on screen. Typing the next segment
    /// would append to that partial command, and auto-Enter would execute it.
    /// Transcription keeps running so the transcript history and clipboard
    /// stay useful; the user is told to check the target and restart
    /// listening to resume injection.
    fn handle_typing_outcome(
        &mut self,
        outcome: Result<usize, crate::progressive_typing::ProgressiveTypingError>,
        typing_start: Instant,
    ) -> bool {
        match outcome {
            Ok(chars) => {
                info!("Typed {} characters in {:?}", chars, typing_start.elapsed());
                self.stats.chars_typed += chars;
                true
            }
            Err(e) => {
                warn!(
                    "Progressive typing error after {:?}: {}; typing suspended until listening is restarted",
                    typing_start.elapsed(),
                    e
                );
                self.send_event(StreamingEvent::Error(format!(
                    "Typing error: {}. Output may be partial and was not retried. \
                     Typing is paused: check the target window, then restart listening to resume.",
                    e
                )));
                self.suspend_typing();
                false
            }
        }
    }

    /// Stop injecting text and Enter until [`StreamingEngine::resume_typing`]
    /// or a fresh engine. The progressive typer's notion of what is on screen
    /// is discarded because it is no longer trustworthy.
    fn suspend_typing(&mut self) {
        self.typing_suspended = true;
        if let Some(ref health) = self.health {
            health.set_typing_paused(true);
        }
        self.progressive_typing.reset();
    }

    /// Whether injection is currently paused after a typing failure.
    pub fn typing_suspended(&self) -> bool {
        self.typing_suspended
    }

    /// Explicitly resume injection after the user has checked the target.
    /// Starts the progressive typer from a clean slate so nothing already
    /// transcribed is replayed.
    pub fn resume_typing(&mut self) {
        self.typing_suspended = false;
        if let Some(ref health) = self.health {
            health.set_typing_paused(false);
        }
        self.progressive_typing.reset();
        self.local_agreement.reset();
        self.accumulated_text.clear();
    }

    /// Save audio samples to WAV file
    fn save_wav(&self, path: &std::path::Path, samples: &[f32]) -> Result<(), std::io::Error> {
        write_wav(path, samples)
    }
}

/// Most kept utterance clips retained in a keep-audio directory.
pub const KEEP_AUDIO_MAX: usize = 32;

/// Write a kept utterance clip into `dir` and prune the oldest beyond
/// [`KEEP_AUDIO_MAX`]. Failure only costs the audio: the transcript is still
/// delivered, without `audio_path`.
fn keep_segment_audio(dir: &std::path::Path, samples: &[f32]) -> Option<String> {
    let kept = std::fs::create_dir_all(dir).and_then(|()| {
        let file = tempfile::Builder::new()
            .prefix(&format!(
                "utterance_{}_",
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_millis())
                    .unwrap_or(0)
            ))
            .suffix(".wav")
            .tempfile_in(dir)?;
        write_wav(file.path(), samples)?;
        file.keep().map(|(_, path)| path).map_err(|e| e.error)
    });
    match kept {
        Ok(path) => {
            prune_kept_audio(dir, KEEP_AUDIO_MAX);
            Some(path.to_string_lossy().into_owned())
        }
        Err(e) => {
            warn!("Failed to keep utterance audio in {}: {}", dir.display(), e);
            None
        }
    }
}

fn prune_kept_audio(dir: &std::path::Path, keep: usize) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut clips: Vec<(std::time::SystemTime, PathBuf)> = entries
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| {
            p.extension().is_some_and(|x| x == "wav")
                && p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with("utterance_"))
        })
        .filter_map(|p| Some((std::fs::metadata(&p).ok()?.modified().ok()?, p)))
        .collect();
    if clips.len() <= keep {
        return;
    }
    clips.sort();
    for (_, old) in &clips[..clips.len() - keep] {
        let _ = std::fs::remove_file(old);
    }
}

use crate::pcm::{to_i16 as f32_to_i16, write_wav};

/// Where to cut `text` to delete its last `n` words and the space before
/// each, never before byte `floor`.
fn cut_words(text: &str, floor: usize, n: usize) -> usize {
    let region = &text[floor..];
    let mut cut = region.trim_end().len();
    for _ in 0..n {
        let without_word = region[..cut].trim_end_matches(|c: char| !c.is_whitespace());
        cut = without_word.trim_end().len();
        if cut == 0 {
            break;
        }
    }
    floor + cut
}

/// Where to cut `text` to delete its last sentence: just after the
/// sentence end before it, or everything from byte `floor` if there is none.
fn cut_sentence(text: &str, floor: usize) -> usize {
    let is_end = |c: char| matches!(c, '.' | '!' | '?' | '…');
    let region = &text[floor..];
    let body = region.trim_end().trim_end_matches(is_end);
    match body.rfind(is_end) {
        Some(i) => floor + i + body[i..].chars().next().map_or(1, char::len_utf8),
        None => floor,
    }
}

impl StreamingEngine {
    /// Send an event to listeners
    fn send_event(&self, event: StreamingEvent) {
        // In standby nothing is dictated: no cues, no ducking, nothing for
        // socket consumers, except the switch back.
        if (self.mode.is_standby() || self.mode.is_mute())
            && matches!(
                event,
                StreamingEvent::SpeechProbable
                    | StreamingEvent::SpeechStarted
                    | StreamingEvent::SpeechEnded
                    | StreamingEvent::SpeechRejected
                    | StreamingEvent::SegmentDiscarded { .. }
                    | StreamingEvent::TranscriptUpdate { .. }
                    | StreamingEvent::Partial { .. }
                    | StreamingEvent::SegmentCompleted { .. }
            )
        {
            return;
        }
        if let Some(tx) = &self.event_tx {
            let _ = tx.send(event);
        }
    }

    /// Get current statistics
    pub fn stats(&self) -> &StreamingStats {
        &self.stats
    }

    /// Get committed text
    pub fn committed_text(&self) -> &str {
        &self.accumulated_text
    }

    /// Reset the engine (start fresh)
    pub fn reset(&mut self) {
        self.focus_restore();
        self.audio_buffer.clear();
        self.vad_detector.reset();
        self.local_agreement.reset();
        self.progressive_typing.reset();
        self.accumulated_text.clear();
        self.stats = StreamingStats::default();
        self.was_speaking = false;
        self.was_probably_speaking = false;
        self.auto_enter = false;
        self.typing_suspended = false;
        if let Some(ref health) = self.health {
            health.set_typing_paused(false);
        }
        // Partials still in flight belong to the old session.
        if let Some(ghost) = self.ghost.as_mut() {
            ghost.clear();
            ghost.next_utterance();
            ghost.committed_any = false;
        }
    }

    /// Update configuration
    pub fn update_config(&mut self, config: StreamingConfig) {
        self.config = config;
    }

    /// Update typing configuration
    pub fn update_typing_config(&mut self, config: ProgressiveTypingConfig) {
        self.progressive_typing.set_config(config);
    }

    /// Update just the typing-related settings (progressive typing + auto-correction + mode)
    pub fn set_typing_enabled(
        &mut self,
        progressive: bool,
        auto_correction: bool,
        typing_mode: TypingMode,
        auto_enter: bool,
    ) {
        self.config.progressive_typing = progressive;
        self.config.auto_correction = auto_correction;
        self.auto_enter = auto_enter;
        self.typing_mode = typing_mode;
        self.progressive_typing.set_config(ProgressiveTypingConfig {
            enabled: progressive,
            auto_correction,
            typing_mode,
        });
        if typing_mode == TypingMode::None {
            // Muted: take down a ghost that is already on screen.
            self.ghost_clear();
            if let Some(ghost) = self.ghost.as_mut() {
                ghost.stream_cancel();
            }
        }
    }

    /// Hold or drop the input claim. The caller also switches typing off
    /// while it is held; this keeps partials decoding for the claimant.
    pub fn set_claimed(&mut self, claimed: bool) {
        self.claimed = claimed;
    }

    /// Update text filters and language
    pub fn set_text_filters(&mut self, filters: TextFilters, language: Option<String>) {
        self.text_filters = filters;
        // With runtime selection the route says which language the words
        // are in ([`Self::apply_language`]).
        if self.languages.is_none() {
            self.language = language;
        }
    }

    /// Keep every transcribed utterance as a WAV in `dir` and report its path
    /// on `SegmentCompleted`, for consumers that want the audio itself (e.g. a
    /// model that hears speech). At most [`KEEP_AUDIO_MAX`] clips are retained,
    /// so an absent consumer cannot fill the disk.
    pub fn set_keep_audio_dir(&mut self, dir: Option<PathBuf>) {
        self.keep_audio_dir = dir;
    }

    /// Update the configured guided grammar (bash mode, every utterance).
    /// `None` disables it; shell prompts may still get [`Self::set_shell_grammar`].
    pub fn set_guided_grammar(&mut self, grammar: Option<String>) {
        self.configured_grammar = grammar.clone();
        if grammar.is_some() || self.shell_grammar.is_none() {
            self.use_grammar(grammar);
        }
    }

    /// Grammar for utterances that start while a terminal at a shell prompt
    /// is focused (`bash_terminal`); `None` turns that off.
    pub fn set_shell_grammar(&mut self, grammar: Option<String>) {
        self.shell_grammar = grammar;
        if self.configured_grammar.is_none() && self.shell_grammar.is_none() {
            self.use_grammar(None);
        }
    }

    /// Choose the grammar of the utterance now starting. Speech aimed at a
    /// shell prompt is bash, unless ears is standing by (the wake phrase
    /// must stay hearable) or typing is off (nothing reaches the prompt).
    fn aim_grammar(&mut self) {
        if self.raw_client.is_some() {
            // A raw language is typed as its server writes it.
            self.use_grammar(None);
            return;
        }
        if self.configured_grammar.is_some() {
            return;
        }
        let Some(grammar) = self.shell_grammar.clone() else {
            return;
        };
        let probe = self.shell_probe;
        let aimed =
            !self.mode.is_standby() && self.typing_mode != TypingMode::None && run_blocking(probe);
        if aimed != self.guided_grammar.is_some() {
            info!(
                "{}",
                if aimed {
                    "Shell prompt focused: decoding as bash"
                } else {
                    "Left the shell prompt: plain dictation"
                }
            );
        }
        self.use_grammar(aimed.then_some(grammar));
    }

    fn use_grammar(&mut self, grammar: Option<String>) {
        if self.guided_grammar.is_some() != grammar.is_some() {
            // Dictation and command text must never bleed into each other.
            self.local_agreement.reset();
            self.progressive_typing.reset();
            self.accumulated_text.clear();
        }
        self.guided_grammar = grammar;
    }

    /// Allow command mode ("command" on its own), keeping its runtime files
    /// in `state_dir`. A marker left by an earlier run is removed.
    /// Also publishes the mode there from now on (`vad.command`,
    /// `vad.vision`, `mode.json`; see [`crate::vad_mode`]).
    pub fn set_command_mode_dir(&mut self, state_dir: &std::path::Path) {
        let _ = std::fs::remove_file(state_dir.join(crate::command_mode::LOADING));
        self.command_paths = Some(crate::command_mode::Paths::new(state_dir));
        self.exact_phrases = None;
        self.mode_files.dir = Some(state_dir.to_path_buf());
        self.mode_files
            .publish_sub(self.mode.kind(), self.mode.sub_name());
    }

    /// Allow vision mode (pink), from `[vision] enabled`.
    pub fn set_vision_enabled(&mut self, enabled: bool) {
        self.vision_enabled = enabled;
    }

    /// Allow dev mode (green and purple) through this helper ([`crate::dev`]).
    pub fn set_dev_command(&mut self, command: Option<String>) {
        self.dev_command = command;
    }

    /// Allow "new command" in command mode through this composer
    /// ([`crate::dev::compose_command`]).
    pub fn set_compose_command(&mut self, command: Option<String>) {
        self.compose_command = command;
    }

    /// The helper that has the buffer now: the dev letter or the composer.
    fn buffer_command(&self) -> Option<String> {
        match self.buffer {
            crate::dev::Buffer::Letter => self.dev_command.clone(),
            crate::dev::Buffer::Compose => self.compose_command.clone(),
        }
    }

    /// Whether `colour` is a mode here: pink and dev only when switched on.
    fn colour_available(&self, colour: crate::colour_mode::Colour) -> bool {
        use crate::colour_mode::Colour;
        match colour {
            Colour::Pink => self.vision_enabled,
            Colour::Dev => self.dev_command.is_some(),
            Colour::Orange => self.languages.as_ref().is_some_and(|l| l.ipa.is_some()),
            _ => true,
        }
    }

    /// Write live subtitles to `state_dir` while they are on
    /// ([`crate::subtitles`]); `on` turns them on now (config `subtitles`).
    pub fn set_subtitles_dir(
        &mut self,
        state_dir: &std::path::Path,
        on: bool,
        modes: &[crate::subtitles::Mode],
    ) {
        // A marker left on keeps on, with the configured modes.
        let on = on || state_dir.join(crate::subtitles::MARKER).exists();
        if on {
            if let Err(e) = crate::subtitles::set(state_dir, true, modes) {
                warn!("Cannot turn subtitles on: {}", e);
            }
        }
        self.subtitles = Some(crate::subtitles::Subtitles::new(state_dir, modes));
    }

    /// The mode subtitles are written for.
    fn subtitle_mode(&self) -> crate::subtitles::Mode {
        use crate::subtitles::Mode;
        use crate::vad_mode::ModeKind;
        if self
            .decisions
            .as_ref()
            .is_some_and(|d| d.current().is_some())
        {
            return Mode::Decide;
        }
        match self.mode.kind() {
            ModeKind::Standby | ModeKind::Mute => Mode::Standby,
            ModeKind::Command => Mode::Command,
            ModeKind::Dictation | ModeKind::Ipa | ModeKind::Vision | ModeKind::Dev => {
                Mode::Dictation
            }
        }
    }

    /// Show what was acted on as a command, highlighted.
    fn subtitle_command(&mut self, heard: &str) {
        let mode = self.subtitle_mode();
        if let Some(subtitles) = self.subtitles.as_mut() {
            subtitles.command(mode, heard);
        }
    }

    /// Command mode: the words that fired `action`.
    fn subtitle_fired(&mut self, heard: &str, action: &str) {
        let mode = self.subtitle_mode();
        if let Some(subtitles) = self.subtitles.as_mut() {
            subtitles.fired(mode, heard, action);
        }
    }

    /// Command mode: words that fired nothing, and what they came close to.
    fn subtitle_missed(&mut self, heard: &str, nearest: Option<&str>) {
        let mode = self.subtitle_mode();
        if let Some(subtitles) = self.subtitles.as_mut() {
            subtitles.missed(mode, heard, nearest);
        }
    }

    /// Show a committed transcript.
    fn subtitle_finished(&mut self, heard: &str) {
        let mode = self.subtitle_mode();
        if let Some(subtitles) = self.subtitles.as_mut() {
            subtitles.finished(mode, heard);
        }
    }

    /// Switch to the mode the LED shows in `colour` ([`crate::colour_mode`]).
    async fn switch_to_colour(&mut self, colour: crate::colour_mode::Colour, heard: &str) {
        use crate::colour_mode::Colour;
        info!(
            "Colour word {:?}: switching to {} ({})",
            heard,
            colour.label(),
            colour.name()
        );
        if !self.colour_available(colour) {
            // Orange without an IPA server, pink or dev switched off.
            warn!("{} is not set up here", colour.label());
            crate::desktop::AudioFeedback::beep_error().ok();
            return;
        }
        // Out of idle and mute as a wake phrase would, into dictation first.
        let asleep = self.mode.is_standby() || self.mode.is_mute();
        if colour == Colour::Pink {
            if asleep {
                self.apply_wake(crate::wake::Wake::On, heard);
            }
            self.enter_vision_mode();
            return;
        }
        if colour == Colour::Dev {
            if asleep {
                self.apply_wake(crate::wake::Wake::On, heard);
            }
            self.enter_dev_mode();
            return;
        }
        self.leave_vision_mode();
        self.leave_dev_mode();
        match colour {
            Colour::White => {
                if self.mode.is_mute() {
                    self.go_quiet(crate::vad_mode::Mode::Standby, "standby", heard);
                } else {
                    self.apply_wake(crate::wake::Wake::Off, heard);
                }
                return;
            }
            Colour::Red => {
                self.leave_command_mode();
                self.go_quiet(crate::vad_mode::Mode::Mute, "mute", heard);
                return;
            }
            Colour::Yellow => {
                if asleep {
                    self.apply_wake(crate::wake::Wake::On, heard);
                }
                if !self.mode.is_command() {
                    self.enter_command_mode(heard).await;
                } else {
                    crate::desktop::AudioFeedback::beep_done().ok();
                }
                return;
            }
            Colour::Blue | Colour::Orange | Colour::Green | Colour::Pink | Colour::Dev => {}
        }
        if asleep {
            self.apply_wake(crate::wake::Wake::On, heard);
        }
        self.leave_command_mode();
        self.set_mode(if colour == Colour::Orange {
            crate::vad_mode::Mode::Ipa
        } else {
            crate::vad_mode::Mode::Dictation
        });
        let green = colour == Colour::Green;
        // haios-voice-route owns the route: it switches typing and starts
        // the talking stick listener for green, and stops that same
        // listener for blue and orange. Starting one here, as before, left
        // it running after "blue", so speech was typed and sent to the
        // stick at once.
        let route = if green { "stick" } else { "cursor" };
        let argv: Vec<String> = if crate::colour_mode::on_path(crate::colour_mode::VOICE_ROUTE) {
            [
                "env",
                "HAIOS_VOICE_ROUTE_QUIET=1",
                crate::colour_mode::VOICE_ROUTE,
                route,
            ]
            .map(String::from)
            .to_vec()
        } else {
            // No router: typing only, through the running VAD's own switch.
            let ears = std::env::current_exe()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_else(|_| "ears".into());
            vec![
                ears,
                "typing".into(),
                if green { "off" } else { "on" }.into(),
            ]
        };
        if !self.voice_route {
            debug!("Route switch skipped: {:?}", argv);
        } else if let Err(e) = crate::commands::spawn_detached(&argv) {
            warn!("Cannot switch to the {} route: {}", route, e);
        }
        self.ghost_clear();
        crate::desktop::AudioFeedback::beep_done().ok();
        self.send_event(StreamingEvent::VoiceCommand {
            name: format!("colour-{}", colour.name()),
            text: heard.to_string(),
        });
    }

    /// Into idle or mute (`to`), cued and published as `name`.
    fn go_quiet(&mut self, to: crate::vad_mode::Mode, name: &str, heard: &str) {
        if self.mode.kind() == to.kind() {
            crate::desktop::AudioFeedback::beep_toggle_off().ok();
            return;
        }
        self.set_mode(to);
        self.ghost_clear();
        info!("VAD {}", self.mode.kind().label());
        crate::desktop::AudioFeedback::beep_toggle_off().ok();
        self.send_event(StreamingEvent::VoiceCommand {
            name: name.to_string(),
            text: heard.to_string(),
        });
    }

    /// Take decisions from `ears decide` in `state_dir`.
    pub fn set_decisions_dir(&mut self, state_dir: &std::path::Path) {
        self.decisions = Some(crate::decide::Decisions::new(state_dir));
    }

    /// A decision is open: utterances answer it.
    fn deciding(&mut self) -> bool {
        self.decisions.as_mut().is_some_and(|d| d.open().is_some())
    }

    /// Answer the open decision with what was said: by its words, else by
    /// embeddinggemma2 on its audio (either may be down), else as an answer
    /// of your own where the decision leaves room for one.
    async fn decision_heard(&mut self, transcript: &str, audio: Option<Vec<u8>>) {
        use crate::decide::Heard;
        self.ghost_clear();
        let Some(decision) = self.decisions.as_mut().and_then(|d| d.open().cloned()) else {
            return;
        };
        let said = transcript.trim();
        let mut heard = if said.is_empty() {
            Heard::Unclear
        } else {
            decision.hear(said)
        };
        let mut via = "words";
        // An exact decision acts (a click): a guess by sound must not.
        if heard == Heard::Unclear && !decision.exact {
            if let Some(i) = self
                .decision_by_embedding(&decision, audio.as_deref())
                .await
            {
                heard = Heard::Chose(i);
                via = "embedding";
            }
        }
        // An answer of your own is at least two words: a lone word or a
        // stray sound ("I.") is more likely noise than an answer.
        // An exact decision takes one word too ("three", "down"): its asker
        // reads those itself.
        let words = crate::commands::normalize(said)
            .split(' ')
            .filter(|w| !w.is_empty())
            .count();
        let custom = (heard == Heard::Unclear
            && decision.other
            && words >= if decision.exact { 1 } else { 2 })
        .then(|| said.to_string());
        info!(
            "Decision {:?}: heard {:?} as {:?} by {}{}",
            decision.question,
            said,
            heard,
            via,
            if custom.is_some() {
                " (own answer)"
            } else {
                ""
            }
        );
        let (choice, outcome) = match (&heard, &custom) {
            (Heard::Chose(i), _) => (Some(*i), "chose"),
            (Heard::Cancel, _) => (None, "cancel"),
            (Heard::Unclear, Some(_)) => (None, "custom"),
            (Heard::Unclear, None) => (None, "unclear"),
        };
        if let Some(journal) = &self.cs_journal {
            journal.decision(&decision.options, choice, outcome, said, via);
        }
        if let Some(decisions) = self.decisions.as_ref() {
            decisions.note(&crate::decide::Feedback {
                id: decision.id.clone(),
                outcome: outcome.into(),
                index: choice,
                heard: said.to_string(),
                via: via.into(),
            });
        }
        if outcome == "unclear" {
            self.subtitle_finished(said);
            crate::desktop::AudioFeedback::beep_error().ok();
            return;
        }
        let shown = choice
            .and_then(|i| decision.options.get(i).cloned())
            .or_else(|| custom.clone())
            .unwrap_or_else(|| "cancelled".to_string());
        self.subtitle_command(&shown);
        let answered = match self.decisions.as_mut() {
            Some(decisions) => decisions.answer(choice, custom),
            None => return,
        };
        match answered {
            Ok(_) => {
                if outcome == "cancel" {
                    crate::desktop::AudioFeedback::beep_toggle_off().ok();
                } else {
                    crate::desktop::AudioFeedback::beep_done().ok();
                }
                self.send_event(StreamingEvent::VoiceCommand {
                    name: "decision".into(),
                    text: shown,
                });
            }
            Err(e) => {
                warn!("Cannot answer the decision: {}", e);
                crate::desktop::AudioFeedback::beep_error().ok();
            }
        }
    }

    /// The option the utterance's audio is nearest to by embeddinggemma2,
    /// if one leads clearly. None when the server is down or unsure.
    async fn decision_by_embedding(
        &mut self,
        decision: &crate::decide::Decision,
        audio: Option<&[u8]>,
    ) -> Option<usize> {
        let audio = audio?;
        let paths = self.command_paths.as_ref()?;
        let server = match crate::command_mode::load_actions(&paths.actions) {
            Ok((file, _)) => file.server,
            Err(e) => {
                debug!("Decision by embedding: {}", e);
                return None;
            }
        };
        let embedder = crate::command_mode::Embedder::new(&server);
        let options = match &self.decision_vectors {
            Some((id, vectors)) if *id == decision.id => vectors.clone(),
            _ => {
                let mut vectors = Vec::new();
                for option in &decision.options {
                    match embedder.text(option).await {
                        Ok(v) => vectors.push(v),
                        Err(e) => {
                            info!("Decision by embedding unavailable: {}", e);
                            return None;
                        }
                    }
                }
                self.decision_vectors = Some((decision.id.clone(), vectors.clone()));
                vectors
            }
        };
        let u = match embedder.audio(audio).await {
            Ok(u) => u,
            Err(e) => {
                info!("Decision by embedding unavailable: {}", e);
                return None;
            }
        };
        let scores: Vec<f32> = options
            .iter()
            .map(|v| crate::command_mode::dot(v, &u))
            .collect();
        let pick = crate::decide::pick_by_scores(&scores);
        info!("Decision by embedding: scores {:?} -> {:?}", scores, pick);
        pick
    }

    /// Whether command mode is on.
    pub fn in_command_mode(&self) -> bool {
        self.mode.is_command()
    }

    /// Switch command mode as saying "command" would, asked for over IPC
    /// (`ears command on|off|toggle`; `None` toggles), e.g. by a voice call
    /// that needs the words. Asking for the current mode does nothing.
    /// Switch to a colour mode as saying the colour does (`ears colour`);
    /// `None` goes between orange (standby) and blue (dictation): blue from
    /// standby, orange from any other mode.
    pub async fn request_colour(&mut self, colour: Option<crate::colour_mode::Colour>) {
        use crate::colour_mode::Colour;
        let colour = colour.unwrap_or(if self.mode.is_standby() || self.mode.is_mute() {
            Colour::Blue
        } else {
            Colour::White
        });
        self.switch_to_colour(colour, "").await;
    }

    pub async fn request_command_mode(&mut self, on: Option<bool>) {
        let on = on.unwrap_or(!self.mode.is_command());
        if on == self.mode.is_command() {
            return;
        }
        if on {
            // As saying "command" does: from standby, it wakes first.
            if self.mode.is_standby() {
                self.apply_wake(crate::wake::Wake::On, "");
            }
            self.enter_command_mode("").await;
        } else {
            crate::desktop::AudioFeedback::beep_done().ok();
            self.leave_command_mode();
        }
    }

    /// Vision mode, from dictation or command mode (standby wakes first).
    fn enter_vision_mode(&mut self) {
        self.ghost_clear();
        if !self.mode.is_vision() {
            info!("Vision mode on: say what to find on screen");
            self.set_mode(crate::vad_mode::Mode::Vision);
        }
        crate::desktop::AudioFeedback::beep_done().ok();
    }

    fn leave_vision_mode(&mut self) {
        if self.mode.is_vision() {
            self.set_mode(crate::vad_mode::Mode::Dictation);
        }
    }

    /// Dev mode, from dictation, command or vision mode (standby wakes
    /// first): what is said next is a letter to the ears repo.
    fn enter_dev_mode(&mut self) {
        let Some(command) = self.dev_command.clone() else {
            return;
        };
        self.ghost_clear();
        if self.mode.is_dev() && self.buffer != crate::dev::Buffer::Letter {
            // The composer has the buffer: let it go before the letter opens.
            self.set_mode(crate::vad_mode::Mode::Dictation);
        }
        self.buffer = crate::dev::Buffer::Letter;
        if !self.mode.is_dev() {
            info!("Dev mode on: say the bug or the feature, then \"send\"");
            self.set_mode(crate::vad_mode::Mode::Dev);
            crate::dev::spawn(&command, "start");
        }
        crate::desktop::AudioFeedback::beep_done().ok();
    }

    fn leave_dev_mode(&mut self) {
        if self.mode.is_dev() {
            self.set_mode(crate::vad_mode::Mode::Dictation);
        }
    }

    /// "new command" (or edit, delete, undo) in command mode: the composer
    /// takes the buffer, and command mode comes back when it is done.
    fn enter_compose(&mut self, verb: &str, words: &str) {
        let Some(command) = self.compose_command.clone() else {
            info!("New command: no composer (ears-compose is not on PATH)");
            crate::desktop::AudioFeedback::beep_error().ok();
            return;
        };
        self.ghost_clear();
        if self.mode.is_dev() {
            self.set_mode(crate::vad_mode::Mode::Dictation);
        }
        self.buffer = crate::dev::Buffer::Compose;
        info!("Composer on: {} {:?}", verb, words);
        self.set_mode(crate::vad_mode::Mode::Dev);
        crate::dev::spawn_with(&command, &["start", verb, words]);
        crate::desktop::AudioFeedback::beep_done().ok();
    }

    /// An utterance in dev mode: a line of the letter, a correction, or
    /// the word that sends it (the helper tells which). The composer the
    /// same, with command mode (actions read again) after it.
    async fn dev_heard(&mut self, heard: &str) {
        let Some(command) = self.buffer_command() else {
            return;
        };
        let outcome = crate::dev::heard(&command, heard).await;
        info!("Dev mode: {:?} -> {:?}", heard, outcome);
        if outcome == crate::dev::Heard::Failed {
            self.buffer_failures += 1;
        } else {
            self.buffer_failures = 0;
        }
        match outcome {
            crate::dev::Heard::Kept => {}
            crate::dev::Heard::Failed
                if self.buffer == crate::dev::Buffer::Compose && self.buffer_failures >= 2 =>
            {
                // A composer that keeps failing would swallow every word:
                // back to command mode, where words work again.
                warn!("Composer failed twice in a row: back to command mode");
                self.buffer_failures = 0;
                crate::desktop::AudioFeedback::beep_error().ok();
                self.set_mode(crate::vad_mode::Mode::Dictation);
                self.buffer = crate::dev::Buffer::Letter;
                self.enter_command_mode("").await;
            }
            crate::dev::Heard::Failed => {
                crate::desktop::AudioFeedback::beep_error().ok();
            }
            crate::dev::Heard::Finished | crate::dev::Heard::Cancelled => {
                self.dev_ended_by_helper = true;
                self.set_mode(crate::vad_mode::Mode::Dictation);
                if self.buffer == crate::dev::Buffer::Compose {
                    self.buffer = crate::dev::Buffer::Letter;
                    self.enter_command_mode("").await;
                    return;
                }
                crate::desktop::AudioFeedback::beep_done().ok();
                self.send_event(StreamingEvent::VoiceCommand {
                    name: format!("dev-{:?}", outcome).to_lowercase(),
                    text: heard.to_string(),
                });
            }
        }
    }

    /// Stop the look still running, if any: one waiting for SAM, or whose
    /// guess was not answered. Only a process that is an `ears look`: the
    /// pid in a stale state file may belong to someone else by now.
    fn stop_look(&self) {
        let Some(dir) = self.mode_files.dir() else {
            return;
        };
        let running = std::fs::read_to_string(dir.join(crate::vision::FILE))
            .ok()
            .and_then(|s| serde_json::from_str::<crate::vision::State>(&s).ok())
            .and_then(|v| v.id.parse::<i32>().ok())
            .filter(|p| *p > 0 && *p != std::process::id() as i32);
        let Some(pid) = running else {
            return;
        };
        if !crate::vision::is_look(pid) {
            crate::vision::clear(dir);
            return;
        }
        // SAFETY: plain kill(2) of a pid just checked to be an ears look.
        unsafe { libc::kill(pid, libc::SIGTERM) };
    }

    /// Hand an utterance to `ears look`, replacing a look still running
    /// (one that is waiting for SAM, or whose guess was not answered).
    fn look(&mut self, heard: &str) {
        self.stop_look();
        let ears = std::env::current_exe()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|_| "ears".into());
        match crate::commands::spawn_detached(&[ears, "look".into(), heard.to_string()]) {
            Ok(pid) => info!("Looking for {:?} (pid {})", heard, pid),
            Err(e) => {
                warn!("Cannot start ears look: {}", e);
                crate::desktop::AudioFeedback::beep_error().ok();
            }
        }
    }

    async fn enter_command_mode(&mut self, heard: &str) {
        let Some(paths) = self.command_paths.clone() else {
            return;
        };
        self.leave_vision_mode();
        let started = Instant::now();
        // Not awaited on the embedding server: audio keeps flowing, and
        // until the text anchors are in, exact words still fire.
        match crate::command_mode::CommandMode::start_loading(paths.clone()) {
            Ok(mut mode) => {
                info!(
                    "Command mode on: {} actions, {} in {:?}",
                    mode.router.actions.len(),
                    if mode.ready() {
                        "ready"
                    } else {
                        "by exact words while the text anchors load,"
                    },
                    started.elapsed()
                );
                self.set_mode(crate::vad_mode::Mode::Command(Box::new(
                    crate::vad_mode::CommandState::new(mode),
                )));
                self.ghost_accept(heard).await;
                crate::desktop::AudioFeedback::beep_done().ok();
                self.send_event(StreamingEvent::VoiceCommand {
                    name: "command-mode".into(),
                    text: heard.to_string(),
                });
            }
            Err(e) => {
                warn!("Command mode unavailable: {}", e);
                self.ghost_clear();
                crate::desktop::AudioFeedback::beep_error().ok();
                self.send_event(StreamingEvent::Error(format!(
                    "Command mode unavailable: {e}"
                )));
            }
        }
    }

    /// Turn sub-mode `sub` of command mode on ([`crate::submode`]),
    /// command mode being on.
    fn enter_sub_mode(&mut self, sub: &str) {
        let entered = self.mode.command_mut().is_some_and(|m| m.enter_sub(sub));
        if !entered {
            warn!("No sub-mode {:?}", sub);
            return;
        }
        self.mode_files
            .publish_sub(self.mode.kind(), self.mode.sub_name());
        self.send_event(StreamingEvent::VoiceCommand {
            name: format!("{sub}-mode"),
            text: String::new(),
        });
    }

    fn leave_command_mode(&mut self) {
        // A chant is command mode's: it ends with it.
        if self.mode.is_command() {
            self.set_mode(crate::vad_mode::Mode::Dictation);
        }
    }

    /// Route a command-mode utterance to its action by embedding.
    async fn command_segment(&mut self, wav: &std::path::Path) {
        use crate::command_mode::Outcome;
        let Ok(bytes) = std::fs::read(wav) else {
            self.discard("segment audio unreadable");
            return;
        };
        let Some((embedder, ready)) = self
            .mode
            .command_mut()
            .map(|m| (m.embedder.clone(), m.ready()))
        else {
            return;
        };
        let clock = self.clock();
        let mut timing = clock.timing();
        // Heard both ways at once: the words, and the audio's embedding.
        // The words only count if they come back in time. While the text
        // anchors load the server is busy with them and nothing is routed
        // by embedding: the words alone.
        let started = Instant::now();
        let mut embedding = ready.then(|| {
            tokio::spawn(async move {
                let u = embedder.audio(&bytes).await;
                (u, Instant::now())
            })
        });
        let context = self.asr_context();
        let asr = tokio::time::timeout(
            COMMAND_ASR_BUDGET,
            self.whisper_client
                .transcribe_with_context(wav, false, context.as_deref()),
        )
        .await;
        timing.asr_ms = Some(clock.ms(Instant::now()));
        let words = match asr {
            Ok(Ok(text)) => text,
            Ok(Err(crate::whisper::WhisperError::EmptyTranscription)) => String::new(),
            Ok(Err(e)) => {
                warn!("Command mode: no words ({}), by embedding only", e);
                String::new()
            }
            Err(_) => {
                warn!(
                    "Command mode: the ASR took over {:?}, by embedding only",
                    COMMAND_ASR_BUDGET
                );
                String::new()
            }
        };
        // "config ipa", "set language english", "IPA": the language, not
        // an action.
        if let Some(request) = self.language_request(&words, true) {
            if let Some(task) = embedding.take() {
                task.abort();
            }
            self.subtitle_fired(&words, "language");
            self.select_language(request, &words).await;
            timing.action_ms = Some(clock.ms(Instant::now()));
            info!("Command timing: {} (language)", timing);
            return;
        }
        // An action's exact words fire it now: the embedding could only
        // agree, or lose to them (see `combine`). It still comes in for the
        // record and to teach the voice, after the action.
        let early = !self.wait_for_embedding
            && self
                .mode
                .command_mut()
                .is_some_and(|m| m.fires_by_words(&words));
        let mut embedding = embedding;
        let audio = match (early, embedding.take()) {
            (false, Some(task)) => {
                let (u, at) = Self::embedding_in(task).await;
                timing.embedding_ms = at.map(|at| clock.ms(at));
                u
            }
            (true, task) => {
                embedding = task;
                None
            }
            (false, None) => None,
        };
        if audio.is_none() && words.trim().is_empty() {
            crate::desktop::AudioFeedback::beep_error().ok();
            self.discard("neither words nor embedding");
            return;
        }
        let Some(mode) = self.mode.command_mut() else {
            return;
        };
        let (outcome, mut hearing) = mode.hear_with(audio, &words).await;
        timing.decision_ms = Some(clock.ms(Instant::now()));
        let top = |d: &Option<crate::command_mode::Decision>| {
            d.as_ref().map_or("-".to_string(), |d| {
                d.votes
                    .iter()
                    .take(3)
                    .map(|(name, share)| format!("{name} {:.0}%", share * 100.0))
                    .collect::<Vec<_>>()
                    .join(", ")
            })
        };
        info!(
            "Command mode: {:?} by {} in {:?} (heard {:?}; audio: {}; text: {})",
            outcome,
            hearing.by.unwrap_or("-"),
            started.elapsed(),
            hearing.words,
            top(&hearing.audio),
            if early {
                "- (by words, not waiting for the audio)".to_string()
            } else {
                top(&hearing.text)
            }
        );
        if let Some(journal) = &self.cs_journal {
            journal.command(&outcome, &hearing);
        }
        let fired = match &outcome {
            Outcome::Fire { name, .. } => Some(name.clone()),
            _ => None,
        };
        let acted = match outcome {
            Outcome::Fire { name, effect } => {
                self.subtitle_fired(&hearing.words, &name);
                self.fire_effect(&name, effect).await;
                true
            }
            Outcome::Taught(name) => {
                self.subtitle_fired(&hearing.words, &name);
                info!("Command mode: learned a new way to say {}", name);
                crate::desktop::AudioFeedback::beep_done().ok();
                true
            }
            Outcome::Forgot(name) => {
                self.subtitle_fired(&hearing.words, "wrong");
                info!("Command mode: forgot the last recording of {:?}", name);
                crate::desktop::AudioFeedback::beep_done().ok();
                true
            }
            Outcome::Nothing => {
                // Say what was heard, so a command that does not exist (or
                // was misheard) is plain to see.
                self.discard("no action is a confident match");
                self.subtitle_missed(&hearing.words, hearing.nearest.as_deref());
                false
            }
        };
        if acted {
            timing.action_ms = Some(clock.ms(Instant::now()));
        }
        if let Some(task) = embedding {
            let (u, at) = Self::embedding_in(task).await;
            timing.embedding_ms = at.map(|at| clock.ms(at));
            if let Some(u) = u {
                match (self.mode.command_mut(), &self.command_paths) {
                    (Some(mode), _) => mode.heard_audio(&mut hearing, fired.as_deref(), u),
                    // The action left command mode: the vote is not
                    // needed, only what the voice taught.
                    (None, Some(paths)) => {
                        if let Some(name) = fired.as_deref().filter(|_| hearing.by == Some("words"))
                        {
                            crate::command_mode::CommandMode::remember_after(paths, name, u);
                        }
                    }
                    (None, None) => {}
                }
            }
        }
        info!(
            "Command timing: {} (by {})",
            timing,
            hearing.by.unwrap_or("-")
        );
        hearing.timing = Some(timing);
        if let Some(paths) = &self.command_paths {
            crate::command_mode::write_last(&paths.state_dir, &hearing);
        }
    }

    /// The audio embedding a command-mode utterance spawned, and when it
    /// came in (None if it failed).
    async fn embedding_in(
        task: tokio::task::JoinHandle<(crate::command_mode::Result<Vec<f32>>, Instant)>,
    ) -> (Option<Vec<f32>>, Option<Instant>) {
        match task.await {
            Ok((Ok(u), at)) => (Some(u), Some(at)),
            Ok((Err(e), _)) => {
                warn!("Command mode: {}", e);
                (None, None)
            }
            Err(e) => {
                warn!("Command mode: the audio embedding stopped: {}", e);
                (None, None)
            }
        }
    }

    /// The zero of this segment's stage timing: when VAD called it ended
    /// (now, if that was not seen).
    fn clock(&self) -> crate::command_mode::Clock {
        let (ended, silence_ms) = self.ended.unwrap_or_else(|| {
            (
                Instant::now(),
                self.vad_detector.config().max_silence_duration_ms,
            )
        });
        crate::command_mode::Clock { ended, silence_ms }
    }

    /// Log and record (in `command-last.json`) the stage timing of a voice
    /// command said outside command mode. `asr`: when the transcript was
    /// in, and in which mode; `decided`: when it was known to be this
    /// command.
    fn dictation_command_timed(
        &mut self,
        label: &str,
        heard: &str,
        (asr, heard_in): (Instant, crate::vad_mode::ModeKind),
        decided: Instant,
    ) {
        let clock = self.clock();
        let timing = crate::command_mode::Timing {
            asr_ms: Some(clock.ms(asr)),
            decision_ms: Some(clock.ms(decided)),
            action_ms: Some(clock.ms(Instant::now())),
            final_by: self.final_by,
            ..clock.timing()
        };
        info!("Command timing: {} ({})", timing, label);
        if let Some(paths) = &self.command_paths {
            crate::command_mode::write_last(
                &paths.state_dir,
                &crate::command_mode::DictationCommand {
                    mode: heard_in,
                    command: label.to_string(),
                    words: heard.to_string(),
                    timing,
                },
            );
        }
    }

    /// Do what a command-mode action does.
    async fn fire_effect(&mut self, name: &str, effect: crate::command_mode::Effect) {
        use crate::command_mode::Effect;
        match effect {
            Effect::Keys(combo) => {
                self.run_command(&crate::commands::Command::Keys(combo), name)
                    .await
            }
            Effect::Run(argv) => {
                let command = crate::commands::Command::Run {
                    name: name.to_string(),
                    argv: argv.clone(),
                };
                self.run_program(&command, &argv, name).await;
            }
            Effect::Colour(colour) => self.switch_to_colour(colour, name).await,
            Effect::Leave => {
                crate::desktop::AudioFeedback::beep_done().ok();
                self.leave_command_mode();
            }
            Effect::Chant => {
                crate::desktop::AudioFeedback::beep_done().ok();
                self.set_chant(None);
            }
            Effect::Sub(sub) => {
                crate::desktop::AudioFeedback::beep_done().ok();
                self.enter_sub_mode(&sub);
            }
            Effect::Agent(intent) => {
                let program = self
                    .mode
                    .command_mut()
                    .map(|m| m.agent.clone())
                    .unwrap_or_default();
                if intent.trim().is_empty() || program.is_empty() {
                    info!("Agent: nothing to hand over (no words, and no miss before)");
                    crate::desktop::AudioFeedback::beep_error().ok();
                    return;
                }
                let mut argv = program;
                argv.push(intent);
                let command = crate::commands::Command::Run {
                    name: name.to_string(),
                    argv: argv.clone(),
                };
                self.run_program(&command, &argv, name).await;
            }
            Effect::Compose { verb, words } => self.enter_compose(&verb, &words),
            Effect::Nothing | Effect::Wrong => {}
        }
    }

    /// Check if VAD is currently detecting speech
    pub fn is_speaking(&self) -> bool {
        self.vad_detector.is_speaking()
    }
}

mod chant;
#[cfg(test)]
mod tests;

#[cfg(test)]
mod endpoint_command_tests {
    use super::*;
    use std::time::Duration;

    fn fake_ghost_socket(dir: &std::path::Path) -> (PathBuf, std::sync::mpsc::Receiver<String>) {
        use std::io::{BufRead, Write};
        let path = dir.join("ghost_fast.sock");
        let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { return };
                let mut w = stream.try_clone().unwrap();
                for line in std::io::BufReader::new(stream).lines() {
                    let Ok(line) = line else { break };
                    let reply: &[u8] = if line == "S" {
                        b"OK preedit TestApp\n"
                    } else {
                        b"OK preedit\n"
                    };
                    let _ = tx.send(line);
                    let _ = w.write_all(reply);
                }
            }
        });
        (path, rx)
    }

    fn make_engine(
        dir: &std::path::Path,
        vad: VadConfig,
    ) -> (
        StreamingEngine,
        std::sync::mpsc::Receiver<String>,
        mpsc::UnboundedReceiver<StreamingEvent>,
    ) {
        crate::desktop::AudioFeedback::set_volume(0);
        let mut engine = StreamingEngine::new(
            Arc::new(WhisperClient::new("http://127.0.0.1:9")),
            StreamingConfig::default(),
            vad,
            ProgressiveTypingConfig::default(),
            dir.to_path_buf(),
        )
        .unwrap();
        let (tx, rx) = mpsc::unbounded_channel();
        engine.set_event_sender(tx);
        engine.typing_mode = TypingMode::Wtype;
        let (path, lines) = fake_ghost_socket(dir);
        engine.set_ghost_client(Some(crate::ghost::GhostClient::with_focus_probe(
            path,
            || Some("TestApp".to_string()),
        )));
        assert_eq!(lines.recv().unwrap(), "S");
        (engine, lines, rx)
    }

    fn silence_with_stream_tail(
        engine: &mut StreamingEngine,
        text: &str,
        lag_ms: Option<u64>,
    ) -> (u64, Option<crate::endpoint::Ending>) {
        for _ in 0..4 {
            let outcome = engine.vad_detector.inject_probability(0.9);
            engine.handle_vad_outcome(outcome);
        }
        let ghost = engine.ghost.as_mut().unwrap();
        let u = ghost.utterance;
        ghost.stream_tail = lag_ms.map(|lag_ms| ghost::StreamTail {
            id: 1,
            utterance: u,
            text: text.into(),
            audio_ms: 400,
            lag_ms,
        });
        engine.ending = None;
        let mut frames = 0;
        let ended_as = loop {
            frames += 1;
            let current_ending = engine.early_end.map(|(e, _, _)| e);
            let outcome = engine.vad_detector.inject_probability(0.0);
            if engine.handle_vad_outcome(outcome).is_some() {
                break current_ending;
            }
            engine.aim_early_end();
            assert!(frames < 200, "never ended");
        };
        engine.ghost.as_mut().unwrap().next_utterance();
        (frames * 32, ended_as)
    }

    #[test]
    fn test_clause_settled_fallback_ends_smoothly_without_cutting_hesitations() {
        use crate::endpoint::Ending;
        let dir = tempfile::tempdir().unwrap();
        let vad = VadConfig {
            min_speech_duration_ms: 96,
            max_silence_duration_ms: 1200,
            pre_speech_buffer_ms: 64,
            command_silence_ms: 400,
            finished_silence_ms: 700,
            exact_silence_ms: 150,
            ..VadConfig::default()
        };
        let (mut engine, _lines, _rx) = make_engine(dir.path(), vad.clone());

        // Settled 2+ word unpunctuated clause with stream keeping pace -> finished_silence_ms (704 ms).
        assert_eq!(
            silence_with_stream_tail(&mut engine, "that works for me", Some(20)),
            (704, Some(Ending::Clause))
        );
        // Genuine hesitation / GOES_ON ending waits the full max_silence_duration_ms.
        assert_eq!(
            silence_with_stream_tail(&mut engine, "our config uh and", Some(20)),
            (1216, None)
        );
        // Single unpunctuated word waits the full max_silence_duration_ms.
        assert_eq!(
            silence_with_stream_tail(&mut engine, "hello", Some(20)),
            (1216, None)
        );
        // Lagging stream (> STREAM_PACE_MS) cannot trust unchanged partial -> full wait.
        assert_eq!(
            silence_with_stream_tail(&mut engine, "that works for me", Some(500)),
            (1216, None)
        );
        // Floor dominates when unchanged_after exceeds finished_silence_ms
        // (min_step 150 + lag 100 + margin 100 = 350 ms > finished 200 ms -> 352 ms).
        engine.vad_detector = VadSegmentDetector::new(VadConfig {
            finished_silence_ms: 200,
            ..vad.clone()
        })
        .unwrap();
        assert_eq!(
            silence_with_stream_tail(&mut engine, "ship it now", Some(100)),
            (352, Some(Ending::Clause))
        );
        // Disabled finished_silence_ms (0) disables clause fallback too.
        engine.vad_detector = VadSegmentDetector::new(VadConfig {
            finished_silence_ms: 0,
            ..vad
        })
        .unwrap();
        assert_eq!(
            silence_with_stream_tail(&mut engine, "ship it now", Some(20)),
            (1216, None)
        );
    }

    #[tokio::test]
    async fn test_run_command_respects_accept_ms_zero_and_nonzero() {
        let dir = tempfile::tempdir().unwrap();
        let (mut engine, lines, mut rx) = make_engine(dir.path(), VadConfig::default());
        engine.focus_probe = || Some("0xa".into());
        // With accept_ms = 0: clears immediately and fires with zero visual sleep.
        engine.set_commands(crate::commands::VoiceCommands {
            enabled: true,
            accept_ms: 0,
            ..Default::default()
        });
        engine.ghost.as_mut().unwrap().showing = true;

        let started = Instant::now();
        engine
            .run_command(&crate::commands::Command::Undo, "Scratch that.")
            .await;
        let elapsed = started.elapsed();

        assert!(
            elapsed < Duration::from_millis(80),
            "accept_ms = 0 must not sleep before firing, took {:?}",
            elapsed
        );
        let sent: Vec<String> = lines.try_iter().filter(|l| l != "S").collect();
        assert_eq!(sent, vec!["X"], "ghost cleared directly with no flash hold");
        let mut discarded = false;
        while let Ok(ev) = rx.try_recv() {
            if matches!(ev, StreamingEvent::SegmentDiscarded { .. }) {
                discarded = true;
            }
        }
        assert!(discarded, "press_command must have executed immediately");

        // With accept_ms > 0: flashes accept colour and clears before firing.
        engine.set_commands(crate::commands::VoiceCommands {
            enabled: true,
            accept_ms: 60,
            ..Default::default()
        });
        engine.ghost.as_mut().unwrap().showing = true;
        let started = Instant::now();
        engine
            .run_command(&crate::commands::Command::Undo, "Scratch that.")
            .await;
        assert!(
            started.elapsed() >= Duration::from_millis(50),
            "non-zero accept_ms should hold before firing"
        );
        let sent: Vec<String> = lines.try_iter().filter(|l| l != "S").collect();
        assert_eq!(sent, vec!["F 13 Scratch that.", "X"]);
    }

    #[tokio::test]
    async fn test_run_program_respects_accept_ms_before_spawning() {
        let dir = tempfile::tempdir().unwrap();
        let (mut engine, lines, _rx) = make_engine(dir.path(), VadConfig::default());
        let marker = dir.path().join("launched");
        let argv = vec![
            "sh".into(),
            "-c".into(),
            format!("printf 'ran\\n' > {}", marker.display()),
        ];
        let cmd = crate::commands::Command::Run {
            name: "friend-wake".into(),
            argv: argv.clone(),
        };

        // With accept_ms > 0: flashes and clears ghost BEFORE spawning so
        // preedit never leaks into a newly focused window.
        engine.set_commands(crate::commands::VoiceCommands {
            enabled: true,
            accept_ms: 60,
            ..Default::default()
        });
        let started = Instant::now();
        engine.run_program(&cmd, &argv, "Hey friend.").await;
        assert!(
            started.elapsed() >= Duration::from_millis(50),
            "non-zero accept_ms should complete before spawning"
        );
        for _ in 0..200 {
            if std::fs::read_to_string(&marker).is_ok_and(|s| s == "ran\n") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(std::fs::read_to_string(&marker).unwrap(), "ran\n");
        let sent: Vec<String> = lines.try_iter().filter(|l| l != "S").collect();
        assert_eq!(sent, vec!["F 11 Hey friend.", "X"]);

        // With accept_ms = 0: zero hold and ghost clears directly before spawn.
        std::fs::remove_file(&marker).unwrap();
        engine.set_commands(crate::commands::VoiceCommands {
            enabled: true,
            accept_ms: 0,
            ..Default::default()
        });
        engine.ghost.as_mut().unwrap().showing = true;
        let started = Instant::now();
        engine.run_program(&cmd, &argv, "Hey friend.").await;
        assert!(
            started.elapsed() < Duration::from_millis(80),
            "accept_ms = 0 must have zero visual sleep"
        );
        let sent: Vec<String> = lines.try_iter().filter(|l| l != "S").collect();
        assert_eq!(sent, vec!["X"]);
    }
}
