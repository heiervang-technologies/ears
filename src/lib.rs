//! ears - Production-grade speech recognition daemon for Linux
//!
//! This library provides configuration, state management, process control,
//! and whisper.cpp integration for speech recognition.

// Audio device discovery
pub mod agc;
pub mod audio;
pub mod chant;
pub mod colour_mode;
pub mod command_mode;
pub mod commands;
pub mod cs;
pub mod decide;
pub mod dev;
pub mod endpoint;
pub mod pointer;
pub mod say_echo;
pub mod vision;

// Iteration 1: Configuration
pub mod config;
pub mod language;

// Iteration 2: State management and process control
pub mod feed;
pub mod level;
pub mod lock;
pub mod log_rotate;
pub mod mic_check;
pub mod one_word;
pub mod pcm;
pub mod process;
pub mod prompt;
pub mod rewrite;
pub mod state;
pub mod submode;
pub mod subtitles;

// Iteration 4: Whisper integration
pub mod whisper;

// Iteration 6: Desktop integration
pub mod desktop;

// Iteration 7: TUI
pub mod tui;

// Iteration 8: Streaming transcription with VAD
pub mod continuous;
pub mod continuous_capture;
pub mod ducker;
pub mod freeze;
pub mod ghost;
pub mod ghost_style;
pub mod health;
pub mod health_report;
pub mod progressive_typing;
pub mod stream_client;
pub mod streaming;
pub mod streaming_engine;
pub mod vad;
pub mod vad_mode;
pub mod wake;

// Iteration 9: Text filters
pub mod text_filters;

// WebSocket audio input
pub mod ws_input;

// Re-exports from Iteration 1
pub use config::Config;

// Re-exports from Iteration 2
pub use lock::{FileLock, LockError};
pub use process::{ProcessError, ProcessManager};
pub use state::{State, StateError, StateManager, StateResetGuard};

// Re-exports from Iteration 4
pub use whisper::{WhisperClient, WhisperError};

// Re-exports from Iteration 6
pub use desktop::{AudioFeedback, KeyboardLayout, Notifications, TextInput, TypingMode, Urgency};

// Re-exports from Iteration 8
pub use streaming::{
    AudioBuffer, LocalAgreementPolicy, StreamingConfig, StreamingError, TranscriptChunk,
};
pub use vad::{SileroVad, SpeechSegment, VadConfig, VadError, VadResult, VadSegmentDetector};

// Re-exports from Iteration 9
pub use text_filters::TextFilters;
pub mod focus_target;
pub mod ipc;
pub mod typing_switch;

// Re-export audio constants
pub use whisper::WAV_HEADER_SIZE;

pub mod bash;
mod ghost_terminal;
pub mod shell_focus;

pub mod pipeline;
