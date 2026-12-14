//! TUI (Terminal User Interface) module
//!
//! Provides an interactive terminal interface for ears with vim-style navigation.

mod app;
mod event;
pub mod theme;
pub mod ui; // Make ui module public for testing

pub use app::{App, ClickAction, ClickableRegion, EditableField, Panel};
pub use event::{Event, EventHandler};

use anyhow::Result;
use crossterm::{
    event::{DisableMouseCapture, EnableMouseCapture},
    execute,
    terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen},
};
use ratatui::{backend::CrosstermBackend, Terminal};
use std::io;
use std::sync::Arc;
use tokio::sync::{mpsc, watch};

use crate::config::Config;
use crate::continuous_capture::{ContinuousCapture, ContinuousCaptureConfig};
use crate::progressive_typing::ProgressiveTypingConfig;
use crate::state::{State as EarsState, StateManager};
use crate::streaming::StreamingConfig;
use crate::streaming_engine::{StreamingEngine, StreamingEvent};
use crate::vad::VadConfig;
use crate::whisper::WhisperClient;
use crate::KeyboardLayout;

/// Initialize the terminal for TUI mode
pub fn init_terminal() -> Result<Terminal<CrosstermBackend<io::Stdout>>> {
    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen, EnableMouseCapture)?;
    let backend = CrosstermBackend::new(stdout);
    let terminal = Terminal::new(backend)?;
    Ok(terminal)
}

/// Restore the terminal to its original state
pub fn restore_terminal(terminal: &mut Terminal<CrosstermBackend<io::Stdout>>) -> Result<()> {
    disable_raw_mode()?;
    execute!(
        terminal.backend_mut(),
        LeaveAlternateScreen,
        DisableMouseCapture
    )?;
    terminal.show_cursor()?;
    Ok(())
}

// Use shared StateResetGuard from crate::state

/// Typing settings sent from the TUI to the engine via watch channel.
#[derive(Debug, Clone, PartialEq)]
pub struct TypingSettings {
    pub progressive_typing: bool,
    pub auto_correction: bool,
    pub typing_mode: crate::desktop::TypingMode,
    pub auto_enter: bool,
    pub text_filters: crate::text_filters::TextFilters,
    pub language: Option<String>,
    /// Active guided grammar (bash mode); `None` = plain transcription.
    pub guided_grammar: Option<String>,
    /// Ghost completion: show partials as inline preedit via the fcitx5
    /// `earsghost` addon and commit the final text through it.
    pub ghost: bool,
    /// A client holds the input claim (`ears claim`): typing is off and
    /// partials are published for it. Headless VAD only.
    pub claimed: bool,
    /// A standby switch asked for over IPC (`ears standby on|off|toggle`):
    /// a request number, so each one is applied once, and what it asks.
    pub wake: Option<(u64, crate::wake::Wake)>,
    /// Command mode switched over IPC (`ears command on|off|toggle`): a
    /// request number and what it asks (`None`: toggle).
    pub command: Option<(u64, Option<bool>)>,
    /// A colour mode asked for over IPC (`ears colour`): a request number
    /// and the colour (`None`: orange and blue in turn).
    pub colour: Option<(u64, Option<crate::colour_mode::Colour>)>,
}

impl Default for TypingSettings {
    fn default() -> Self {
        Self {
            progressive_typing: false,
            auto_correction: false,
            typing_mode: crate::desktop::TypingMode::Auto,
            auto_enter: true,
            text_filters: crate::text_filters::TextFilters::default(),
            language: None,
            guided_grammar: None,
            ghost: false,
            claimed: false,
            wake: None,
            command: None,
            colour: None,
        }
    }
}

/// Start the VAD audio processing pipeline.
///
/// Returns the shutdown sender, typing settings sender, and a join handle.
pub async fn start_vad_pipeline(
    config: &Config,
    event_tx: mpsc::UnboundedSender<StreamingEvent>,
) -> Result<(
    watch::Sender<bool>,
    watch::Sender<TypingSettings>,
    tokio::task::JoinHandle<()>,
)> {
    // Create whisper client with language from config/keyboard layout
    let language = KeyboardLayout::detect_language().or_else(|| config.language.clone());
    let (server_url, model) = config.resolve_server(language.as_deref());
    let configured_model = model.clone();
    let continuous = (config.live_decoding == crate::config::LiveDecoding::Continuous).then(|| {
        crate::continuous::ContinuousSpec {
            server_url: server_url.to_string(),
            api_key: config.api_key.clone(),
            model: model.clone(),
            language: language.clone(),
            context: config.prompt.clone(),
            rollback_words: config.live_rollback_words,
            min_step_ms: config.min_step_ms(),
        }
    });
    let whisper_client = Arc::new(
        WhisperClient::new(server_url.to_string())
            .with_language(language)
            .with_api_key(config.api_key.clone())
            .with_model(model)
            .with_silence_filter(config.filter_silence_artifacts)
            .with_speech_check_overlap_ms(config.speech_check_overlap_ms)
            .with_prompt(config.prompt.clone()),
    );

    // Health check
    whisper_client
        .health_check()
        .await
        .map_err(|e| anyhow::anyhow!("Whisper server health check failed: {}", e))?;

    // The ASR model, for Compensating Scaffolding, resolved once per VAD
    // start as the no-speech check does: the configured one, else the first
    // the server lists (None when it does not say).
    let asr_model = match configured_model {
        Some(model) => Some(model),
        None => whisper_client.server_model().await,
    };

    let health_monitor = crate::health::HealthMonitor::start(&config.state_dir)?;
    let health = health_monitor.health();
    health.device(&config.device);
    // The check above reached the server. Keep `asr` in vad-health.json
    // current while nobody speaks (the server may be on another machine).
    health.asr_ok(crate::health::AsrPath::Http);
    let asr_probe = health.spawn_asr_probe(
        server_url.to_string(),
        config.api_key.clone(),
        crate::health::ASR_PROBE_INTERVAL,
    );

    // Audio channel
    let (audio_tx, mut audio_rx) = crate::pipeline::audio_channel();

    // Start continuous capture
    let capture_config = ContinuousCaptureConfig {
        device: config.device.clone(),
        fallbacks: config.device_fallbacks.clone(),
        ..ContinuousCaptureConfig::default()
    };
    let temp_dir = config.state_dir.clone();
    let mut capture = ContinuousCapture::new(capture_config, temp_dir.clone());
    capture.set_health(health.clone());
    capture.set_audio_sender(audio_tx);
    capture.start().await?;
    let capture_status = capture.status_rx();

    // Create streaming engine with VAD settings from config
    let streaming_config = StreamingConfig::default();
    let vad_config = VadConfig::from_settings(&config.vad);
    let typing_config = ProgressiveTypingConfig::default();
    let mut engine = StreamingEngine::new(
        whisper_client,
        streaming_config,
        vad_config,
        typing_config,
        temp_dir,
    )?;
    let engine_event_tx = event_tx.clone();
    engine.set_event_sender(event_tx);
    engine.set_health(health.clone());
    engine.set_continuous(continuous);
    // Known mishearings for that model join the phrase lists here, at load
    // time (docs/rfc/0002).
    let scaffold = crate::cs::Scaffold::load(asr_model.as_deref());
    tracing::info!(
        model = asr_model.as_deref().unwrap_or("unknown"),
        entries = scaffold.entries().count(),
        "Compensating scaffolding loaded"
    );
    engine.set_commands(crate::cs::apply_commands(
        config.commands.clone(),
        &scaffold,
    ));
    crate::cs::set_active(scaffold);
    engine.set_shell_grammar(config.shell_grammar());
    engine.set_standby_marker(config.state_dir.join(crate::prompt::STANDBY_MARKER));
    engine.set_command_mode_dir(&config.state_dir);
    engine.set_vision_enabled(config.vision.enabled);
    engine.set_dev_command(crate::dev::command());
    engine.set_compose_command(crate::dev::compose_command());
    engine.set_decisions_dir(&config.state_dir);
    engine.set_subtitles_dir(&config.state_dir, config.subtitles, &config.subtitle_modes);
    engine.set_final_correction(config.final_correction);
    engine.set_final_from_partial(config.final_from_partial);
    engine.set_say_echo(config.say_echo.clone());
    engine.set_cs(config.cs.clone());
    engine.set_cs_journal(crate::cs::mine::Journal::from_config(&config.cs));
    engine.set_focus_target(crate::focus_target::FocusSettings::from_config(config));

    // Shutdown channel
    let (shutdown_tx, shutdown_rx) = watch::channel(false);

    // Typing settings channel
    let (settings_tx, mut settings_rx) = watch::channel(TypingSettings::default());

    // Spawn audio processing task
    let handle = tokio::spawn(crate::pipeline::until_shutdown(
        shutdown_rx,
        crate::pipeline::until_capture_stops(capture_status, engine_event_tx, async move {
            let _health_monitor = health_monitor;
            let _asr_probe = asr_probe;
            let mut last_wake: Option<u64> = None;
            let mut last_command: Option<u64> = None;
            let mut last_colour: Option<u64> = None;
            loop {
                tokio::select! {
                    audio = audio_rx.recv() => {
                        match audio {
                            Some(samples) => {
                                health.queue(audio_rx.len());
                                if let Err(e) = engine.process_audio(&samples).await {
                                    tracing::warn!("Audio processing error: {}", e);
                                }
                            }
                            None => {
                                tracing::debug!("Audio channel closed");
                                break;
                            }
                        }
                    }
                    Ok(()) = settings_rx.changed() => {
                        let s = settings_rx.borrow_and_update().clone();
                        engine.set_typing_enabled(s.progressive_typing, s.auto_correction, s.typing_mode, s.auto_enter);
                        engine.set_text_filters(s.text_filters, s.language);
                        engine.set_guided_grammar(s.guided_grammar.clone());
                        engine.set_ghost(s.ghost);
                        engine.set_claimed(s.claimed);
                        if let Some((seq, wake)) = s.wake {
                            if last_wake != Some(seq) {
                                last_wake = Some(seq);
                                engine.request_wake(wake);
                            }
                        }
                        if let Some((seq, on)) = s.command {
                            if last_command != Some(seq) {
                                last_command = Some(seq);
                                engine.request_command_mode(on).await;
                            }
                        }
                        if let Some((seq, colour)) = s.colour {
                            if last_colour != Some(seq) {
                                last_colour = Some(seq);
                                engine.request_colour(colour).await;
                            }
                        }
                        tracing::debug!("Typing settings updated: progressive={}, auto_correction={}, mode={:?}, auto_enter={}, bash_mode={}", s.progressive_typing, s.auto_correction, s.typing_mode, s.auto_enter, s.guided_grammar.is_some());
                    }

                }
            }
            // Capture is dropped here, which calls stop() via Drop
            drop(capture);
        }),
    ));

    Ok((shutdown_tx, settings_tx, handle))
}

/// Run the TUI application
pub async fn run(profile: Option<&str>) -> Result<()> {
    // Resolve fallible configuration/state before entering raw terminal mode.
    let config = Config::load_profile_or_defaults(profile)?;
    let mut state_mgr = StateManager::new(&config.state_dir)?;
    let mut app = App::from_config(config.clone());
    let mut terminal = init_terminal()?;
    let mut event_handler = EventHandler::new(250);
    app.event_tx = Some(event_handler.sender());

    // Drop guard ensures state resets to idle even on panic/crash
    let _state_guard = crate::state::StateResetGuard::new(&config.state_dir);

    // Streaming event channel
    let (event_tx, mut event_rx) = mpsc::unbounded_channel::<StreamingEvent>();

    // IPC broadcast channel — events are forwarded to connected clients
    let (ipc_tx, ipc_rx) = tokio::sync::broadcast::channel::<StreamingEvent>(256);
    let ipc_server = crate::ipc::start_ipc_server(ipc_rx);

    // Command server for remote control (e.g. `ears auto-enter`)
    let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel();
    let cmd_server = crate::ipc::start_cmd_server(cmd_tx);

    // VAD pipeline state
    let mut vad_running = false;
    let mut vad_shutdown: Option<watch::Sender<bool>> = None;
    let mut vad_settings: Option<watch::Sender<TypingSettings>> = None;
    let mut vad_handle: Option<tokio::task::JoinHandle<()>> = None;
    // Remote typing switch (`ears typing ...`); off = transcribe and publish only.
    let mut typing = crate::typing_switch::load();

    let result: Result<()> = async {
        loop {
            // Clear clickable regions before rendering
            app.clear_clickable_regions();
            terminal.draw(|f| ui::render(&mut app, f))?;

            // Snapshot settings before handling events to detect changes
            let prev_progressive = app.progressive_typing;
            let prev_auto_correction = app.auto_correction;
            let prev_typing_mode = app.typing_mode;
            let prev_auto_enter = app.auto_enter;
            let prev_text_filters = app.text_filters.clone();
            let prev_bash_mode = app.bash_mode;
            let prev_vad_ghost = app.vad_ghost;
            let prev_typing = typing;

            match event_handler.next().await? {
                Event::Key(key) => {
                    if !app.handle_key(key)? {
                        break;
                    }
                }
                Event::Mouse(mouse) => {
                    if !app.handle_mouse(mouse)? {
                        break;
                    }
                }
                Event::Tick => {
                    app.handle_tick();
                }
                Event::Resize(_, _) => {
                    // Terminal resize is handled automatically by ratatui
                    // on the next draw() call, no action needed
                }
                Event::ModelFetched(model) => match model {
                    Some(m) => {
                        app.model = m.clone();
                        app.add_log(&format!("Connection OK — model: {}", m));
                    }
                    None => {
                        app.model = "(offline)".to_string();
                        app.add_log("Connection failed: server not responding");
                    }
                },
            }

            // Drain remote commands (before settings push so changes propagate immediately)
            while let Ok(cmd) = cmd_rx.try_recv() {
                match cmd {
                    crate::ipc::EarsCommand::ToggleAutoEnter { respond } => {
                        app.auto_enter = !app.auto_enter;
                        if app.auto_enter {
                            crate::desktop::AudioFeedback::beep_toggle_on().ok();
                        } else {
                            crate::desktop::AudioFeedback::beep_toggle_off().ok();
                        }
                        let state = if app.auto_enter { "on" } else { "off" };
                        let _ = respond.send(format!("auto-enter:{}", state));
                        app.add_log(&format!("Auto-enter: {}", state));
                    }
                    crate::ipc::EarsCommand::Claim { .. } => {
                        // Claims are for the headless VAD (`ears vad`); the
                        // TUI keeps typing as its panels say.
                    }
                    crate::ipc::EarsCommand::Standby { .. }
                    | crate::ipc::EarsCommand::CommandMode { .. }
                    | crate::ipc::EarsCommand::Colour { .. } => {
                        // Standby is the headless VAD's (`ears vad`): the TUI
                        // has no wake phrases.
                        app.add_log("Standby switch ignored: the TUI has no standby");
                    }
                    crate::ipc::EarsCommand::Typing { request, respond } => {
                        let next = request.apply(typing);
                        if request.changes_state() {
                            if let Err(e) = crate::typing_switch::save(next) {
                                app.add_log(&format!("Failed to persist typing switch: {}", e));
                            }
                            if next != typing {
                                app.add_log(&format!(
                                    "Typing into focused window: {} (remote switch)",
                                    if next { "on" } else { "off" }
                                ));
                            }
                            typing = next;
                        }
                        let _ = respond.send(crate::typing_switch::describe(typing));
                    }
                    crate::ipc::EarsCommand::FocusTarget { request, respond } => {
                        let reply = crate::focus_target::respond(request, config.focus_target);
                        if request.changes_state() {
                            app.add_log(&format!("Focus target: {} (remote switch)", reply));
                        }
                        let _ = respond.send(reply);
                    }
                }
            }

            // Push typing settings to engine if they changed
            if app.progressive_typing != prev_progressive
                || app.auto_correction != prev_auto_correction
                || app.typing_mode != prev_typing_mode
                || app.auto_enter != prev_auto_enter
                || app.text_filters != prev_text_filters
                || app.bash_mode != prev_bash_mode
                || app.vad_ghost != prev_vad_ghost
                || typing != prev_typing
            {
                if app.vad_ghost && !prev_vad_ghost && vad_running {
                    crate::ghost_style::apply(&app.ghost_style);
                }
                if let Some(ref tx) = vad_settings {
                    let _ = tx.send(TypingSettings {
                        progressive_typing: app.progressive_typing && typing,
                        auto_correction: app.auto_correction,
                        typing_mode: crate::typing_switch::effective_mode(app.typing_mode, typing),
                        auto_enter: app.auto_enter && typing,
                        text_filters: app.text_filters.clone(),
                        language: app.language.clone(),
                        guided_grammar: app.active_grammar(),
                        ghost: app.vad_ghost,
                        claimed: false,
                        wake: None,
                        command: None,
                        colour: None,
                    });
                }
            }

            // Drain streaming events and broadcast to IPC clients
            while let Ok(event) = event_rx.try_recv() {
                let _ = ipc_tx.send(event.clone());
                app.handle_streaming_event(event);
            }

            // Check if VAD state changed
            if app.vad_active && !vad_running {
                // Start VAD pipeline
                if app.vad_ghost {
                    crate::ghost_style::apply(&app.ghost_style);
                }
                match start_vad_pipeline(&config, event_tx.clone()).await {
                    Ok((shutdown, settings, handle)) => {
                        // Send current settings immediately so engine matches TUI state
                        let _ = settings.send(TypingSettings {
                            progressive_typing: app.progressive_typing && typing,
                            auto_correction: app.auto_correction,
                            typing_mode: crate::typing_switch::effective_mode(
                                app.typing_mode,
                                typing,
                            ),
                            auto_enter: app.auto_enter && typing,
                            text_filters: app.text_filters.clone(),
                            language: app.language.clone(),
                            guided_grammar: app.active_grammar(),
                            ghost: app.vad_ghost,
                            claimed: false,
                            wake: None,
                            command: None,
                            colour: None,
                        });
                        vad_shutdown = Some(shutdown);
                        vad_settings = Some(settings);
                        vad_handle = Some(handle);
                        vad_running = true;
                        if let Err(e) = state_mgr.transition(EarsState::VadActive) {
                            tracing::warn!("State transition error: {}", e);
                        }
                        crate::desktop::AudioFeedback::beep_vad_open().ok();
                        app.add_log("VAD pipeline started");
                    }
                    Err(e) => {
                        app.vad_active = false;
                        app.add_log(&format!("Failed to start VAD: {}", e));
                    }
                }
            } else if !app.vad_active && vad_running {
                // Stop VAD pipeline
                if let Some(tx) = vad_shutdown.take() {
                    let _ = tx.send(true);
                }
                vad_settings.take();
                if let Some(handle) = vad_handle.take() {
                    crate::pipeline::join_stopped(handle).await;
                }
                vad_running = false;
                app.is_speaking = false;
                if let Err(e) = state_mgr.transition(EarsState::Idle) {
                    tracing::warn!("State transition error: {}", e);
                }
                crate::desktop::AudioFeedback::beep_vad_close().ok();
                app.add_log("VAD pipeline stopped");
            }
        }
        Ok(())
    }
    .await;

    // Clean up VAD pipeline on exit (normal path)
    if vad_running {
        if let Some(tx) = vad_shutdown.take() {
            let _ = tx.send(true);
        }
        if let Some(handle) = vad_handle.take() {
            crate::pipeline::join_stopped(handle).await;
        }
        if let Err(error) = state_mgr.transition(EarsState::Idle) {
            tracing::warn!(%error, "Failed to persist idle state during TUI shutdown");
        }
    }

    drop(event_handler); // No reader may access the terminal after restoration.
    restore_terminal(&mut terminal)?;

    ipc_server.shutdown().await;
    cmd_server.shutdown().await;

    // Drop guard is redundant on clean exit, but handles panics above
    // (force_reset_to_idle already checks for external VAD)
    drop(_state_guard);

    result
}
