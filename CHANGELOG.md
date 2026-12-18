# Changelog

All notable changes to the ears project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

- New VAD colours: white idle (was orange standby), orange IPA mode
  (`language_servers.ipa` typed, commands still heard as words), yellow
  command mode (was purple), green talking stick (was yellow), red mute
  (nothing heard but the wake phrase and colour words; `ears mute`), purple
  decisions (was red). Every mode but mute and an open decision fades to
  white after `vad.idle_after_s` (default 120) without speech. `mode.json`
  gains `ipa` and `mute`; `ears feed` the state `mute` and the route `ipa`.
- `ears language` and "set language ..." by voice: the dictation language,
  persisted, winning over the keyboard layout; `raw_text` language servers.
- `ears feed`: what ears is doing as JSON lines for displays, in
  foregrounder's feed contract version 1 (ears RFC 0005): mode, route, mic
  level, faults, subtitles, decisions, chant. It sends no colours and never
  opens the mic. The desktop VAD publishes its input level on
  `level.sock` in the state dir, and in `vad-health.json` as `level`.
- `extensions/overlay`: the ears light and subtitles (a Quickshell scene fed
  by `ears-overlay`, moved here from HAIos), with a user unit. `install.sh
  --overlay` installs it, and Quickshell where pacman has it. On Wayland it
  is offered by default.
- `examples/hei`: a complete voice-driven desktop configuration with a map
  of how its pieces connect.
- `focus_target = "mouse"` (Hyprland): dictate into the window under the
  mouse pointer instead of the keyboard-focused one, for
  `input:follow_mouse = 3`. ears focuses it when speech starts, before any
  ghost text, and gives focus back after delivery (`restore_focus`, on by
  default) if focus did not move meanwhile; the pointer stays where it is.
  `ears focus-target keyboard|mouse|toggle|status` and the
  `focus-target-*` command socket verbs switch it at runtime, persisted in
  `$XDG_STATE_HOME/ears/focus-target`. Covers VAD, the TUI and push-to-talk.
- overlay: command mode pulses a dim violet while its embeddings load, and
  a missing configured mic (ears on a fallback one) shows as a warning rim.
  Ported from HAIos (hai-os#753).
- overlay: the top edge, the machine's voice (opt-in, `ears-overlay voice
  on`). While an agent speaks through agent-tools' `say`, a wave in that
  agent's colour hangs from the top of every screen, under the bar, driven
  by the default sink's monitor, with who speaks and the line below it.
  Ported from the HAIos prototype (hai-os#726).
- overlay: `extensions/overlay/test-ears-overlay.sh`, hermetic feed tests,
  run in CI.

### Fixed

- overlay: the feed ends when its scene does. Stopping `qs` left an idle
  feed running until its next write.
- overlay: `ears-overlay run` stops a scene `start` left detached, so
  autostart and the user unit no longer draw two lights.

## [1.3.0] - 2026-11-23

### Added

- One-line install: `curl -fsSL .../install.sh | sh`. `install.sh` now checks
  the runtime dependencies and offers to install the missing ones (pacman,
  apt, dnf, zypper, apk), downloads the release binary for the CPU with its
  checksum, and builds with cargo where there is none (musl, other CPUs,
  Termux with `ort-dynamic`, glibc older than 2.35). `--service` installs the
  ears-vad user unit. In a checkout it still builds that checkout.
- Releases build x86_64 and aarch64 on Ubuntu 22.04 (glibc 2.35, instead of
  the newest runner's 2.39), and publish `ears-linux-<arch>.tar.gz` under a
  fixed name with a `.sha256` next to each archive.
- `ort-dynamic` also finds Termux's ONNX Runtime.

### Changed

- `grammars/bash.gbnf`: the body is optional (silence no longer forces a
  command out), words cannot end in "." or ",", a command may end in one
  sentence period, and more commands (nvim, yay, pacman, gh, rg, ...) or a
  script path are allowed. The canonical copy moved into the vLLM plugin
  package; `grammars/bash.gbnf` links to it.
- VAD keeps its mode (dictation, standby, command, vision) in one value
  (`src/vad_mode.rs`) and changes it in one place. Besides the markers
  (`vad.standby`, `vad.command`, `vad.vision`, all still written), it
  publishes `mode.json` (`{"mode":"command"}`) in the runtime dir.
  Two combinations that were possible are gone: `ears command on` in standby
  now wakes first, as saying "command" does (it left the light orange while
  actions fired), and standing by in vision mode leaves vision mode, as
  "orange" does (the light stayed pink, and waking went back to vision).

### Fixed

- `ears vad` exits with an error when it gives up on a lost microphone (8
  capture restarts in a row) or cannot restart itself, instead of exiting 0
  like a VAD stopped on purpose. A supervisor such as
  `contrib/systemd/ears-vad.service` now starts it again.
- Entering command mode no longer waits for the embedding server on the
  audio path (the capture backed up and was killed, #259). Text anchors
  missing from the cache are embedded by a task, in batches; meanwhile the
  mode is on, `vad.command.loading` is up beside `vad.command`, and only an
  action's exact words fire it. The cache is saved as it fills (atomically),
  so an interrupted load resumes, and records the server's model
  (`/v1/models`): the same model at another address reuses it. A cache
  without a model is still matched by address and gains the model at its
  next write.
- VAD no longer captures from another microphone in silence when the
  configured `device` is missing from PipeWire (#258). Each capture start
  checks it; when absent, a warning names the source used instead,
  `vad-health.json` gains `device_configured`, `device_opened` and
  `device_missing`, and `mic_warning` reads `configured mic missing`. The
  new optional `device_fallbacks` list is tried in order before PipeWire's
  default source.

- Live stream to a server on another machine: Nagle is off, a keepalive
  ping notices a server that vanished without closing (reboot, dropped
  Wi-Fi) within 10 s instead of after TCP's many-minute timeout, a missing
  `final` after a silent wait reconnects instead of trusting the socket,
  and a server without the stream endpoint is asked again after 5 minutes
  instead of never.

- Run commands: `[commands.run.<name>]` maps spoken phrases to a program,
  started detached, in every VAD mode including standby and with typing off,
  and independent of `[commands] enabled`. Built in: "hey friend" runs
  `friend wake` (prefix: the rest goes to `--say`) and "bye friend" runs
  `friend dismiss`. The phrase is never typed or published as text, only as
  a `VoiceCommand` event.
- `live_rollback_words` and `live_min_step_ms` config options tune continuous
  live decoding: how many trailing words stay revisable, and how much new
  audio the streaming server waits for between decodes.
- A ghost too long for its tmux pane row wraps over the pane's rows below
  (patched Alacritty with `colors.preedit.wrap`) instead of opening the
  fcitx popup (#184).

### Added

- Command mode: "command" on its own switches VAD to routing raw speech to
  actions by embedding (EmbeddingGemma 2, nearest-neighbour vote over text and
  voice anchors, z-scored per kind), with no transcription. Actions live in
  `~/.config/ears/actions.toml` (written on first use); `ears teach ACTION`
  records your phrasing as an anchor, clear firings add theirs, "wrong" takes
  the last back. `vad.command` marks the mode for the ears light (violet).
- Bash at a shell prompt: in VAD mode, an utterance that starts while an
  Alacritty window at a bash/zsh/fish prompt is focused is decoded under the
  bash grammar, with ghost text; anything else stays dictation
  (`bash_terminal`, default on). Spoken symbols ("dash la", "dot dot") become
  shell text and a trailing sentence period is dropped.
- Stream protocol: `start.grammar` constrains an utterance's decodes; the
  plugin forward-scans the settled text to pick a fixed continuation rule
  (`cont`, `cont_dq`, `cont_sq`), so each grammar compiles once. `ready`
  advertises it with `grammar: true`.
- `vad-health.json` reports transcription server reachability as `asr`
  (`state` ok/degraded/down/unknown, `path`, `last_ok_ms`, `last_error`),
  kept current by a `/health` probe while the live stream is not up.

## [1.2.0] - 2026-09-28

Reconciles the package, CLI, tag, and release versions after the historical
generated-build `v1.1.x` series, and ships everything below.

### Fixed
- VAD pipeline could freeze forever after a transcription: typing helpers (`wtype`, `ydotool`) and desktop probes (`hyprctl`, `which`) were run synchronously on the async worker with no deadline. Every such child is now spawned with a bounded wait that kills and reaps it on expiry, and typing runs via `block_in_place` so the capture reader and event loop keep running. A typing timeout is reported as an error (text may be partially delivered) and is never retried.
- Volume stayed ducked when a probable-speech candidate was rejected before confirmation. The engine now emits `SpeechRejected` on that edge (no audio cue) and the ducker restores on it. Duck/restore operations are serialized and epoch-guarded so a late duck can never run after a restore.
- Microphone loss was invisible: `ContinuousCapture::is_running()` reported false immediately after `start()`, `stop()` was a no-op, and a dead `pw-record` left the pipeline idling with a healthy-looking status. The child is now owned in a shared slot (kill + reap from `stop()`/`Drop`), reader liveness is published through `status_rx()`, and the pipeline emits `CaptureStopped { reason }`. The TUI turns listening off and logs the reason; headless `ears vad` exits and resets the state file to idle.
- Desktop capability detection (`hyprctl` + `which wtype`) is probed once per session with bounded probes instead of on every segment; `TextInput::refresh_capabilities()` forces a re-probe after a typing backend failure.
- Bash-mode VAD now types each speech segment as a discrete command without accumulating prior commands or requiring progressive typing.
- Bash mode without a configured model fails immediately instead of retrying a permanent configuration error.

### Added
- Ghost completion: `ears ghost` (hands-free) and `ears toggle --ghost` (push-to-talk) show the transcript so far as inline preedit text via the `earsghost` fcitx5 addon and commit it when the utterance ends.
- Continuous live decoding for Qwen3-ASR on vLLM (`live_decoding = "continuous"`): the preview decodes only new audio against a settled prefix instead of re-transcribing the whole clip every tick (#144).
- Persistent streaming over the `ears_stream` protocol, with a vLLM endpoint plugin in `vllm-plugin/`; ears falls back to per-tick decoding when the stream is unavailable.
- Independent desktop VAD health supervision with atomic `vad-health.json` snapshots: exact owner identity, microphone and detector progress, probability/rejection measurements, processing stage, backlog, and typing suspension. Opt-in periodic debug summaries help distinguish capture loss, rejected speech, and stalled downstream work without recording audio or transcripts. Only one desktop health owner per state directory may start.
- Typing or Enter failure pauses further keyboard input while transcription continues; check the target and restart listening to resume. Clipboard preservation failures abort paste before mutation.
- `StreamingEvent::SpeechRejected` and `StreamingEvent::CaptureStopped { reason }` (additive; existing variants and payloads unchanged).
- Deterministic probability-sequence tests for the VAD state machine and engine events (candidate rejection, confirmation, silence termination, second/third utterances) and fake-backend ducking tests including the late-duck race.

### Changed
- Upgraded Ratatui to 0.30.2 and Crossterm to 0.29.0, removing the transitive `lru` 0.12.5 and `paste` 1.0.15 RustSec findings.
- Declared and continuously checks Rust 1.88 as the minimum supported Rust version.
- Default `vad.max_silence_duration_ms` raised from 700 ms to 1200 ms so natural mid-sentence pauses no longer split one request into several utterances. Explicit values in existing configs are unchanged; lower it for faster dispatch.
- Reconciled the Cargo package, CLI, Git tag, and GitHub release version at `1.2.0` after the historical generated-build `v1.1.x` series (latest `v1.1.144` was built from package version `1.0.0`).
- Releases now use intentional Semantic Versioning bumps, validate tag and package agreement, and verify the built binary reports the published version. See `docs/RELEASING.md`.

## [1.0.0] - 2026-05-09

First public release. Ears is now considered stable and ready for general use.

### Added
- `ears test [FILE]` — validate the active profile: prints a summary (server, endpoint, model, device, language, masked API key), runs a server health check, and optionally transcribes a sample audio file. Exits non-zero on failure.
- Warning when the configured `server` URL ends in `/v1` — ears appends `/v1/audio/transcriptions` itself, so a trailing `/v1` produces a doubled `/v1/v1/...` path that 404s.
- Volume ducking — optionally lowers system volume while VAD detects speech, restoring on speech end. Toggle and percentage adjustable in TUI config panel.
- TUI header refresh — bolder branding, right-aligned status indicator, version display
- README — sharper opening hook, updated feature list, accurate project structure

### Changed
- Release workflow now reads version from `Cargo.toml` instead of auto-bumping from commit count. Releases happen on intentional version bumps.
- Versioning reset to `1.0.0` to mark the first stable public release.
- Config files are now written with `0600` permissions, since they may contain a plaintext `api_key`.
- README: documented the `{server}/v1/audio/transcriptions` endpoint behavior, the `ears test` command, the plaintext-key/0600 note, and that `EARS_*` env overrides do not reach keybind-launched `ears toggle`.

### Fixed
- TUI: `save_config()` no longer clobbers the user's real config. Unit tests construct a real `App` (reading `~/.config/ears`) and exercise toggle keys; a concurrent env-override test could make config loading fail, and the previous `.unwrap_or_default()` then wrote a default config over the user's real settings. Now a no-op under `cfg!(test)` and skips the save on load failure instead of writing defaults.
- Streaming: fixed UTF-8 panic in LocalAgreementPolicy when history window slides and committed text is not a prefix of new stable prefix (byte-based slicing replaced with char-based)
- Progressive typing: backspace now sends proper BackSpace key events (batched wtype or ydotool) instead of \x08 control characters, respecting configured typing mode
- Progressive typing: fixed index-out-of-bounds panic when committed text is shorter than typed text with auto-correction disabled
- Progressive typing: backspace count now uses char count instead of byte length (fixes multi-byte character handling)
- TUI event handler: terminal read/poll errors are now logged via tracing instead of silently masked as FocusGained events

### Added
- Bash mode: constrain dictation to valid shell syntax via grammar-guided decoding. Enable with `bash_mode = true` (optional `guided_grammar` override); routes requests to `/v1/chat/completions` with `structured_outputs.grammar` since the transcription endpoint does not support guided decoding. Built-in grammar in `grammars/bash.gbnf`. Toggle live in the TUI config panel with `g`. Best used with push-to-talk.
- `docs/ARCHITECTURE.md` — system design documentation covering state machine, audio pipeline, VAD, IPC protocol, and TUI architecture
- `LICENSE` — MIT license file (was declared in Cargo.toml but missing)
- `CHANGELOG.md` — this file
- Comprehensive test coverage for state machine transitions, config edge cases, audio device parsing, streaming UTF-8 handling, and progressive typing

## [1.1.121] - 2026-03-13

### Changed
- Technical debt cleanup: removed dead code, improved logging, deduplicated IPC socket helpers

## [1.1.119] - 2026-03-12

### Added
- `ears auto-enter` command with live IPC toggle for auto-enter setting

## [1.1.117] - 2026-03-11

### Fixed
- Text filters (lowercase, remove punctuation) now applied correctly in VAD mode

## [1.1.115] - 2026-03-10

### Fixed
- VAD audio cues volume and reliability improvements

## [1.1.113] - 2026-03-09

### Fixed
- TUI typing settings now persist to active profile config file

## [1.1.111] - 2026-03-08

### Added
- VAD audio feedback sounds (start/stop/error beeps)
- Fixed toggle/VAD mode conflicts

## [1.1.109] - 2026-03-07

### Added
- WebSocket audio input mode (`ears ws-listen`)
