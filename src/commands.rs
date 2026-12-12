//! Spoken commands in VAD mode.
//!
//! A command is recognized only when it is the *whole* utterance: you say
//! "Over.", pause, and that utterance presses Enter. The same word inside a
//! sentence ("it's over now") is ordinary text. VAD already cuts speech at
//! pauses, so the pause is the boundary. To type a command word as text,
//! prefix it with the literal word: "literal over" types "over".
//!
//! Run commands (`[commands.run.<name>]`) start a program instead of pressing
//! a key: "hey friend" runs `friend wake`. They have their own switch, are
//! heard in standby too, and one marked `prefix` also matches an utterance
//! that starts with its phrase, passing the rest of it to the program. One
//! with `while_running` is heard only while the process in that pid file
//! lives: "friend" alone wakes friend only while friend is on screen.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// `[commands]` config section.
///
/// Phrase lists add to the built-in phrases instead of replacing them:
/// `sleep = ["fuck off clanker"]` keeps "ears off" working too.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VoiceCommands {
    /// Recognize commands at all (default: false).
    #[serde(default)]
    pub enabled: bool,
    /// Phrases that press Enter.
    #[serde(default = "default_enter", deserialize_with = "more_enter")]
    pub enter: Vec<String>,
    /// Phrases that press Enter and then put VAD in standby ("over and
    /// out").
    #[serde(default = "default_sign_off", deserialize_with = "more_sign_off")]
    pub sign_off: Vec<String>,
    /// Phrases that press Shift+Enter (a new line without sending, in chat
    /// boxes and agent prompts).
    #[serde(default = "default_new_line", deserialize_with = "more_new_line")]
    pub new_line: Vec<String>,
    /// Phrases that delete the last dictated utterance (say it again to
    /// delete the one before). Only in the window it was typed into.
    #[serde(default = "default_undo", deserialize_with = "more_undo")]
    pub undo: Vec<String>,
    /// Words that, followed by a number from 1 to 10 ("back 3", "back
    /// three"), delete that many of the last dictated words. A unit after
    /// the number picks what is counted: "back two words", "back two
    /// tokens" (the ASR model's own word pieces); without one, `back_unit`.
    #[serde(default = "default_back", deserialize_with = "more_back")]
    pub back: Vec<String>,
    /// What a bare "back N" counts: "words" (default) or "tokens".
    #[serde(default)]
    pub back_unit: BackUnit,
    /// Phrases that delete the last dictated sentence.
    #[serde(default = "default_backtrack", deserialize_with = "more_backtrack")]
    pub backtrack: Vec<String>,
    /// Phrases that switch VAD between typing and standby, where it only
    /// listens for these phrases (see `crate::wake`).
    #[serde(default = "default_standby", deserialize_with = "more_standby")]
    pub standby: Vec<String>,
    /// Phrases that resume typing from standby ("ears on").
    #[serde(default = "default_wake", deserialize_with = "more_wake")]
    pub wake: Vec<String>,
    /// Phrases that put VAD in standby ("ears off").
    #[serde(default = "default_sleep", deserialize_with = "more_sleep")]
    pub sleep: Vec<String>,
    /// Words that, said first, type the rest of the utterance as text.
    #[serde(default = "default_literal", deserialize_with = "more_literal")]
    pub literal: Vec<String>,
    /// Enter and sign-off phrases also act at the end of a longer utterance
    /// (default: true): "ship it over" types "ship it" and presses Enter,
    /// with no pause before "over". Not after a word that makes it part of
    /// the sentence ("it's over", "start over"); "literal over" types it.
    #[serde(default = "default_tail")]
    pub tail: bool,
    /// Phrases that press a key combination, e.g. `background = "ctrl+b"`.
    /// See [`keycodes`] for the key names. Built in: "escape" and "up"
    /// (config entries override them; `""` removes one). A phrase bound to
    /// a single combination also takes a count: "up three" presses Up three
    /// times.
    #[serde(default = "default_keys", deserialize_with = "more_keys")]
    pub keys: BTreeMap<String, String>,
    /// Per window class, key combinations pressed differently there: a
    /// combination a key phrase presses -> what that app needs instead.
    /// Built in: Discord (and Vesktop) underline with Ctrl+U, so "clear"
    /// (`ctrl+u`) selects the message and deletes it there. Config tables
    /// add to these: `[commands.app_keys.slack] "ctrl+u" = "ctrl+a backspace"`.
    #[serde(default = "default_app_keys", deserialize_with = "more_app_keys")]
    pub app_keys: BTreeMap<String, BTreeMap<String, String>>,
    /// How long a recognized command is shown in the accept colour (the
    /// ghost's frozen colour) before its key is pressed, in milliseconds.
    /// 0: press at once.
    #[serde(default = "default_accept_ms")]
    pub accept_ms: u64,
    /// Steering: a command (argv) that is offered each utterance that is not
    /// one of the commands above, with the utterance as its last argument,
    /// e.g. `["voice-cmd", "handle"]`. Exit status 0 means it acted on it
    /// (clicked, switched workspace...), and the utterance is not typed.
    /// Empty: off.
    #[serde(default)]
    pub steer: Vec<String>,
    /// How long steering may take before the utterance is typed anyway, in
    /// milliseconds.
    #[serde(default = "default_steer_timeout_ms")]
    pub steer_timeout_ms: u64,
    /// Type only when a text field has focus (asked from the ears fcitx5
    /// addon). Speech elsewhere goes to steering, or nowhere. When the addon
    /// can't be asked, typing goes ahead as before.
    #[serde(default)]
    pub text_fields_only: bool,
    /// Window classes that always get typing, for apps that never tell the
    /// input method about their text fields.
    #[serde(default)]
    pub type_anyway: Vec<String>,
    /// Languages that put VAD in standby when heard, e.g. `["sv"]`: speech
    /// you don't dictate in is most likely from the background. The
    /// utterance is not typed. See `crate::wake::sounds_like`.
    #[serde(default)]
    pub sleep_on_language: Vec<String>,
    /// Phrases that run a program (`[commands.run.<name>]`), merged over
    /// the built-in ones. Independent of `enabled`.
    #[serde(default)]
    pub run: RunCommands,
}

/// What to do with an utterance that is not an ears command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
    /// Type it.
    Type,
    /// Nowhere to type it: drop it.
    Drop,
}

impl VoiceCommands {
    /// Whether to type an utterance that steering did not take, given
    /// whether a text field has focus (None: unknown) and the focused
    /// window's class.
    pub fn route(&self, text_field: Option<bool>, class: Option<&str>) -> Route {
        let exempt = class.is_some_and(|class| {
            self.type_anyway
                .iter()
                .any(|c| c.eq_ignore_ascii_case(class))
        });
        if self.text_fields_only && text_field == Some(false) && !exempt {
            Route::Drop
        } else {
            Route::Type
        }
    }

    /// Offer `heard` to the steering command. True when it acted.
    pub async fn steer(&self, heard: &str) -> bool {
        if is_voice_cmd_handle(&self.steer) {
            if let Some(handled) = self.steer_persistent(heard).await {
                return handled;
            }
        }
        self.steer_oneshot(heard).await
    }

    /// Offer `heard` to a persistent `<prog> serve` worker. Returns `None` if
    /// `serve` is unsupported for this command or if the request failed before
    /// reaching the worker (caller falls back to one-shot).
    async fn steer_persistent(&self, heard: &str) -> Option<bool> {
        self.steer_persistent_with_ready_timeout(heard, STEER_SERVE_READY_TIMEOUT)
            .await
    }

    async fn steer_persistent_with_ready_timeout(
        &self,
        heard: &str,
        ready_timeout: std::time::Duration,
    ) -> Option<bool> {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt};

        enum SteerIoError {
            Write(std::io::Error),
            Read(std::io::Error),
        }

        let program = self.steer.first()?;
        let extra_args = self.steer.get(2..).unwrap_or(&[]);
        let slot = steer_worker_slot(&self.steer);
        let mut state = slot.lock().await;

        // If a running worker exited between utterances, reap it and respawn.
        if let SteerWorkerState::Running(worker) = &mut *state {
            if worker.has_exited() {
                if let SteerWorkerState::Running(dead) = std::mem::replace(
                    &mut *state,
                    SteerWorkerState::Idle {
                        transient_failures: 0,
                    },
                ) {
                    dead.kill_and_reap().await;
                }
            }
        }

        match &*state {
            SteerWorkerState::Unsupported => return None,
            SteerWorkerState::Idle { transient_failures } => {
                let failures = *transient_failures;
                match spawn_steer_worker_with_timeout(program, extra_args, ready_timeout).await {
                    SpawnSteerResult::Ready(worker) => *state = SteerWorkerState::Running(worker),
                    SpawnSteerResult::Unsupported => {
                        *state = SteerWorkerState::Unsupported;
                        return None;
                    }
                    SpawnSteerResult::Transient => {
                        let next = failures.saturating_add(1);
                        if next >= MAX_STEER_TRANSIENT_FAILURES {
                            tracing::warn!(
                                program,
                                attempts = next,
                                "Persistent steer worker failed handshake repeatedly; latching one-shot fallback"
                            );
                            *state = SteerWorkerState::Unsupported;
                        } else {
                            *state = SteerWorkerState::Idle {
                                transient_failures: next,
                            };
                        }
                        return None;
                    }
                }
            }
            SteerWorkerState::Running(_) => {}
        }

        let SteerWorkerState::Running(worker) = &mut *state else {
            return None;
        };

        let mut payload = serde_json::to_string(&serde_json::json!({ "text": heard }))
            .unwrap_or_else(|_| "{\"text\":\"\"}".to_string());
        payload.push('\n');

        let limit = std::time::Duration::from_millis(self.steer_timeout_ms);
        let reply = tokio::time::timeout(limit, async {
            worker
                .stdin
                .write_all(payload.as_bytes())
                .await
                .map_err(SteerIoError::Write)?;
            worker.stdin.flush().await.map_err(SteerIoError::Write)?;
            let mut line = String::new();
            let n = worker
                .stdout
                .read_line(&mut line)
                .await
                .map_err(SteerIoError::Read)?;
            if n == 0 {
                return Err(SteerIoError::Read(std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    "steer worker closed stdout",
                )));
            }
            Ok::<String, SteerIoError>(line)
        })
        .await;

        let idle = SteerWorkerState::Idle {
            transient_failures: 0,
        };
        match reply {
            Ok(Ok(line)) => match line.trim() {
                "1" => Some(true),
                "0" => Some(false),
                other => {
                    tracing::warn!(
                        reply = other,
                        "Steering worker returned unexpected reply; respawning next utterance"
                    );
                    if let SteerWorkerState::Running(bad) = std::mem::replace(&mut *state, idle) {
                        bad.kill_and_reap().await;
                    }
                    Some(false)
                }
            },
            Ok(Err(SteerIoError::Write(error))) => {
                tracing::warn!(
                    %error,
                    "Steering worker stdin write failed; falling back to one-shot"
                );
                if let SteerWorkerState::Running(bad) = std::mem::replace(&mut *state, idle) {
                    bad.kill_and_reap().await;
                }
                None
            }
            Ok(Err(SteerIoError::Read(error))) => {
                // Request was already flushed to the worker, which may have
                // executed a non-idempotent side effect before exiting/failing.
                // Tear down so the next utterance respawns, but do NOT re-run
                // one-shot for this utterance.
                tracing::warn!(
                    %error,
                    "Steering worker failed after receiving request; not re-running one-shot"
                );
                if let SteerWorkerState::Running(bad) = std::mem::replace(&mut *state, idle) {
                    bad.kill_and_reap().await;
                }
                Some(false)
            }
            Err(_) => {
                tracing::warn!("Steering command took over {:?}; typing instead", limit);
                if let SteerWorkerState::Running(hung) = std::mem::replace(&mut *state, idle) {
                    hung.kill_and_reap().await;
                }
                Some(false)
            }
        }
    }

    async fn steer_oneshot(&self, heard: &str) -> bool {
        let Some((program, args)) = self.steer.split_first() else {
            return false;
        };
        let child = tokio::process::Command::new(program)
            .args(args)
            .arg(heard)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true)
            .spawn();
        let mut child = match child {
            Ok(child) => child,
            Err(error) => {
                tracing::warn!(%error, program, "Steering command did not start");
                return false;
            }
        };
        let limit = std::time::Duration::from_millis(self.steer_timeout_ms);
        match tokio::time::timeout(limit, child.wait()).await {
            Ok(Ok(status)) => status.success(),
            Ok(Err(error)) => {
                tracing::warn!(%error, "Steering command failed");
                false
            }
            Err(_) => {
                tracing::warn!("Steering command took over {:?}; typing instead", limit);
                false
            }
        }
    }
}

const STEER_SERVE_READY_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(1500);
const STEER_REAP_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(200);
const MAX_STEER_TRANSIENT_FAILURES: u32 = 2;

enum SpawnSteerResult {
    Ready(Box<SteerChild>),
    Unsupported,
    Transient,
}

/// Whether `steer` argv qualifies for the persistent `<prog> serve` worker:
/// `[<...voice-cmd>, "handle", ...]`.
fn is_voice_cmd_handle(argv: &[String]) -> bool {
    let Some(program) = argv.first() else {
        return false;
    };
    if argv.get(1).map(String::as_str) != Some("handle") {
        return false;
    }
    std::path::Path::new(program)
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|name| name.ends_with("voice-cmd"))
}

struct SteerChild {
    child: tokio::process::Child,
    stdin: tokio::process::ChildStdin,
    stdout: tokio::io::BufReader<tokio::process::ChildStdout>,
}

impl SteerChild {
    async fn kill_and_reap(mut self) {
        drop(self.stdin);
        drop(self.stdout);
        let _ = self.child.start_kill();
        let _ = tokio::time::timeout(STEER_REAP_TIMEOUT, self.child.wait()).await;
    }

    fn has_exited(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(Some(_)) | Err(_))
    }
}

enum SteerWorkerState {
    /// Not yet started, or torn down after an error/timeout (respawns next call).
    /// `transient_failures` counts consecutive startup handshake timeouts/errors
    /// so a persistently slow or broken `serve` latches `Unsupported` instead of
    /// stalling every utterance.
    Idle { transient_failures: u32 },
    /// Resident `<prog> serve` child ready for JSON-line queries.
    Running(Box<SteerChild>),
    /// `<prog> serve` did not print `READY` on startup: always use one-shot.
    Unsupported,
}

type SteerWorkerSlot = std::sync::Arc<tokio::sync::Mutex<SteerWorkerState>>;
type SteerWorkerMap = std::collections::HashMap<Vec<String>, SteerWorkerSlot>;

fn steer_worker_slot(key: &[String]) -> SteerWorkerSlot {
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex, OnceLock};

    static WORKERS: OnceLock<Mutex<SteerWorkerMap>> = OnceLock::new();
    let map = WORKERS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = map.lock().unwrap_or_else(|e| e.into_inner());
    guard
        .entry(key.to_vec())
        .or_insert_with(|| {
            Arc::new(tokio::sync::Mutex::new(SteerWorkerState::Idle {
                transient_failures: 0,
            }))
        })
        .clone()
}

async fn spawn_steer_worker_with_timeout(
    program: &str,
    extra_args: &[String],
    ready_timeout: std::time::Duration,
) -> SpawnSteerResult {
    use tokio::io::AsyncBufReadExt;

    let mut cmd = tokio::process::Command::new(program);
    cmd.arg("serve")
        .args(extra_args)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    let mut child = {
        let mut attempt = 0u8;
        loop {
            match cmd.spawn() {
                Ok(child) => break child,
                Err(error) if error.raw_os_error() == Some(26) && attempt < 5 => {
                    attempt += 1;
                    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                }
                Err(error) => {
                    tracing::debug!(
                        %error,
                        program,
                        "Persistent steer worker did not start; falling back to one-shot"
                    );
                    return SpawnSteerResult::Transient;
                }
            }
        }
    };
    let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
        let _ = child.start_kill();
        let _ = tokio::time::timeout(STEER_REAP_TIMEOUT, child.wait()).await;
        return SpawnSteerResult::Transient;
    };
    let mut worker = SteerChild {
        child,
        stdin,
        stdout: tokio::io::BufReader::new(stdout),
    };
    let mut line = String::new();
    match tokio::time::timeout(ready_timeout, worker.stdout.read_line(&mut line)).await {
        Ok(Ok(n)) if n > 0 && line.trim() == "READY" => {
            tracing::debug!(program, "Persistent steer worker ready");
            SpawnSteerResult::Ready(Box::new(worker))
        }
        Ok(Ok(0)) => {
            tracing::debug!(
                program,
                "Steer serve exited before READY; falling back to one-shot"
            );
            worker.kill_and_reap().await;
            SpawnSteerResult::Unsupported
        }
        Ok(Ok(_)) => {
            tracing::debug!(
                program,
                banner = line.trim(),
                "Steer serve printed unexpected banner; falling back to one-shot"
            );
            worker.kill_and_reap().await;
            SpawnSteerResult::Unsupported
        }
        Ok(Err(error)) => {
            tracing::debug!(
                %error,
                program,
                "Steer serve handshake failed; falling back to one-shot"
            );
            worker.kill_and_reap().await;
            SpawnSteerResult::Transient
        }
        Err(_) => {
            tracing::debug!(
                program,
                "Steer serve did not print READY within {:?}; falling back to one-shot",
                ready_timeout
            );
            worker.kill_and_reap().await;
            SpawnSteerResult::Transient
        }
    }
}

/// `[commands.run]`: programs started by a spoken phrase.
///
/// Holds only what the config file says, so saving the config does not
/// write the built-ins into it; [`RunCommands::resolved`] merges them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunCommands {
    /// Recognize run commands at all (default: true), even when
    /// `[commands] enabled` is false.
    #[serde(default = "default_run_enabled")]
    pub enabled: bool,
    /// Entries by name. One named like a built-in overrides only the fields
    /// it sets; `enabled = false` removes it.
    #[serde(flatten)]
    pub entries: BTreeMap<String, RunEntry>,
    /// Extra phrases by entry name from Compensating Scaffolding
    /// (`run:<name>` entries, see `crate::cs`), added when resolved. Never
    /// read from or written to the config file.
    #[serde(skip)]
    pub heard_as: BTreeMap<String, Vec<String>>,
}

/// One `[commands.run.<name>]` table, as written in the config.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RunEntry {
    /// False removes the entry (a built-in included).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    /// Phrases that run it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phrases: Option<Vec<String>>,
    /// Program and arguments, e.g. `["friend", "wake"]`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<Vec<String>>,
    /// Also match an utterance that starts with a phrase, appending the
    /// rest of it to the command.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefix: Option<bool>,
    /// Flag put before the rest, e.g. "--say". Empty: the rest alone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rest_flag: Option<String>,
    /// Pid file: heard only while that process runs. `~/` and
    /// `$XDG_RUNTIME_DIR` are expanded. Empty: always heard.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub while_running: Option<String>,
    /// Also leave standby, like a wake phrase: "centurion" wakes ears and
    /// hands the talking stick to the centurion agent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume: Option<bool>,
}

/// A resolved run command: built-in and config merged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunCommand {
    pub name: String,
    pub phrases: Vec<String>,
    pub command: Vec<String>,
    pub prefix: bool,
    pub rest_flag: Option<String>,
    pub while_running: Option<String>,
    pub resume: bool,
}

fn default_run_enabled() -> bool {
    true
}

impl Default for RunCommands {
    fn default() -> Self {
        Self {
            enabled: default_run_enabled(),
            entries: BTreeMap::new(),
            heard_as: BTreeMap::new(),
        }
    }
}

/// The built-in phrases followed by the configured ones not already there.
fn with_defaults(mut phrases: Vec<String>, configured: Vec<String>) -> Vec<String> {
    for phrase in configured {
        if !phrases.iter().any(|p| normalize(p) == normalize(&phrase)) {
            phrases.push(phrase);
        }
    }
    phrases
}

/// `more_X`: deserialize a phrase list for field X on top of `default_X`.
macro_rules! accumulate {
    ($($more:ident => $default:ident),* $(,)?) => {$(
        fn $more<'de, D: serde::Deserializer<'de>>(de: D) -> Result<Vec<String>, D::Error> {
            Ok(with_defaults($default(), Vec::<String>::deserialize(de)?))
        }
    )*};
}

accumulate! {
    more_enter => default_enter,
    more_sign_off => default_sign_off,
    more_new_line => default_new_line,
    more_undo => default_undo,
    more_back => default_back,
    more_backtrack => default_backtrack,
    more_standby => default_standby,
    more_wake => default_wake,
    more_sleep => default_sleep,
    more_literal => default_literal,
}

/// Built-in run commands: summon and dismiss the friend desktop companion.
pub fn builtin_run_commands() -> Vec<RunCommand> {
    let strings = |list: &[&str]| list.iter().map(|s| s.to_string()).collect();
    vec![
        RunCommand {
            name: "friend-wake".into(),
            phrases: strings(&["hey friend", "hi friend", "okay friend", "ok friend"]),
            command: strings(&["friend", "wake"]),
            prefix: true,
            rest_flag: Some("--say".into()),
            while_running: None,
            resume: false,
        },
        // Addressed by name while on screen: friend listens even if another
        // agent holds the talking stick (`--take`).
        RunCommand {
            name: "friend-name".into(),
            phrases: strings(&["friend"]),
            command: strings(&["friend", "wake", "--take"]),
            prefix: true,
            rest_flag: Some("--say".into()),
            while_running: Some("$XDG_RUNTIME_DIR/haios-mascot.pid".into()),
            resume: false,
        },
        RunCommand {
            name: "friend-dismiss".into(),
            phrases: strings(&["bye friend", "goodbye friend", "bye bye friend"]),
            command: strings(&["friend", "dismiss"]),
            prefix: false,
            rest_flag: None,
            while_running: None,
            resume: false,
        },
    ]
}

impl RunCommands {
    /// The run commands in effect: the built-ins with config entries merged
    /// field by field over them, minus disabled ones and ones without
    /// phrases or a program. Empty when `enabled` is false.
    pub fn resolved(&self) -> Vec<RunCommand> {
        if !self.enabled {
            return Vec::new();
        }
        let mut all = builtin_run_commands();
        for (name, entry) in &self.entries {
            let i = match all.iter().position(|r| &r.name == name) {
                Some(i) => i,
                None => {
                    all.push(RunCommand {
                        name: name.clone(),
                        phrases: Vec::new(),
                        command: Vec::new(),
                        prefix: false,
                        rest_flag: None,
                        while_running: None,
                        resume: false,
                    });
                    all.len() - 1
                }
            };
            if entry.enabled == Some(false) {
                all.remove(i);
                continue;
            }
            let run = &mut all[i];
            if let Some(phrases) = &entry.phrases {
                run.phrases = phrases.clone();
            }
            if let Some(command) = &entry.command {
                run.command = command.clone();
            }
            if let Some(prefix) = entry.prefix {
                run.prefix = prefix;
            }
            if let Some(flag) = &entry.rest_flag {
                run.rest_flag = Some(flag.clone()).filter(|f| !f.is_empty());
            }
            if let Some(pidfile) = &entry.while_running {
                run.while_running = Some(pidfile.clone()).filter(|f| !f.is_empty());
            }
            if let Some(resume) = entry.resume {
                run.resume = resume;
            }
        }
        for run in &mut all {
            for heard in self.heard_as.get(&run.name).into_iter().flatten() {
                if !run.phrases.iter().any(|p| normalize(p) == normalize(heard)) {
                    run.phrases.push(heard.clone());
                }
            }
        }
        all.retain(|r| !r.command.is_empty() && r.phrases.iter().any(|p| !normalize(p).is_empty()));
        all
    }
}

fn default_enter() -> Vec<String> {
    vec!["enter".into()]
}

fn default_new_line() -> Vec<String> {
    vec!["new line".into()]
}

fn default_sign_off() -> Vec<String> {
    vec!["over and out".into()]
}

fn default_undo() -> Vec<String> {
    vec!["scratch that".into()]
}

fn default_back() -> Vec<String> {
    vec!["back".into()]
}

fn default_backtrack() -> Vec<String> {
    vec!["backtrack".into(), "back track".into()]
}

/// Most words or tokens "back N <unit>" deletes ("back five hundred
/// tokens"; the characters are capped separately).
pub const BACK_MAX_WORDS: usize = 999;

/// Most a bare "back N" (no unit said) deletes: a longer count must name its
/// unit, so a sentence that happens to start with "back" and a number is
/// never a large delete.
pub const BACK_BARE_MAX: usize = 10;

fn default_standby() -> Vec<String> {
    vec!["ears vad".into(), "ears v a d".into()]
}

fn default_wake() -> Vec<String> {
    vec!["ears on".into()]
}

fn default_sleep() -> Vec<String> {
    vec!["ears off".into()]
}

fn default_literal() -> Vec<String> {
    vec!["literal".into()]
}

fn default_keys() -> BTreeMap<String, String> {
    [("escape", "esc"), ("up", "up")]
        .into_iter()
        .map(|(phrase, combo)| (phrase.to_string(), combo.to_string()))
        .collect()
}

/// `[commands.keys]` over [`default_keys`]: a configured phrase replaces a
/// built-in one, and an empty combination removes it.
fn more_keys<'de, D: serde::Deserializer<'de>>(
    de: D,
) -> Result<BTreeMap<String, String>, D::Error> {
    let mut keys = default_keys();
    for (phrase, combo) in BTreeMap::<String, String>::deserialize(de)? {
        keys.retain(|p, _| normalize(p) != normalize(&phrase));
        if !combo.trim().is_empty() {
            keys.insert(phrase, combo);
        }
    }
    Ok(keys)
}

fn default_app_keys() -> BTreeMap<String, BTreeMap<String, String>> {
    let clear: BTreeMap<String, String> = [
        ("ctrl+u", "ctrl+a backspace"),
        ("ctrl+u*40", "ctrl+a backspace"),
    ]
    .into_iter()
    .map(|(from, to)| (from.to_string(), to.to_string()))
    .collect();
    [("discord", clear.clone()), ("vesktop", clear)]
        .into_iter()
        .map(|(app, keys)| (app.to_string(), keys))
        .collect()
}

/// `[commands.app_keys]` over [`default_app_keys`], entry by entry.
fn more_app_keys<'de, D: serde::Deserializer<'de>>(
    de: D,
) -> Result<BTreeMap<String, BTreeMap<String, String>>, D::Error> {
    let mut all = default_app_keys();
    for (app, keys) in BTreeMap::<String, BTreeMap<String, String>>::deserialize(de)? {
        let entry = all.entry(app.to_lowercase()).or_default();
        for (from, to) in keys {
            if to.trim().is_empty() {
                entry.remove(&from);
            } else {
                entry.insert(from, to);
            }
        }
    }
    Ok(all)
}

/// Most presses a counted key phrase makes ("up twenty").
pub const KEY_REPEAT_MAX: usize = 20;

fn default_steer_timeout_ms() -> u64 {
    800
}

fn default_tail() -> bool {
    true
}

fn default_accept_ms() -> u64 {
    200
}

/// What "back N" counts.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BackUnit {
    /// Whitespace-separated words.
    #[default]
    Words,
    /// The ASR model's tokens (word pieces).
    Tokens,
}

impl VoiceCommands {
    /// "two", "two words", "two tokens" (after a back word): the delete
    /// command, the unit spoken or else `back_unit`.
    fn back_count(&self, rest: &str) -> Option<Command> {
        let words: Vec<&str> = rest.split(' ').collect();
        let (number, unit, said_unit) = match words.split_last() {
            Some((&("word" | "words"), number)) => (number, BackUnit::Words, true),
            Some((&("token" | "tokens" | "tokin" | "tokins"), number)) => {
                (number, BackUnit::Tokens, true)
            }
            _ => (&words[..], self.back_unit, false),
        };
        let n = match number {
            // a bare count keeps the old rules: one word, homophones ("to"), 1 to 10
            [one] if !said_unit => count_up_to(one, BACK_BARE_MAX)?,
            // with a unit: real numbers only, up to BACK_MAX_WORDS
            many if said_unit => {
                spoken_number(many).filter(|n| (1..=BACK_MAX_WORDS).contains(n))?
            }
            _ => return None,
        };
        Some(match unit {
            BackUnit::Words => Command::Back(n),
            BackUnit::Tokens => Command::BackTokens(n),
        })
    }
}

impl Default for VoiceCommands {
    fn default() -> Self {
        Self {
            enabled: false,
            enter: default_enter(),
            sign_off: default_sign_off(),
            new_line: default_new_line(),
            undo: default_undo(),
            back: default_back(),
            back_unit: BackUnit::default(),
            backtrack: default_backtrack(),
            standby: default_standby(),
            wake: default_wake(),
            sleep: default_sleep(),
            literal: default_literal(),
            keys: default_keys(),
            app_keys: default_app_keys(),
            tail: default_tail(),
            accept_ms: default_accept_ms(),
            steer: Vec::new(),
            steer_timeout_ms: default_steer_timeout_ms(),
            text_fields_only: false,
            type_anyway: Vec::new(),
            sleep_on_language: Vec::new(),
            run: RunCommands::default(),
        }
    }
}

/// What an utterance asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    /// Press Enter.
    Enter,
    /// Press Enter, then stand by.
    SignOff,
    /// Press Shift+Enter.
    NewLine,
    /// Delete the last dictated utterance.
    Undo,
    /// Delete this many of the last dictated words (1 to 10).
    Back(usize),
    /// Delete this many of the last dictated tokens: the ASR model's own
    /// word pieces where the server can tokenize, else words and
    /// punctuation marks.
    BackTokens(usize),
    /// Delete the last dictated sentence.
    Backtrack,
    /// Press a key combination from `[commands.keys]`, e.g. "ctrl+b".
    Keys(String),
    /// Type this text instead of interpreting it.
    Literal(String),
    /// "In one word" on its own: join the last two dictated words.
    Join,
    /// Start a program from `[commands.run]`.
    Run {
        /// The entry's name, e.g. "friend-wake".
        name: String,
        /// Program and arguments, the rest of a prefix match included.
        argv: Vec<String>,
    },
}

impl Command {
    /// Short name for logs and events.
    pub fn name(&self) -> &'static str {
        match self {
            Command::Enter => "enter",
            Command::SignOff => "sign_off",
            Command::NewLine => "new_line",
            Command::Undo => "undo",
            Command::Back(_) => "back",
            Command::BackTokens(_) => "back_tokens",
            Command::Backtrack => "backtrack",
            Command::Keys(_) => "keys",
            Command::Literal(_) => "literal",
            Command::Join => "join",
            Command::Run { .. } => "run",
        }
    }

    /// Name with its key combination, for logs and events: "enter",
    /// "keys:ctrl+b". A run command is its entry's name: "friend-wake".
    pub fn label(&self) -> String {
        match self {
            Command::Keys(combo) => format!("keys:{combo}"),
            Command::Run { name, .. } => name.clone(),
            Command::Back(n) => format!("back:{n}"),
            Command::BackTokens(n) => format!("back_tokens:{n}"),
            other => other.name().to_string(),
        }
    }

    /// Whether the command presses a key or runs a program (rather than
    /// typing text).
    pub fn presses_key(&self) -> bool {
        !matches!(self, Command::Literal(_))
    }
}

/// Lowercase, punctuation to spaces, whitespace collapsed: "Over." and
/// " over! " both become "over".
pub fn normalize(text: &str) -> String {
    text.chars()
        .map(|c| {
            if c.is_alphanumeric() {
                c.to_lowercase().next().unwrap_or(c)
            } else {
                ' '
            }
        })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

impl VoiceCommands {
    /// The keys to press for `combo` in a window of `class` ([`Self::app_keys`]).
    pub fn keys_in<'a>(&'a self, combo: &'a str, class: Option<&str>) -> &'a str {
        class
            .and_then(|c| self.app_keys.get(&c.to_lowercase()))
            .and_then(|keys| keys.get(combo.trim()))
            .filter(|to| key_sequence(to).is_some())
            .map_or(combo, String::as_str)
    }

    /// The command this whole utterance is, if any. Run commands are
    /// recognized even when `enabled` is false.
    pub fn parse(&self, transcript: &str) -> Option<Command> {
        let said = normalize(transcript);
        if said.is_empty() {
            return None;
        }
        if self.enabled {
            if let Some(command) = self.parse_keys(transcript, &said) {
                return Some(command);
            }
        }
        self.parse_run(transcript, &said)
    }

    /// The run command this utterance is, if any: a whole phrase, or for a
    /// `prefix` entry, a phrase at the start followed by more words.
    fn parse_run(&self, transcript: &str, said: &str) -> Option<Command> {
        for run in self.run.resolved() {
            if run
                .while_running
                .as_deref()
                .is_some_and(|f| !process_running(f))
            {
                continue;
            }
            for phrase in run.phrases.iter().map(|p| normalize(p)) {
                if phrase.is_empty() {
                    continue;
                }
                let mut argv = run.command.clone();
                if said == phrase {
                    return Some(Command::Run {
                        name: run.name,
                        argv,
                    });
                }
                if !run.prefix || !said.starts_with(&format!("{phrase} ")) {
                    continue;
                }
                argv.extend(run.rest_flag.clone());
                argv.push(rest_after(transcript, &phrase, said));
                return Some(Command::Run {
                    name: run.name,
                    argv,
                });
            }
        }
        None
    }

    /// Commands behind `enabled`: keys, deletes and literal.
    fn parse_keys(&self, transcript: &str, said: &str) -> Option<Command> {
        let is = |phrases: &[String]| phrases.iter().any(|p| normalize(p) == said);
        if is(&self.enter) {
            return Some(Command::Enter);
        }
        if is(&self.sign_off) {
            return Some(Command::SignOff);
        }
        if is(&self.new_line) {
            return Some(Command::NewLine);
        }
        if is(&self.undo) {
            return Some(Command::Undo);
        }
        if is(&self.backtrack) {
            return Some(Command::Backtrack);
        }
        if crate::one_word::is_phrase(said) {
            return Some(Command::Join);
        }
        for word in &self.back {
            let prefix = normalize(word);
            if let Some(command) = said
                .strip_prefix(&prefix)
                .filter(|_| !prefix.is_empty())
                .and_then(|rest| rest.strip_prefix(' '))
                .and_then(|rest| self.back_count(rest))
            {
                return Some(command);
            }
        }
        if let Some((_, combo)) = self
            .keys
            .iter()
            .find(|(phrase, combo)| normalize(phrase) == said && key_sequence(combo).is_some())
        {
            return Some(Command::Keys(combo.clone()));
        }
        // "up three": a phrase bound to one combination, then a count.
        for (phrase, combo) in &self.keys {
            let phrase = normalize(phrase);
            let single = !combo.trim().contains([' ', ',', '*']);
            if phrase.is_empty() || !single || keycodes(combo).is_none() {
                continue;
            }
            if let Some(n) = said
                .strip_prefix(&phrase)
                .and_then(|rest| rest.strip_prefix(' '))
                .and_then(|n| count_up_to(n, KEY_REPEAT_MAX))
            {
                let combo = combo.trim();
                return Some(Command::Keys(if n == 1 {
                    combo.to_string()
                } else {
                    format!("{combo}*{n}")
                }));
            }
        }
        for word in &self.literal {
            let prefix = normalize(word);
            if prefix.is_empty() {
                continue;
            }
            let prefix_words = prefix.split(' ').count();
            let words: Vec<&str> = transcript.split_whitespace().collect();
            let head = normalize(&words[..prefix_words.min(words.len())].join(" "));
            if head == prefix && words.len() > prefix_words {
                return Some(Command::Literal(words[prefix_words..].join(" ")));
            }
        }
        None
    }
}

/// Words after which a closing "over" belongs to the sentence: "it's over",
/// "start over", "hand it over" is not among them (a thing handed over is
/// usually the message). Not "over" itself: "over and over, over" ends on
/// the command, and a sentence doesn't end on "over over". The verbs of
/// saying are here because a sentence about the word ("between saying
/// over") ends on it.
const OVER_IN_SENTENCE: &[&str] = &[
    "s", "its", "thats", "whats", "is", "was", "were", "are", "be", "been", "being", "all", "game",
    "start", "started", "starting", "come", "came", "coming", "turn", "turned", "turning", "take",
    "took", "taking", "think", "thought", "thinking", "look", "looked", "looking", "fall", "fell",
    "roll", "rolled", "knock", "knocked", "hang", "hung", "half", "once", "twice", "again", "and",
    "or", "not", "sleep", "slept", "stay", "stayed", "stopping", "won", "win", "bend", "lean",
    "tip", "tipped", "spill", "boil", "boiled", "flip", "flipped", "cross", "crossed", "climb",
    "climbed", "jump", "jumped", "fly", "flew", "far", "way", "left", "get", "got", "getting",
    "read", "watch", "watched", "mull", "talk", "talked", "pore", "gloss", "glossed", "run", "ran",
    "go", "went", "going", "do", "did", "redo", "chew", "puzzle", "say", "says", "said", "saying",
    "word",
];

/// Words after which a closing "enter" belongs to the sentence ("you can
/// enter").
const ENTER_IN_SENTENCE: &[&str] = &[
    "to", "please", "you", "i", "we", "they", "he", "she", "can", "cant", "cannot", "will", "wont",
    "not", "must", "should", "could", "would", "shall", "may", "might", "and", "or", "then",
    "never", "dont", "didnt", "t", "ll", "d", "let", "lets", "us",
];

impl VoiceCommands {
    /// An Enter or sign-off phrase that ends a longer utterance ("ship it
    /// over"): the text before it and the command. "literal over" at the
    /// end gives `Command::Literal` with the text to type as said.
    pub fn parse_tail(&self, transcript: &str) -> Option<(String, Command)> {
        if !self.enabled || !self.tail {
            return None;
        }
        let words: Vec<&str> = transcript.split_whitespace().collect();
        let said: Vec<String> = words.iter().map(|w| normalize(w)).collect();
        // Longest phrases first: "over and out" before "out"... and "over".
        let mut phrases: Vec<(Vec<String>, Command)> = self
            .sign_off
            .iter()
            .map(|p| normalize(p))
            .filter(|p| p.contains(' '))
            .map(|p| (p.split(' ').map(String::from).collect(), Command::SignOff))
            .chain(self.enter.iter().map(|p| {
                let p = normalize(p);
                (p.split(' ').map(String::from).collect(), Command::Enter)
            }))
            .filter(|(p, _): &(Vec<String>, Command)| !p.is_empty() && !p[0].is_empty())
            .collect();
        phrases.sort_by_key(|(p, _)| std::cmp::Reverse(p.len()));
        for (phrase, command) in phrases {
            let n = phrase.len();
            // Some words must come before it: the whole utterance is `parse`'s.
            if said.len() <= n || said[said.len() - n..] != phrase[..] {
                continue;
            }
            let mut cut = words.len() - n;
            // "it's" normalizes to "it s": its last part decides.
            let before = said[cut - 1].rsplit(' ').next().unwrap_or_default();
            let literal = self.literal.iter().any(|l| normalize(l) == before);
            if literal {
                let mut text = words[..cut - 1].to_vec();
                text.extend_from_slice(&words[cut..]);
                return Some((text.join(" "), Command::Literal(String::new())));
            }
            let last = phrase[n - 1].as_str();
            // "... or not, over" closes a question: "not" there is not
            // "it's not over".
            let or_not =
                before == "not" && cut >= 2 && said[cut - 2].rsplit(' ').next() == Some("or");
            if n == 1 && last == "over" && OVER_IN_SENTENCE.contains(&before) && !or_not {
                return None;
            }
            if n == 1 && last == "enter" {
                if ENTER_IN_SENTENCE.contains(&before) {
                    return None;
                }
                // "... and press enter": the key, not the words.
                if matches!(before, "press" | "hit") && cut > 1 {
                    cut -= 1;
                }
            }
            let body = words[..cut].join(" ");
            let body = body.trim_end_matches([',', ';', ':', ' ']).to_string();
            if normalize(&body).is_empty() {
                return None;
            }
            return Some((body, command));
        }
        None
    }
}

/// Start a run command's program detached: in a session of its own, with
/// no stdin, stdout or stderr, reaped by a thread so the engine never waits
/// for it. Returns its pid.
pub fn spawn_detached(argv: &[String]) -> std::io::Result<u32> {
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};
    let (program, args) = argv
        .split_first()
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "empty command"))?;
    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // SAFETY: setsid is async-signal-safe and touches no parent state.
    unsafe {
        cmd.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = cmd.spawn()?;
    let pid = child.id();
    std::thread::spawn(move || child.wait());
    Ok(pid)
}

/// Whether the process whose pid is in `pidfile` is alive. A missing or
/// stale file (the process crashed) is not running.
fn process_running(pidfile: &str) -> bool {
    let path = if let Some(rest) = pidfile.strip_prefix("~/") {
        std::env::var("HOME").map(|h| format!("{h}/{rest}"))
    } else if let Some(rest) = pidfile.strip_prefix("$XDG_RUNTIME_DIR") {
        std::env::var("XDG_RUNTIME_DIR").map(|d| format!("{d}{rest}"))
    } else {
        Ok(pidfile.to_string())
    };
    let Ok(path) = path else { return false };
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| s.trim().parse::<u32>().ok())
        .is_some_and(|pid| pid > 0 && std::path::Path::new(&format!("/proc/{pid}")).exists())
}

/// What `transcript` says after `phrase` (normalized, and known to start
/// `said`), as heard: "Hey, friend, how are you?" after "hey friend" is
/// "how are you?". Normalized if the words do not split there.
fn rest_after(transcript: &str, phrase: &str, said: &str) -> String {
    let words: Vec<&str> = transcript.split_whitespace().collect();
    for k in 1..words.len() {
        let head = normalize(&words[..k].join(" "));
        if head == phrase {
            return words[k..].join(" ");
        }
        if head.len() > phrase.len() {
            break;
        }
    }
    said[phrase.len()..].trim().to_string()
}

/// A number said in words, up to 999: "five hundred", "two hundred and
/// fifty", "a hundred", "twenty three", "one hundred 5". None for anything
/// else, so an ordinary sentence after "back" is never taken as a count.
fn spoken_number(words: &[&str]) -> Option<usize> {
    let unit = |w: &str| -> Option<usize> {
        Some(match w {
            "one" => 1,
            "two" => 2,
            "three" => 3,
            "four" => 4,
            "five" => 5,
            "six" => 6,
            "seven" => 7,
            "eight" => 8,
            "nine" => 9,
            "ten" => 10,
            "eleven" => 11,
            "twelve" => 12,
            "thirteen" => 13,
            "fourteen" => 14,
            "fifteen" => 15,
            "sixteen" => 16,
            "seventeen" => 17,
            "eighteen" => 18,
            "nineteen" => 19,
            d if !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit()) => {
                d.parse::<usize>().ok()?
            }
            _ => return None,
        })
    };
    let tens = |w: &str| -> Option<usize> {
        Some(match w {
            "twenty" => 20,
            "thirty" => 30,
            "forty" => 40,
            "fifty" => 50,
            "sixty" => 60,
            "seventy" => 70,
            "eighty" => 80,
            "ninety" => 90,
            _ => return None,
        })
    };
    let mut rest = words;
    let mut total = 0;
    // hundreds: "five hundred", "a hundred"
    if let [h, "hundred", tail @ ..] = rest {
        total = if matches!(*h, "a" | "one" | "an") {
            1
        } else {
            unit(h).filter(|n| (1..=9).contains(n))?
        } * 100;
        rest = tail;
        if let ["and", tail @ ..] = rest {
            if tail.is_empty() {
                return None; // "five hundred and": cut off, not a count
            }
            rest = tail;
        }
    } else if let ["hundred", tail @ ..] = rest {
        total = 100;
        rest = tail;
    }
    match rest {
        [] => {}
        [t, u] => total += tens(t)? + unit(u).filter(|n| *n < 10)?,
        [w] => total += tens(w).or_else(|| unit(w).filter(|n| total == 0 || *n < 100))?,
        _ => return None,
    }
    (total > 0).then_some(total)
}

/// A spoken count from 1 to `max`: digits, number words, and the homophones
/// ASR writes for them ("to", "for").
fn count_up_to(word: &str, max: usize) -> Option<usize> {
    let n = match word {
        "one" | "won" => 1,
        "two" | "to" | "too" => 2,
        "three" => 3,
        "four" | "for" => 4,
        "five" => 5,
        "six" => 6,
        "seven" => 7,
        "eight" => 8,
        "nine" => 9,
        "ten" => 10,
        "eleven" => 11,
        "twelve" => 12,
        "thirteen" => 13,
        "fourteen" => 14,
        "fifteen" => 15,
        "sixteen" => 16,
        "seventeen" => 17,
        "eighteen" => 18,
        "nineteen" => 19,
        "twenty" => 20,
        digits => digits.parse().ok()?,
    };
    (1..=max).contains(&n).then_some(n)
}

/// Linux input keycodes for a combination like "ctrl+b" or "alt+left",
/// modifiers first, as `ydotool key` takes them. None if any part is not a
/// known key name: ctrl, shift, alt, super, a-z, 0-9, f1-f12, enter, tab,
/// esc, space, backspace, delete, up, down, left, right, home, end,
/// pageup, pagedown.
pub fn keycodes(combo: &str) -> Option<Vec<u16>> {
    const LETTERS: &str = "abcdefghijklmnopqrstuvwxyz";
    const LETTER_CODES: [u16; 26] = [
        30, 48, 46, 32, 18, 33, 34, 35, 23, 36, 37, 38, 50, 49, 24, 25, 16, 19, 31, 20, 22, 47, 17,
        45, 21, 44,
    ];
    let code = |name: &str| -> Option<u16> {
        let name = name.trim().to_ascii_lowercase();
        if name.len() == 1 {
            let c = name.chars().next()?;
            if let Some(i) = LETTERS.find(c) {
                return Some(LETTER_CODES[i]);
            }
            if let Some(d) = c.to_digit(10) {
                return Some(if d == 0 { 11 } else { d as u16 + 1 });
            }
            return None;
        }
        if let Some(n) = name.strip_prefix('f').and_then(|n| n.parse::<u16>().ok()) {
            return match n {
                1..=10 => Some(58 + n),
                11 => Some(87),
                12 => Some(88),
                _ => None,
            };
        }
        Some(match name.as_str() {
            "ctrl" | "control" => 29,
            "shift" => 42,
            "alt" => 56,
            "super" | "meta" => 125,
            "enter" | "return" => 28,
            "tab" => 15,
            "esc" | "escape" => 1,
            "space" => 57,
            "backspace" => 14,
            "delete" | "del" => 111,
            "up" => 103,
            "down" => 108,
            "left" => 105,
            "right" => 106,
            "home" => 102,
            "end" => 107,
            "pageup" => 104,
            "pagedown" => 109,
            _ => return None,
        })
    };
    let codes = combo.split('+').map(code).collect::<Option<Vec<_>>>()?;
    (!codes.is_empty()).then_some(codes)
}

/// Combinations pressed one after another: "ctrl+a backspace", or with a
/// count, "ctrl+u*40" (e.g. clear every line of an input: in readline and
/// Claude Code another ctrl+u at a line start eats the line break above).
/// None if any part is not a key combination ([`keycodes`]).
pub fn key_sequence(spec: &str) -> Option<Vec<Vec<u16>>> {
    const MAX_REPEAT: usize = 200;
    let mut sequence = Vec::new();
    for part in spec.split([' ', ',']).filter(|p| !p.is_empty()) {
        let (combo, times) = match part.split_once('*') {
            Some((combo, n)) => (combo, n.parse::<usize>().ok()?),
            None => (part, 1),
        };
        if !(1..=MAX_REPEAT).contains(&times) {
            return None;
        }
        let codes = keycodes(combo)?;
        sequence.extend(std::iter::repeat_n(codes, times));
    }
    (!sequence.is_empty()).then_some(sequence)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_sequences() {
        assert_eq!(key_sequence("ctrl+u"), Some(vec![vec![29, 22]]));
        assert_eq!(key_sequence("ctrl+u*3").unwrap().len(), 3);
        assert_eq!(
            key_sequence("ctrl+a, backspace"),
            Some(vec![vec![29, 30], vec![14]])
        );
        assert_eq!(key_sequence("ctrl+u*0"), None);
        assert_eq!(key_sequence("ctrl+u*x"), None);
        assert_eq!(key_sequence("ctrl+nope"), None);
        assert_eq!(key_sequence(""), None);
    }

    #[test]
    fn speech_outside_text_fields_is_dropped_only_when_asked() {
        let mut commands = VoiceCommands {
            type_anyway: vec!["Steam".into()],
            ..Default::default()
        };
        assert_eq!(commands.route(Some(false), Some("hover")), Route::Type);
        commands.text_fields_only = true;
        assert_eq!(commands.route(Some(false), Some("hover")), Route::Drop);
        assert_eq!(commands.route(Some(true), Some("hover")), Route::Type);
        assert_eq!(
            commands.route(None, Some("hover")),
            Route::Type,
            "unknown: type"
        );
        assert_eq!(commands.route(Some(false), Some("steam")), Route::Type);
    }

    #[tokio::test]
    async fn steering_takes_an_utterance_when_its_command_exits_zero() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("heard");
        let script = dir.path().join("steer");
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\nprintf '%s' \"$1\" > {}\n[ \"$1\" = 'click search' ]\n",
                log.display()
            ),
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut commands = VoiceCommands {
            steer: vec![script.display().to_string()],
            ..Default::default()
        };
        assert!(commands.steer("click search").await);
        assert_eq!(std::fs::read_to_string(&log).unwrap(), "click search");
        assert!(!commands.steer("hello there").await);
        commands.steer = vec!["sleep".into()];
        commands.steer_timeout_ms = 50;
        assert!(!commands.steer("5").await, "a slow command loses to typing");
        commands.steer = vec!["/nonexistent/steer".into()];
        assert!(!commands.steer("x").await);
    }

    async fn shutdown_steer_worker(key: &[String]) {
        let slot = steer_worker_slot(key);
        let mut state = slot.lock().await;
        if let SteerWorkerState::Running(worker) = std::mem::replace(
            &mut *state,
            SteerWorkerState::Idle {
                transient_failures: 0,
            },
        ) {
            worker.kill_and_reap().await;
        }
    }

    fn write_executable(path: &std::path::Path, content: &str) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::write(path, content).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[tokio::test]
    async fn persistent_steer_worker_reuses_one_process_for_fast_queries() {
        let dir = tempfile::tempdir().unwrap();
        let spawns = dir.path().join("spawns");
        let script = dir.path().join("mock-voice-cmd");
        write_executable(
            &script,
            &format!(
                "#!/bin/sh\n\
                 if [ \"$1\" = 'serve' ]; then\n\
                     printf '1\\n' >> {}\n\
                     printf 'READY\\n'\n\
                     while IFS= read -r line; do\n\
                         case \"$line\" in\n\
                             *'\"text\":\"click search\"'*) printf '1\\n' ;;\n\
                             *) printf '0\\n' ;;\n\
                         esac\n\
                     done\n\
                     exit 0\n\
                 fi\n\
                 exit 1\n",
                spawns.display()
            ),
        );
        let commands = VoiceCommands {
            steer: vec![script.display().to_string(), "handle".into()],
            ..Default::default()
        };
        // First call spawns the resident worker and completes handshake.
        assert!(commands.steer("click search").await);
        // Subsequent queries reuse the resident stdio pipe in sub-millisecond time.
        let started = std::time::Instant::now();
        for _ in 0..5 {
            assert!(!commands.steer("just dictating some words").await);
            assert!(commands.steer("click search").await);
        }
        let elapsed = started.elapsed();
        assert!(
            elapsed < std::time::Duration::from_millis(10),
            "10 warm persistent steer queries should take <10ms total, took {:?}",
            elapsed
        );
        let spawn_count = std::fs::read_to_string(&spawns).unwrap().lines().count();
        assert_eq!(spawn_count, 1, "worker must be spawned once and reused");
        shutdown_steer_worker(&commands.steer).await;
    }

    #[tokio::test]
    async fn persistent_steer_worker_falls_back_when_serve_is_unsupported() {
        let dir = tempfile::tempdir().unwrap();
        let serve_attempts = dir.path().join("serve_attempts");
        let script = dir.path().join("legacy-voice-cmd");
        write_executable(
            &script,
            &format!(
                "#!/bin/sh\n\
                 if [ \"$1\" = 'serve' ]; then\n\
                     printf '1\\n' >> {}\n\
                     exit 2\n\
                 fi\n\
                 [ \"$1\" = 'handle' ] && [ \"$2\" = 'click search' ]\n",
                serve_attempts.display()
            ),
        );
        let commands = VoiceCommands {
            steer: vec![script.display().to_string(), "handle".into()],
            ..Default::default()
        };
        assert!(commands.steer("click search").await);
        assert!(!commands.steer("hello world").await);
        assert!(commands.steer("click search").await);
        let attempts = std::fs::read_to_string(&serve_attempts)
            .unwrap()
            .lines()
            .count();
        assert_eq!(
            attempts, 1,
            "serve should be probed once then cached as unsupported"
        );
    }

    #[tokio::test]
    async fn persistent_steer_worker_respawns_after_timeout_and_eof() {
        let dir = tempfile::tempdir().unwrap();
        let spawns = dir.path().join("spawns");
        let script = dir.path().join("flaky-voice-cmd");
        write_executable(
            &script,
            &format!(
                "#!/bin/sh\n\
                 if [ \"$1\" = 'serve' ]; then\n\
                     printf '1\\n' >> {}\n\
                     printf 'READY\\n'\n\
                     while IFS= read -r line; do\n\
                         case \"$line\" in\n\
                             *hang*) sleep 5 ;;\n\
                             *crash*) exit 1 ;;\n\
                             *click*) printf '1\\n' ;;\n\
                             *) printf '0\\n' ;;\n\
                         esac\n\
                     done\n\
                     exit 0\n\
                 fi\n\
                 exit 1\n",
                spawns.display()
            ),
        );
        let commands = VoiceCommands {
            steer: vec![script.display().to_string(), "handle".into()],
            steer_timeout_ms: 250,
            ..Default::default()
        };
        assert!(commands.steer("click search").await);
        // Timeout kills and reaps worker #1 and returns false.
        assert!(!commands.steer("hang now").await);
        // Next utterance transparently respawns worker #2 and succeeds.
        assert!(commands.steer("click search").await);
        // Crash/EOF tears down worker #2 and returns false.
        assert!(!commands.steer("crash now").await);
        // Next utterance transparently respawns worker #3 and succeeds.
        assert!(commands.steer("click search").await);
        let spawn_count = std::fs::read_to_string(&spawns).unwrap().lines().count();
        assert_eq!(spawn_count, 3, "expected initial spawn + 2 respawns");
        shutdown_steer_worker(&commands.steer).await;
    }

    #[tokio::test]
    async fn persistent_steer_worker_latches_unsupported_after_ready_timeouts() {
        let dir = tempfile::tempdir().unwrap();
        let serve_attempts = dir.path().join("serve_attempts");
        let script = dir.path().join("slow-voice-cmd");
        write_executable(
            &script,
            &format!(
                "#!/bin/sh\n\
                 if [ \"$1\" = 'serve' ]; then\n\
                     printf '1\\n' >> {}\n\
                     sleep 5\n\
                     exit 0\n\
                 fi\n\
                 exit 0\n",
                serve_attempts.display()
            ),
        );
        let commands = VoiceCommands {
            steer: vec![script.display().to_string(), "handle".into()],
            ..Default::default()
        };
        let fast = std::time::Duration::from_millis(60);
        // First MAX_STEER_TRANSIENT_FAILURES attempts time out and return None,
        // then subsequent calls must stay latched Unsupported without respawning.
        for _ in 0..(MAX_STEER_TRANSIENT_FAILURES + 3) {
            assert_eq!(
                commands
                    .steer_persistent_with_ready_timeout("click search", fast)
                    .await,
                None
            );
        }
        let attempts = std::fs::read_to_string(&serve_attempts)
            .unwrap()
            .lines()
            .count();
        assert_eq!(
            attempts, MAX_STEER_TRANSIENT_FAILURES as usize,
            "slow serve should latch Unsupported after MAX_STEER_TRANSIENT_FAILURES"
        );
    }

    #[tokio::test]
    async fn persistent_steer_worker_eof_after_write_does_not_rerun_oneshot() {
        let dir = tempfile::tempdir().unwrap();
        let invocations = dir.path().join("invocations");
        let script = dir.path().join("crash-after-read-voice-cmd");
        write_executable(
            &script,
            &format!(
                "#!/bin/sh\n\
                 if [ \"$1\" = 'serve' ]; then\n\
                     printf 'READY\\n'\n\
                     while IFS= read -r line; do\n\
                         printf 'serve\\n' >> {0}\n\
                         case \"$line\" in\n\
                             *crash*) exit 1 ;;\n\
                             *) printf '1\\n' ;;\n\
                         esac\n\
                     done\n\
                     exit 0\n\
                 fi\n\
                 printf 'oneshot\\n' >> {0}\n\
                 exit 0\n",
                invocations.display()
            ),
        );
        let commands = VoiceCommands {
            steer: vec![script.display().to_string(), "handle".into()],
            steer_timeout_ms: 500,
            ..Default::default()
        };
        assert!(commands.steer("click search").await);
        // Worker reads request, records "serve", then exits (EOF on stdout).
        // steer() must return false and MUST NOT fall back to one-shot.
        assert!(!commands.steer("crash now").await);
        let log: Vec<String> = std::fs::read_to_string(&invocations)
            .unwrap()
            .lines()
            .map(String::from)
            .collect();
        assert_eq!(
            log,
            vec!["serve", "serve"],
            "EOF after request was written must not re-run non-idempotent one-shot: {log:?}"
        );
        shutdown_steer_worker(&commands.steer).await;
    }

    #[test]
    fn configured_phrases_add_to_the_built_in_ones() {
        let commands: VoiceCommands = toml::from_str(
            r#"
            enabled = true
            sleep = ["fuck off clanker", "Ears off."]
            enter = ["over"]
            "#,
        )
        .unwrap();
        assert_eq!(commands.sleep, ["ears off", "fuck off clanker"]);
        assert_eq!(commands.enter, ["enter", "over"]);
        assert_eq!(commands.wake, default_wake());
        assert_eq!(commands.parse("Enter."), Some(Command::Enter));
        assert_eq!(commands.parse("Over."), Some(Command::Enter));
    }

    fn over() -> VoiceCommands {
        VoiceCommands {
            enabled: true,
            enter: vec!["over".into(), "enter".into()],
            ..VoiceCommands::default()
        }
    }

    #[test]
    fn a_closing_over_or_enter_presses_enter() {
        let c = over();
        let tail = |t: &str| c.parse_tail(t);
        assert_eq!(
            tail("ship it to main over"),
            Some(("ship it to main".into(), Command::Enter))
        );
        assert_eq!(
            tail("Ship it to main, over."),
            Some(("Ship it to main".into(), Command::Enter))
        );
        assert_eq!(
            tail("run the tests and press enter"),
            Some(("run the tests and".into(), Command::Enter))
        );
        assert_eq!(
            tail("thanks over and out"),
            Some(("thanks".into(), Command::SignOff))
        );
        // Part of the sentence.
        assert_eq!(tail("the game is over"), None);
        assert_eq!(tail("it's over"), None);
        assert_eq!(tail("let's start over"), None);
        assert_eq!(tail("you can enter"), None);
        assert_eq!(tail("between saying over"), None);
        assert_eq!(tail("it's not over"), None);
        // Heard on the desktop 2026-11-30: both were meant to send.
        assert_eq!(
            tail("check if it has already been sorted out or not over"),
            Some((
                "check if it has already been sorted out or not".into(),
                Command::Enter
            ))
        );
        assert_eq!(
            tail("between saying over and over over"),
            Some(("between saying over and over".into(), Command::Enter))
        );
        assert_eq!(tail("between saying over and over"), None);
        // The whole utterance is `parse`'s, not a tail.
        assert_eq!(tail("over"), None);
        assert_eq!(tail("over and out"), None);
        // "literal" keeps the word as text.
        assert_eq!(
            tail("we are done literal over"),
            Some(("we are done over".into(), Command::Literal(String::new())))
        );
        // A one-word sign-off ("peace") is too common to end on.
        let c = VoiceCommands {
            sign_off: vec!["over and out".into(), "peace".into()],
            ..over()
        };
        assert_eq!(c.parse_tail("world peace"), None);
        let off = VoiceCommands {
            tail: false,
            ..over()
        };
        assert_eq!(off.parse_tail("ship it over"), None);
    }

    #[test]
    fn only_key_commands_press_keys() {
        let commands = over();
        assert!(commands.parse("Over.").unwrap().presses_key());
        assert!(!commands.parse("literal over").unwrap().presses_key());
        assert_eq!(VoiceCommands::default().accept_ms, 200);
    }

    #[test]
    fn key_phrases_press_their_combination() {
        let mut commands = over();
        commands.keys.insert("background".into(), "ctrl+b".into());
        commands.keys.insert("broken".into(), "ctrl+nope".into());
        assert_eq!(
            commands.parse("Background."),
            Some(Command::Keys("ctrl+b".into()))
        );
        assert!(commands.parse("Background.").unwrap().presses_key());
        assert_eq!(commands.parse("Run it in the background."), None);
        assert_eq!(commands.parse("Broken."), None, "bad combos are dictation");
    }

    #[test]
    fn escape_and_up_are_built_in_and_up_takes_a_count() {
        let commands = over();
        assert_eq!(commands.parse("Escape."), Some(Command::Keys("esc".into())));
        assert_eq!(commands.parse("Up."), Some(Command::Keys("up".into())));
        assert_eq!(commands.parse("up 3"), Some(Command::Keys("up*3".into())));
        assert_eq!(
            commands.parse("Up three."),
            Some(Command::Keys("up*3".into()))
        );
        assert_eq!(commands.parse("up one"), Some(Command::Keys("up".into())));
        assert_eq!(
            commands.parse("up twenty"),
            Some(Command::Keys("up*20".into()))
        );
        assert_eq!(commands.parse("up 21"), None);
        assert_eq!(commands.parse("Up the hill."), None);
        assert_eq!(commands.parse("escape velocity"), None);
        assert!(key_sequence("up*3").is_some());
    }

    #[test]
    fn clear_in_discord_selects_and_deletes() {
        let commands = VoiceCommands::default();
        assert_eq!(
            commands.keys_in("ctrl+u", Some("discord")),
            "ctrl+a backspace"
        );
        assert_eq!(
            commands.keys_in("ctrl+u*40", Some("Discord")),
            "ctrl+a backspace"
        );
        assert_eq!(commands.keys_in("ctrl+u", Some("Alacritty")), "ctrl+u");
        assert_eq!(commands.keys_in("ctrl+u", None), "ctrl+u");
        let config: VoiceCommands = toml::from_str(
            "[app_keys.Slack]\n\"ctrl+u\" = \"ctrl+a backspace\"\n[app_keys.discord]\n\"ctrl+u\" = \"\"\n",
        )
        .unwrap();
        assert_eq!(config.keys_in("ctrl+u", Some("slack")), "ctrl+a backspace");
        assert_eq!(
            config.keys_in("ctrl+u", Some("discord")),
            "ctrl+u",
            "removed"
        );
        assert_eq!(
            config.keys_in("ctrl+u*40", Some("discord")),
            "ctrl+a backspace"
        );
    }

    #[test]
    fn configured_keys_override_and_remove_built_ins() {
        let config: VoiceCommands =
            toml::from_str("[keys]\nup = \"\"\nback = \"alt+left\"\nclear = \"ctrl+u*40\"\n")
                .unwrap();
        assert_eq!(config.keys.get("escape").map(String::as_str), Some("esc"));
        assert!(!config.keys.contains_key("up"));
        let mut commands = over();
        commands.keys = config.keys;
        assert_eq!(commands.parse("up"), None);
        assert_eq!(
            commands.parse("clear"),
            Some(Command::Keys("ctrl+u*40".into()))
        );
        assert_eq!(commands.parse("clear two"), None, "sequences take no count");
    }

    #[test]
    fn in_one_word_alone_joins() {
        let commands = over();
        assert_eq!(commands.parse("In one word."), Some(Command::Join));
        assert_eq!(commands.parse("as one word"), Some(Command::Join));
        assert_eq!(commands.parse("fore grounder in one word"), None);
        assert!(Command::Join.presses_key());
    }

    #[test]
    fn key_combinations_map_to_keycodes() {
        assert_eq!(keycodes("ctrl+b"), Some(vec![29, 48]));
        assert_eq!(keycodes("Ctrl + Shift + T"), Some(vec![29, 42, 20]));
        assert_eq!(keycodes("alt+left"), Some(vec![56, 105]));
        assert_eq!(keycodes("f5"), Some(vec![63]));
        assert_eq!(keycodes("1"), Some(vec![2]));
        assert_eq!(keycodes("0"), Some(vec![11]));
        assert_eq!(keycodes("esc"), Some(vec![1]));
        assert_eq!(keycodes("ctrl+"), None);
        assert_eq!(keycodes("hyper+b"), None);
    }

    #[test]
    fn scratch_that_undoes() {
        let commands = over();
        assert_eq!(commands.parse("Scratch that."), Some(Command::Undo));
        assert_eq!(commands.parse("Scratch that line, please."), None);
        assert!(Command::Undo.presses_key());
    }

    #[test]
    fn disabled_recognizes_nothing() {
        assert_eq!(VoiceCommands::default().parse("Enter."), None);
    }

    #[test]
    fn whole_utterance_only() {
        let c = over();
        assert_eq!(c.parse("Over."), Some(Command::Enter));
        assert_eq!(c.parse("  over! "), Some(Command::Enter));
        assert_eq!(c.parse("Enter"), Some(Command::Enter));
        assert_eq!(c.parse("It's over now."), None);
        assert_eq!(c.parse("Over and out."), Some(Command::SignOff));
        assert_eq!(c.parse("Over and out of time."), None);
        assert_eq!(c.parse("Press enter to continue."), None);
    }

    #[test]
    fn back_takes_a_count_from_one_to_999() {
        let c = over();
        assert_eq!(c.parse("Back 3."), Some(Command::Back(3)));
        assert_eq!(c.parse("Back, three."), Some(Command::Back(3)));
        assert_eq!(c.parse("back two"), Some(Command::Back(2)));
        assert_eq!(c.parse("Back to."), Some(Command::Back(2)));
        assert_eq!(c.parse("Back 10."), Some(Command::Back(10)));
        assert_eq!(c.parse("Back two words."), Some(Command::Back(2)));
        assert_eq!(c.parse("back two tokens"), Some(Command::BackTokens(2)));
        assert_eq!(c.parse("Back 3 tokens."), Some(Command::BackTokens(3)));
        assert_eq!(c.parse("back one token"), Some(Command::BackTokens(1)));
        assert_eq!(c.parse("back two apples"), None);
        let tokens = VoiceCommands {
            back_unit: BackUnit::Tokens,
            ..c.clone()
        };
        assert_eq!(tokens.parse("back two"), Some(Command::BackTokens(2)));
        assert_eq!(tokens.parse("back two words"), Some(Command::Back(2)));
        assert_eq!(
            c.parse("Back five hundred tokens."),
            Some(Command::BackTokens(500))
        );
        assert_eq!(
            c.parse("back two hundred and fifty words"),
            Some(Command::Back(250))
        );
        assert_eq!(
            c.parse("back a hundred tokens"),
            Some(Command::BackTokens(100))
        );
        assert_eq!(c.parse("back twenty three words"), Some(Command::Back(23)));
        assert_eq!(c.parse("back fifty tokens"), Some(Command::BackTokens(50)));
        assert_eq!(c.parse("back twenty three"), None, "above 10 needs a unit");
        assert_eq!(c.parse("back five hundred and"), None);
        assert_eq!(c.parse("back 0 hundred five tokens"), None);
        assert_eq!(c.parse("back one hundred and tokens"), None);
        assert_eq!(c.parse("back to words"), None, "no homophones with a unit");
        assert_eq!(c.parse("back to"), Some(Command::Back(2)));
        assert_eq!(c.parse("back 500 tokens"), Some(Command::BackTokens(500)));
        assert_eq!(c.parse("back to the future"), None);
        assert_eq!(c.parse("back two thousand tokens"), None);
        assert_eq!(c.parse("Back 11."), None, "above 10 needs a unit");
        assert_eq!(c.parse("Back 11 words."), Some(Command::Back(11)));
        assert_eq!(c.parse("Back 1000 words."), None);
        assert_eq!(c.parse("Back 0."), None);
        assert_eq!(c.parse("Back."), None, "a bare back is dictation");
        assert_eq!(c.parse("Back to the drawing board."), None);
        assert_eq!(c.parse("Backup 3."), None);
        assert!(Command::Back(3).presses_key());
        assert_eq!(Command::Back(3).label(), "back:3");
    }

    #[test]
    fn backtrack_phrase() {
        let c = over();
        assert_eq!(c.parse("Backtrack."), Some(Command::Backtrack));
        assert_eq!(c.parse("Back track!"), Some(Command::Backtrack));
        assert_eq!(c.parse("Let's backtrack a bit."), None);
    }

    #[test]
    fn new_line_phrase() {
        let c = over();
        assert_eq!(c.parse("New line."), Some(Command::NewLine));
        assert_eq!(c.parse("New-line"), Some(Command::NewLine));
        assert_eq!(c.parse("A new line of code."), None);
    }

    #[test]
    fn literal_types_the_rest_as_text() {
        let c = over();
        assert_eq!(
            c.parse("Literal over."),
            Some(Command::Literal("over.".into()))
        );
        assert_eq!(
            c.parse("literal, new line"),
            Some(Command::Literal("new line".into()))
        );
        assert_eq!(c.parse("Literal."), None, "nothing to type");
        assert_eq!(c.parse("Literally over."), None);
    }

    fn run(name: &str, argv: &[&str]) -> Option<Command> {
        Some(Command::Run {
            name: name.into(),
            argv: argv.iter().map(|s| s.to_string()).collect(),
        })
    }

    #[test]
    fn friend_phrases_run_by_default_even_with_commands_off() {
        let c = VoiceCommands::default();
        assert!(!c.enabled);
        assert_eq!(
            c.parse("Hey friend."),
            run("friend-wake", &["friend", "wake"])
        );
        assert_eq!(
            c.parse("Hey, friend!"),
            run("friend-wake", &["friend", "wake"])
        );
        assert_eq!(
            c.parse("OK friend"),
            run("friend-wake", &["friend", "wake"])
        );
        assert_eq!(
            c.parse("Okay, friend."),
            run("friend-wake", &["friend", "wake"])
        );
        assert_eq!(
            c.parse("Bye-bye, friend."),
            run("friend-dismiss", &["friend", "dismiss"])
        );
        assert_eq!(
            c.parse("Goodbye friend"),
            run("friend-dismiss", &["friend", "dismiss"])
        );
        assert_eq!(c.parse("Enter."), None, "keys stay behind enabled");
        assert!(c.parse("Hey friend.").unwrap().presses_key());
        assert_eq!(c.parse("Hey friend.").unwrap().label(), "friend-wake");
    }

    #[test]
    fn prefix_passes_the_rest_as_heard() {
        let c = VoiceCommands::default();
        assert_eq!(
            c.parse("Hey, friend, how are you?"),
            run("friend-wake", &["friend", "wake", "--say", "how are you?"])
        );
        assert_eq!(
            c.parse("hi friend what's the weather"),
            run(
                "friend-wake",
                &["friend", "wake", "--say", "what's the weather"]
            )
        );
        assert_eq!(
            c.parse("Hey friend..."),
            run("friend-wake", &["friend", "wake"])
        );
        assert_eq!(
            c.parse("My friend said hey friend."),
            None,
            "phrase must lead"
        );
        assert_eq!(c.parse("Hey friendly neighbour."), None, "whole words only");
        assert_eq!(
            c.parse("Bye friend, see you."),
            None,
            "dismiss is no prefix"
        );
    }

    #[test]
    fn run_entries_merge_over_the_builtins() {
        let toml = r#"
            [run.friend-wake]
            phrases = ["yo friend"]
            rest_flag = ""

            [run.friend-dismiss]
            enabled = false

            [run.music]
            phrases = ["play music"]
            command = ["playerctl", "play"]
        "#;
        let c: VoiceCommands = toml::from_str(toml).unwrap();
        assert_eq!(c.parse("Hey friend."), None, "phrases replaced");
        assert_eq!(
            c.parse("Yo friend, hello"),
            run("friend-wake", &["friend", "wake", "hello"]),
            "command and prefix kept, flag dropped"
        );
        assert_eq!(c.parse("Bye friend."), None, "built-in removed");
        assert_eq!(c.parse("Play music!"), run("music", &["playerctl", "play"]));
        assert_eq!(c.parse("Play music now"), None, "no prefix by default");

        let back = toml::to_string(&c).unwrap();
        assert!(
            !back.contains("\"bye friend\""),
            "built-ins are not saved: {back}"
        );
        assert_eq!(toml::from_str::<VoiceCommands>(&back).unwrap(), c);
    }

    #[test]
    fn friend_by_name_only_while_its_process_runs() {
        let dir = std::env::temp_dir().join(format!("ears-while-running-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let alive = dir.join("alive.pid");
        let stale = dir.join("stale.pid");
        std::fs::write(&alive, std::process::id().to_string()).unwrap();
        std::fs::write(&stale, "999999999").unwrap();
        let with = |pidfile: &std::path::Path| -> VoiceCommands {
            toml::from_str(&format!(
                "[run.friend-name]\nwhile_running = {:?}\n",
                pidfile.to_str().unwrap()
            ))
            .unwrap()
        };
        let on = with(&alive);
        assert_eq!(
            on.parse("Friend."),
            run("friend-name", &["friend", "wake", "--take"])
        );
        assert_eq!(
            on.parse("Friend, what time is it?"),
            run(
                "friend-name",
                &["friend", "wake", "--take", "--say", "what time is it?"]
            )
        );
        assert_eq!(
            on.parse("Hey friend."),
            run("friend-wake", &["friend", "wake"]),
            "hey friend stays the summon"
        );
        assert_eq!(on.parse("My friend called."), None, "the name must lead");
        assert_eq!(on.parse("Friendly fire."), None, "whole words only");
        assert_eq!(
            with(&stale).parse("Friend."),
            None,
            "crashed: not on screen"
        );
        assert_eq!(
            with(&dir.join("gone.pid")).parse("Friend."),
            None,
            "not on screen"
        );
        let always: VoiceCommands =
            toml::from_str("[run.friend-name]\nwhile_running = \"\"\n").unwrap();
        assert_eq!(
            always.parse("Friend."),
            run("friend-name", &["friend", "wake", "--take"]),
            "empty: always heard"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn run_switch_turns_them_all_off() {
        let c: VoiceCommands = toml::from_str("enabled = true\n[run]\nenabled = false\n").unwrap();
        assert!(c.run.resolved().is_empty());
        assert_eq!(c.parse("Hey friend."), None);
        assert_eq!(c.parse("Enter."), Some(Command::Enter));
        let c: VoiceCommands = toml::from_str("[run.broken]\nphrases = [\"x y\"]\n").unwrap();
        assert_eq!(c.parse("x y"), None, "no program, no command");
    }

    #[test]
    fn key_commands_win_and_literal_escapes_a_run_phrase() {
        let mut c = over();
        c.enter.push("hey friend".into());
        assert_eq!(c.parse("Hey friend."), Some(Command::Enter));
        let c = over();
        assert_eq!(
            c.parse("Literal hey friend."),
            Some(Command::Literal("hey friend.".into()))
        );
    }

    #[test]
    fn detached_spawn_reports_a_missing_program() {
        let err = spawn_detached(&["ears-test-no-such-program".into()]).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::NotFound);
        assert!(spawn_detached(&[]).is_err());
    }
}
