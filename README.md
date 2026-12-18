# ears

**Voice-to-text for your Linux desktop.** Press a hotkey, speak, and your words appear wherever the cursor is. Or leave VAD mode on and let it transcribe continuously, hands-free.

Backend-agnostic — works with local [whisper.cpp](https://github.com/ggerganov/whisper.cpp), [faster-whisper](https://github.com/SYSTRAN/faster-whisper), or any OpenAI-compatible ASR endpoint (Groq, OpenAI, your own server).

![ears TUI demo](demo.gif)

## Features

- **Interactive TUI** — Terminal UI with real-time status, VAD mode, live transcription, and configuration (default mode)
- **Push-to-talk** — bind `ears toggle` to a keyboard shortcut for quick dictation
- **VAD mode** — hands-free voice activity detection with auto-transcription (`ears vad`)
- **Streaming transcription** — real-time text output with LocalAgreement for stable progressive output
- **Volume ducking** — optionally lowers system volume while you're speaking
- **Bash mode** — constrain dictation to valid shell syntax via grammar-guided decoding (speak commands, get code)
- **Profiles** — switch between local whisper and cloud APIs (Groq, OpenAI, etc.) per-invocation
- **Text filters** — optional lowercase conversion and punctuation removal
- **Language detection** — auto-detects from keyboard layout (Hyprland + GNOME)
- **Smart text input** — uses `wtype` on Hyprland/Wayland, clipboard paste via `ydotool` elsewhere
- **PipeWire audio** — native support for the modern Linux audio stack
- **Post-transcribe hooks** — run custom scripts after each transcription
- **Audio feedback** — embedded cue sounds, customizable with custom sound override support
- **State management** — file-based locking and state with automatic crash recovery
- **No telemetry** — audio goes only to the server you configure

## Prerequisites

### Required

- Linux with PipeWire audio system
- A whisper.cpp or OpenAI-compatible ASR server running
- Text input tool: `wtype` (Hyprland/Wayland) or `ydotool` (other systems)

### Optional

- `notify-send` for desktop notifications
- `paplay` for audio feedback
- `fzf` for interactive device selection
- `wl-clipboard` (`wl-copy`) for clipboard-based text input on non-Hyprland systems

### Installing Dependencies

```bash
# Arch Linux (Hyprland/Omarchy)
sudo pacman -S pipewire wtype libnotify pulseaudio fzf

# Ubuntu/Debian
sudo apt install pipewire ydotool wl-clipboard libnotify-bin pulseaudio-utils fzf

# Fedora
sudo dnf install pipewire ydotool libnotify pulseaudio-utils fzf
```

### Setting up a Whisper Server

1. Clone and build whisper.cpp:
```bash
git clone https://github.com/ggerganov/whisper.cpp
cd whisper.cpp
make server            # CPU only
make server WHISPER_CUDA=1  # With NVIDIA GPU
```

2. Download a model:
```bash
bash ./models/download-ggml-model.sh base.en
```

3. Start the server:
```bash
./server -m models/ggml-base.en.bin -p 8178
```

## Installation

### One line

```bash
curl -fsSL https://ears.hei.tools/install | sh
```

It checks for what ears runs (`pw-record`, `wtype` on Wayland or `ydotool`,
`notify-send`, `paplay`, `pkill`), asks before installing the missing ones
with your package manager (pacman, apt, dnf, zypper, apk), then puts the
latest release's binary for your CPU (x86_64 or aarch64, glibc 2.35 or newer)
in `~/.local/bin`. Where there is no prebuilt binary (musl, other CPUs,
Termux, an older glibc) it builds with cargo instead. Options go after
`sh -s --`:

```bash
curl -fsSL https://ears.hei.tools/install \
  | sh -s -- --yes --service      # no questions; also enable the ears-vad user unit
```

`--no-deps`, `--from-source`, `--version vX.Y.Z` and `--prefix DIR` do what
they say; `--help` lists them. Without a terminal (CI, `ssh` without `-t`) it
only prints the package command, unless `--yes` is given.

### From GitHub Releases

Each release has `ears-linux-x86_64.tar.gz` and `ears-linux-aarch64.tar.gz`
(plus `.sha256`), so the latest one is always at the same URL:

```bash
mkdir -p ~/.local/bin
curl -fsSL https://github.com/heiervang-technologies/ears/releases/latest/download/ears-linux-$(uname -m).tar.gz \
  | tar -xz -C ~/.local/bin ears
export PATH="$HOME/.local/bin:$PATH"
```

### From Source

Building from source requires Rust 1.88 or newer.

```bash
git clone https://github.com/heiervang-technologies/ears
cd ears
cargo build --release
cargo install --path .
```

`./install.sh` in a checkout does the same dependency check, then builds and
installs that checkout.

### Extensions and a full example

- [`extensions/overlay`](extensions/overlay/README.md) is a light along the
  bottom edge of every screen that shows ears' mode and moves with your
  voice, with live subtitles above it. It needs Quickshell on a layer-shell
  Wayland compositor. `install.sh` offers it on Wayland, and `--overlay`
  installs it.
- [`examples/hei`](examples/hei/README.md) is the full voice-driven desktop
  setup ears is developed against. It includes the config, about 350
  command-mode actions, the steer router and its plugins, profiles, hooks
  and a cs.d file, with a map of how they connect.

## Configuration

Configuration is stored in `~/.config/ears/config.toml`:

```toml
server = "http://127.0.0.1:8178"
device = "alsa_input.usb-..."
# device_fallbacks = ["ears_aec_mic"]  # Optional: tried in order when `device` is absent
# language = "en"          # Optional (auto-detects from keyboard layout)
# api_key = "sk-..."       # Optional (for authenticated ASR services)
# model = "whisper-large-v3-turbo"  # Optional (for cloud APIs that require it)
# prompt = "vLLM, PyTorch" # Optional (context biasing: names, acronyms, jargon)
filter_silence_artifacts = true # Set false to retain exact phrases such as "Thank you"
speech_check_overlap_ms = 3000  # Send the no-speech check with the transcription for audio this short (0 = after it)

[text_filters]
lowercase = false
remove_punctuation = false

[vad]
# Increase this for longer mid-sentence pauses; decrease it for faster dispatch.
max_silence_duration_ms = 1200
```

VAD sensitivity: once a word has started, speech continues down to
`end_threshold` (default `speech_threshold - 0.15`), so soft syllables and
short dips do not throw away the start of an utterance or end it early.
`auto_gain = true` (the default) levels quiet speech before detection, so
speech from across the room is heard as well as speech up close. It never
turns speech down, recovers after a couple of seconds of silence, boosts by
at most +18 dB, and never raises the room noise above -30 dBFS. Only the
detector hears this gain; the audio sent for transcription is normalized as
a whole. Segments that were barely speech (`min_mean_probability`, default
0.4) are dropped before transcription; those just under it, and one-word
bursts too short for the detector to confirm, are transcribed and kept only
if the model's no-speech check (below) hears speech.

With hysteresis, `min_speech_duration_ms = 200` is safe and catches quick
one-word answers ("Stop", "No", "Sure") that 300 ms misses. Against noise,
ears relies on a no-speech check: when a result has at most three words and
the server is Qwen3-ASR on vLLM, ears asks the model once more without
forcing the language. Forced to a language, it writes "Okay." or "Oh." for
silence, a breath or a click; left to itself it answers `language None`, and
the result is dropped. Real short words still come back as words. The check
is part of the silence-artifact filter (`filter_silence_artifacts`). For segments up to
`speech_check_overlap_ms` (default 3000) long the check is sent together with the
transcription rather than after it, so a short command waits for one round trip
instead of two (see [docs/perf/asr-tail.md](docs/perf/asr-tail.md)). For a noisy room, see
[voice isolation](docs/VOICE_ISOLATION.md).

> **Server URL:** ears sends requests to `{server}/v1/audio/transcriptions`,
> appending `/v1/audio/transcriptions` for you. Set `server` to the host (and
> base path) **without** a trailing `/v1` — e.g. Groq is
> `https://api.groq.com/openai`, not `.../openai/v1`. A trailing `/v1` produces
> a doubled `/v1/v1/...` path that 404s; `ears test` warns about this.

> **Secrets:** `api_key` is stored in plaintext, so ears writes config files
> with `0600` permissions. The `EARS_API_KEY` (and other `EARS_*`) environment
> overrides only apply to interactive runs — a keybind-launched `ears toggle`
> inherits the graphical session environment, not your shell, so for
> push-to-talk the key must live in the config file.

### Profiles

Named profiles let you switch between ASR backends. Create `config.{name}.toml` alongside the default:

```bash
# ~/.config/ears/config.toml        ← default (e.g. local whisper)
# ~/.config/ears/config.groq.toml   ← Groq cloud API

ears -p groq          # Launch TUI with Groq profile
ears -p groq toggle   # Push-to-talk with Groq profile
```

You can also set the profile via environment variable:

```bash
export EARS_PROFILE=groq
ears toggle
```

Priority: `-p` flag > `EARS_PROFILE` env var > default `config.toml`.

### Set server URL

```bash
ears server http://localhost:8178   # Set
ears server                          # Show current
```

### Test the configuration

Validate the active profile before binding a key to it. `ears test` prints a
summary (server, endpoint, model, device, language, and whether an API key is
set — masked), then runs a health check against the server:

```bash
ears test                 # Summary + server health check
ears -p groq test         # Test a specific profile
ears test sample.wav      # Also run a sample transcription
```

It exits non-zero if the server is unreachable or transcription fails, so it
also works in scripts.

### Select microphone

```bash
ears list      # List available devices
ears select    # Interactive selection (fzf)
ears current   # Show current device
```

### Check microphone quality

```bash
ears mic-check                  # Measure the configured microphone
ears mic-check --device NAME    # ...or another one (names from ears list)
ears mic-check --no-transcribe  # Levels only, no server needed
ears mic-check --json           # Machine-readable report
```

It records 3 seconds of silence, then 6 seconds of you reading a sentence,
and reports the background level, speech level, signal-to-noise ratio,
clipping, and whether the audio is **narrow band**: a Bluetooth headset in
its call profile sends 8 kHz audio that PipeWire upsamples to 16 kHz, so it
looks normal until you check for content above 4.5 kHz (wide band speech
measures about -25 dB there, narrow band about -70). The sentence is then
transcribed and scored. Each problem comes with what to do about it:

```
Background    -62 dBFS    (under -45 is quiet)
Speech        -24 dBFS    (over -40 is loud enough)
Signal/noise  38 dB       (over 15 is good)
Peak          -3.1 dBFS   0.00% clipped
Above 4.5k    -71 dB      narrow band
Transcript    0% wrong    "The quick brown fox jumps over the lazy dog and six sheep follow."

Verdict: narrow band. The audio stops near 4 kHz: a Bluetooth headset in its call profile, ...
```

A loud background is only reported (`noisy`) when the speech is less than
15 dB above it. `mic-check` judges the raw microphone, without the VAD's
auto gain, as push to talk hears it.

While VAD runs, the same thresholds are applied to the live input: see
`mic_warning` under [VAD appears unresponsive](#vad-appears-unresponsive).

### Environment variables

Environment variables override config file values:

| Variable | Purpose |
|----------|---------|
| `EARS_SERVER` | Override whisper server URL |
| `EARS_DEVICE` | Override audio device |
| `EARS_LANGUAGE` | Override language code |
| `EARS_API_KEY` | Override API key |
| `EARS_MODEL` | Override model name |
| `EARS_PROFILE` | Set config profile |

## Usage

### TUI Mode (default)

```bash
ears
```

Launches an interactive terminal UI with status monitoring, VAD mode controls, configuration, and logs.

### Push-to-Talk (keyboard shortcut)

Bind `ears toggle` to a keyboard shortcut:

```ini
# Hyprland (~/.config/hypr/bindings.conf)
bind = SUPER SHIFT, V, exec, ears toggle

# i3/Sway
bindsym $mod+Shift+v exec ears toggle
```

Then: press shortcut → speak → press again → text is typed.

### Bash Mode (dictate shell commands)

Bash mode constrains the speech model's output to valid shell syntax, so spoken
commands land as code (`ls` → `ls`, not `LS`/`Alice`) instead of prose. You say
the command out loud; the grammar keeps it structurally valid bash. It is **not**
translation — say "git status", not "show me the git status".

Enable it per profile in `~/.config/ears/config.<name>.toml`:

```toml
bash_mode = true             # constrain output to the built-in bash grammar
auto_enter = false           # recommended: type the command but DON'T run it
# guided_grammar = "..."     # optional: override the built-in grammar (GBNF)
```

Then use push-to-talk or VAD. Each VAD segment is treated as one discrete
command and typed immediately, independently of progressive typing:

```bash
ears -p bash toggle    # speak a command, toggle again → it's typed (not run)
```

Notes:
- Requires a server with grammar-guided decoding. Bash mode routes requests to
  the OpenAI-compatible `/v1/chat/completions` endpoint with
  `structured_outputs.grammar` (e.g. vLLM); the plain transcription endpoint
  does not support it. Normal (non-bash) profiles are unaffected.
- A configured `model` is required in bash mode.
- The command allow-list lives in `grammars/bash.gbnf` — extend it as needed.
- Spoken symbols become shell: "ls dash la" → `ls -la`, "cd dot dot" → `cd ..`,
  "cargo build dash dash release" → `cargo build --release`, "pipe" → `|`,
  "slash" → `/`; a trailing sentence period is dropped. Quoted strings are left
  alone.

#### Bash at a shell prompt (VAD)

In VAD mode with `bash_terminal = true` (the default), every utterance that
starts while an Alacritty window at a shell prompt (bash, zsh, fish; in tmux,
the attached pane's program) is focused is decoded as bash, and everything
else stays plain dictation: an agent or editor running in the same terminal
gets prose. Ghost text works as usual: the live stream applies the grammar
when the server supports it (`ready.grammar`, ears-vllm-stream with grammar
support), else partials decode per tick through the chat endpoint. Voice
commands and wake phrases are not recognised inside a bash utterance; standby
never uses the grammar, so the wake phrase still works.

### Command mode (VAD)

Say "command" (or "yellow") on its own and VAD switches to command mode: the
ears light turns yellow and nothing is typed. Each utterance is heard two ways at once:
transcribed, and its raw audio embedded with embeddinggemma2 (a llama-server).
Words that are an action's name or one of its phrasings in
`~/.config/ears/actions.toml` fire it at once. Otherwise the audio and the
transcript's meaning each vote for the nearest action; one that agrees, or
either alone, fires, and two that disagree fire nothing. The words only count
if they arrive within 1.5 s; after that the embedding decides alone. The file
ships with keys (enter, escape, tab, arrows) and media controls and takes any
number of `keys`/`run` actions. Say "command" again to go back to dictation,
or "out" (or "idle", "white") to drop to idle mode (white).
An action with `exact = true` fires only on its exact words, never on how it
sounds or what it means: for things a misfire would quietly leave changed,
like the keyboard layout or notifications off.
An action with `rest = true` (and `run`) fires when the words start with one
of its phrasings and gets the words after it as one more argument: "call moon"
runs `ears-call-agent moon`, "call agent" runs it with "".

With subtitles on, the line shows what was heard: highlighted with the action
it fired ("send it" -> enter), or marked as no command with the nearest action,
so a command that does not exist is plain to see. `command-last.json` in the
runtime dir has the last hearing in full, with `timing`: when the ASR, the
audio embedding, the decision and the action were done, in ms after VAD
called the utterance ended (a voice command said while dictating is written
there too, `"mode": "dictation"`). The same is logged as `Command timing:`.
An action's exact words (or a known mishearing of them) fire it as soon as
the words are in, without waiting for the audio embedding; the embedding
still comes in afterwards for the record and to learn the voice.

With the live stream on, an utterance whose live transcript is exactly a
whole command (an action's phrasing here; "enter" or "ears off" while
dictating) ends after `[vad] exact_silence_ms` of silence (default 150)
instead of 400 or 700. Not if a longer phrase starts with it ("over" while
"over and out" is a phrase, "next" while "next window" is), nor for a phrase
that takes the words after it ("call ...").

`ears command on|off|toggle|status` switches it from scripts (a voice call
leaves command mode so your words reach the caller).

It learns your phrasing few-shot, without training:

```bash
ears teach              # list actions and their anchors
ears teach next-track   # the next command-mode utterance becomes an anchor
```

An action that fires clearly also keeps the recording that fired it; say
"wrong" to take the last one back. Similarities are z-scored per anchor kind
(text, voice) before the nearest-neighbour vote, because speech against
recordings of the same voice looks close whatever was said. An action fires
only on a clear winner (`floor`, `margin`); otherwise nothing happens. Design:
the wiki page "Embedding-Driven Voice Control".

**New commands by voice.** In command mode, say "new command" and a form
opens. Either say what the command is called and pick one of the numbered
guesses, or compose it like a macro ("press control t, then type hello"),
then say "save". The other phrases are "edit command NAME", "delete command
NAME" and "undo command change". The helper is
[`contrib/command-composer`](contrib/command-composer/README.md)
(`ears-compose` on PATH).

### Chant mode (VAD)

Say "chant" on its own and command mode turns on with chanting: say the
command again and again until it lands. "close close close", "open terminal
open terminal". While you chant, the last two seconds are heard every third
of a second, embedded and transcribed with the repeats folded to one ("open
terminal open terminal" -> "open terminal"). Each hearing fills the meter of
the action it points to; meters fade within seconds. The action fires the
moment its meter is full and well ahead of the next, mid-chant, and the rest
of that breath is ignored. With the ears LED, the leading meters show above
the subtitles, so you see it converge. A breath that fires nothing is a miss.
Chanting is part of command mode: leaving command mode (any way: "command",
a colour, standby) ends it. While command mode's text anchors are still
loading, a chant goes by its words alone, as command mode does, so its
hearings do not wait behind the load. A chant's breath never ends early at a
pause (`[vad] exact_silence_ms`). With the cs journal on, a breath that fires
is journaled with its other readings (`alts`), evidence for `ears cs mine`.

The escape hatch, in chant and command mode alike: "agent ..." (or "send to
agent ...") hands what follows to an agent, and "agent" alone hands over the
last miss. It runs the `agent` program of `actions.toml` (default
`ears-chant-agent`, which sends it to the `os-agent` director agent, starting
it if needed) with what you meant as one argument. Say "chant" again for plain
command mode, "command" to leave.

`ears chant-file clip.wav` replays a recording as a chant against the
configured servers and prints the meters, for tuning.

### Mode names and colour words (VAD)

Each mode has a name and the colour the ears light shows for it; say either
on its own to switch to that mode, from any mode including idle, mute and
command mode:

| name | say | colour | what happens |
|---|---|---|---|
| idle mode | white, idle, idle mode, passive, standby | white | listening and captioned, nothing typed; mode words, the wake phrase and run commands act |
| write mode | write mode, typing, typing mode, type mode, blue, cyan | blue | dictation: typed where the cursor is |
| ipa mode | orange, ipa mode, "config ipa", "set language ipa" | orange | dictation typed as IPA (below) |
| command mode | command, command mode, yellow | yellow | command mode |
| stick mode | green | green | the talking stick (typing off, `haios-voice-route stick`); green is also an agent calling |
| mute mode | red, mute mode, mute ears, ears mute | red | nothing typed, captioned, published or logged; only the wake phrase and colour words act |
| vision mode | vision, vision mode, look, pink, magenta | pink | vision mode (when enabled) |
| decision mode | (an agent asks: `ears decide`) | purple | a decision (reply mode) is open |

A mode name or colour word said alone is therefore never typed: to type the
single word "typing", say it inside a sentence. Plain "write" is not a
switch (it sounds like "right", the arrow key): say "write mode" or "typing".
"mute" alone is not a switch either (configs have it for the sound). "Stick
mode" is left to the run command a config may give it. `ears colour` takes
the names too (`ears colour write`, `ears colour idle`, `ears colour mute`,
`ears colour stick`), and `ears mute [on|off]` is red or blue.

The wake phrase ("ears on") brings idle and mute back to write mode; "ears
off" goes to idle, except from mute, which it keeps. Mute still sends each
utterance to the ASR server to find the wake phrase, but nothing of it is
kept.

After `idle_after_s` seconds without speech (`[vad]`, default 120, 0 never)
every mode fades to idle (white), except mute and an open decision.

### Language switching and IPA mode (VAD)

The dictation language can be chosen by voice, hands-free, and by
`ears language`:

```bash
ears language           # show it
ears language norsk     # a code or a name: en, english, no, norsk, ...
ears language auto      # follow the keyboard layout again
ears language ipa       # IPA mode (orange) in the running VAD
```

| where | say |
|---|---|
| write or IPA mode (blue, orange) | "Set language: English." (any utterance starting with "set language"; never typed) |
| command mode (yellow) | "config english", "set language english", or the name alone: "english", "norwegian" |

Names are matched without case or punctuation; built-in names are in
`src/language.rs`, and a language server's `names` adds more. The choice is
kept in `$XDG_STATE_HOME/ears/language` (`EARS_LANGUAGE_STATE` overrides), so
every ears process and restart sees it; it wins over the keyboard layout,
which wins over `language`. Running VAD picks up a choice made with `ears
language` at the next utterance. A language with an entry in
`language_servers` uses that server; any other is sent to the default
server as its language hint (Qwen3-ASR does `en` and `no` itself).

A server whose output is not words sets `raw_text = true`: its text is typed
as it comes, past `auto_correction`, `filter_silence_artifacts`,
`text_filters` and the shell-prompt and command rewriting. Such a language
is a mode, not a language to dictate in. IPA mode (orange) types with
`language_servers.ipa`, e.g. [zipa-stream](zipa-stream/README.md):

```toml
[language_servers.ipa]
server = "http://localhost:30193/"
raw_text = true
# names = ["phonemes"]   # more ways to say it
```

"Orange", "IPA mode", "config ipa" and "set language ipa" switch to it (the
word language stays); "blue" or "set language english" go back to write
mode. In IPA mode the control channel stays on words: VAD sends each
utterance to the default server and the IPA one at the same time. Mode
words, colour words, commands ("over", "scratch that") and "set language"
are matched on the words; only when the words are not a command is the IPA
typed. A command at the end of a sentence ("... over") does not apply in IPA
mode: the whole utterance is typed. The words also gate speech: when the
word server hears nothing, nothing is typed. The live ghost preview (and
`live_decoding = "continuous"` streaming) comes from the IPA server,
unfiltered. `sleep_on_language` does not apply in IPA mode (IPA is for any
language), and a shell prompt's bash grammar gives way to it.

### Subtitles (VAD)

```bash
ears subtitles on       # or off; no argument says which
```

What VAD hears is written to `$XDG_RUNTIME_DIR/ears/subtitle.json` as it is
heard (partials, then the final), and the ears light (`haios-ears-led`, hai-os)
draws it just above its line: small, translucent, in the mode's colour, a
recognised command radiant. Config `subtitles = true` turns them on at start,
and `subtitle_modes` picks the modes that are captioned (default all of
`"standby"`, `"dictation"`, `"command"`, `"decide"`; the names `"passive"`,
`"write"`, `"decision"` and `"reply"` are accepted too); a small "CC" at the end of
the line shows while the current mode is captioned. Standby captions finals
only.

### Decisions (VAD, decision mode: purple)

An agent can ask a question with a few discrete options out loud:

```bash
ears decide "Merge the pull request?" "Merge now" "Wait for review" "Close it" \
    [--other] [--timeout 30] [--index]
```

The ears light turns purple and the question and numbered options float above
it. Read one out, say its number ("two", "the second one"), enough of its
start, or "cancel". While a decision is open every utterance answers it, in
any mode but mute, and nothing is typed. It is heard by its words and, when they are
unclear or ASR is down, by embeddinggemma2 (the audio against each option's
text). `--other` leaves room for an answer of your own: anything of two words
or more that is not an option is returned as said. `--timeout` makes it a
quick time event (a bar drains meanwhile); config `decide_timeouts = false`
ignores timeouts, so every decision waits. The choice is printed; exit 0
chosen, 1 cancelled, 2 timed out, 3 VAD not running.

### VAD Mode (headless)

```bash
ears vad          # Start VAD (or stop if already running)
ears vad start    # start; never stops a running VAD (for scripts)
ears vad stop     # stop; never starts one
ears vad status   # exit 0 while VAD runs
```

Continuously listens and auto-transcribes when speech is detected. Toggle on/off by running the command again; scripts should use `start`/`stop`, since a toggle fired while VAD restarts (or by a second caller) turns it off. When the microphone capture is lost (a WirePlumber restart, a replugged device), VAD starts again by itself with a short backoff.

#### Supervised by systemd

Started from a keybind or a status bar, nothing restarts VAD when it dies.
`contrib/systemd/ears-vad.service` runs it as a user service in the graphical
session and restarts it after a crash:

```bash
install -Dm644 contrib/systemd/ears-vad.service ~/.config/systemd/user/ears-vad.service
systemctl --user daemon-reload
systemctl --user enable --now ears-vad.service   # now, and at every login
journalctl --user -u ears-vad.service            # what it printed
```

The unit expects the binary at `~/.cargo/bin/ears` (edit `ExecStart=`
otherwise) and a session manager that starts `graphical-session.target` with
`WAYLAND_DISPLAY` in the systemd user environment, as uwsm does on Omarchy.

The unit and a VAD started by hand do not fight, because there is still one
VAD per session (`vad.pid`, `vad.lock`, `vad-health.lock`):

- The unit runs `ears vad start`, which never stops a running VAD. If one
  already runs, it exits 0 and the unit ends inactive; that VAD keeps running
  unsupervised until it is stopped and the unit started.
- `ears vad stop`, or the bare `ears vad` / `ears ghost` toggle, stops the
  unit's VAD like any other: it exits 0, and systemd restarts only failures
  (`Restart=on-failure`), so it stays off. The next bare toggle starts a VAD
  outside the unit, so point keybinds and bars at the unit instead (below).
- A crash, a failed start or a kill is restarted after 2 s, backing off to
  30 s; 8 failures in 5 minutes end it as failed (`systemctl --user
  reset-failed ears-vad.service`). While a restart is pending,
  `ears vad stop` finds nothing to stop: `systemctl --user stop
  ears-vad.service` cancels it.
- A lost microphone is still handled by ears itself (it restarts in place,
  same process). If that gives up after repeated failures, ears exits with
  an error, and the unit starts it again under the same limits.

For a waybar module, start through the unit instead of exec'ing the binary:

```jsonc
"on-click": "if ears vad status >/dev/null; then ears vad stop; systemctl --user stop ears-vad.service; else systemctl --user start ears-vad.service; fi",
```

`ears vad stop` plays the closing cue and also stops a VAD started by hand;
`systemctl stop` cancels a pending restart. `ears health` (see
[VAD appears unresponsive](#vad-appears-unresponsive)) gives a bar or a
watchdog more than on/off.

### Ghost Completion (inline preview)

`ears ghost` listens hands-free like `ears vad`, but nothing is typed while
you speak. The transcript so far appears as inline *ghost text* at the cursor
of the focused app and is committed when you stop talking. It uses the
Wayland input-method preedit, delivered through a small fcitx5 addon, so it
works in any app with input-method support (terminals, browsers, GTK, Qt).

```bash
fcitx5-addon/install.sh   # build + install the earsghost addon (needs fcitx5 headers)
ears ghost                # hands-free (VAD) listening with ghost completion
ears toggle --ghost       # push-to-talk: ghost text while recording, commit on the second press
```

Hyprland binding example:

```
bindd = , F14, Ears ghost completion, exec, ears toggle --ghost
```

Notes:
- Apps draw preedit themselves. Most underline it; alacritty needs a small
  patch adding `[colors.preedit] foreground/underline` to render grey,
  non-underlined ghost text.
- If the addon is not reachable, final text is typed as usual.
- Before showing or committing, ears checks that the input method's app
  matches Hyprland's active window class. If they differ or either is unknown
  (e.g. a field that never enabled the input method), the ghost is cleared and
  the text is typed instead. This is an app-level check, not window identity:
  two windows of the same app (say two Hover windows) are indistinguishable.
- If fcitx5 stops answering mid-commit, ears cannot tell whether the text
  arrived, so it does not retype it (no duplicates, no Enter) and pauses typing.
- `ears typing off` also silences ghost output.
- `ears ghost` and `ears vad` share the toggle: either one stops the other.
- Auto-Enter is not sent in VAD ghost mode; push-to-talk keeps `auto_enter`.

To make ghost text the default for VAD, so that the TUI's VAD mode and plain
`ears vad` use it too, set it under `[vad]`:

```toml
[vad]
ghost = true
```

In the TUI, `Shift+G` toggles it from any panel, saves it to the config, and
switches over a running VAD session immediately. The ghost and frozen colours
come from `[ghost]` (below) in every mode.

#### Ghost text style

The input method passes text and formatting hints; each app draws the ghost. Set
the style once and ears writes it into the apps that support it:

```toml
[ghost]
color = "yellow"   # #rrggbb, #rgb, or grey | blue-grey | orange | yellow | green-yellow
underline = false
frozen_color = "#ffffff"   # the settled start, fixed during live decoding
```

```
ears ghost-style                  # show the style and where it is applied
ears ghost-style green-yellow     # set a preset (or "#c8d44a", or "default")
ears ghost-style --underline
ears ghost-style --frozen "#ffffff"  # colour the settled part (or "default")
```

With continuous live decoding, the start of the ghost settles while the last
few words are still open to correction. ears marks the settled part as the
input method's highlighted range (the fcitx5 addon must be current:
`fcitx5-addon/install.sh`), and `frozen_color` colours it, so you can see
what is fixed during live decoding while you speak. It remains uncommitted
preedit; with `final_correction = true`, a separate final transcription can
still replace it.

In the TUI's Configuration panel, `o` cycles the ghost colour presets and `O`
the frozen ones; `Shift+G` toggles ghost text in VAD mode. Supported apps:
- **Alacritty** with the preedit-colors patch: `[colors.preedit]`
  (`foreground`, `highlight_foreground`) in `alacritty.toml`. Alacritty
  reloads it immediately. With `wrap = true` (which `ears ghost-style`
  sets), a ghost too long for its tmux pane row wraps over the pane's rows
  below instead of opening the fcitx popup.
- **Hover**: the `hover.ime.ghost_preedit_color` and
  `hover.ime.ghost_frozen_color` prefs in each profile's `user.js`, which
  apply from the next Hover start.

Chromium, Firefox and GTK4 apps (Walker) keep their own preedit style. The
style is also re-applied whenever `ears ghost` or `ears toggle --ghost` starts.

#### Continuous live decoding (Qwen3-ASR on vLLM)

By default the ghost re-transcribes the whole recording every 300 ms, so each
update costs more than the last. With a Qwen3-ASR server, ears can decode
continuously instead:

```toml
live_decoding = "continuous"   # default: "repeat"
final_correction = false       # commit the live result instead of re-transcribing
# live_rollback_words = 3      # words left open to revision; lower freezes sooner
# live_min_step_ms = 150       # streaming: least new audio between decodes (max 5000)
```

The audio is sent as 8 s encoder windows (Qwen3-ASR's encoder never attends
across them), so vLLM's encoder and prefix caches reuse every finished window.
The text already settled is forced as the start of the answer, so the model
only decodes the new words; the last three stay open to revision. On a 33 s
clip, updates stayed at about 75 ms (versus climbing to 760 ms) and the final
text matched a full transcription. The server needs
`--trust-request-chat-template`; otherwise ears falls back to `repeat`.
Recordings longer than the server's context (about 90 s) are decoded in segments: after 60 s the current segment is finished at the next pause (at 80 s at the latest) and a new one starts there, so long dictation keeps its live preview.
With `final_correction = true` (the default) the committed text still comes
from a full transcription. With `false`, VAD ghost mode commits the ears
stream's `final` directly: no second decode, and the text that lands is
the ghost you watched (short results of three words or fewer still get the
full transcription and its no-speech check).

Words freeze (turn the frozen colour) once `live_rollback_words` newer words
follow them, so a name the model mishears is fixed in the live preview only
if it is spelled right in time. List names, acronyms and jargon you dictate
in `prompt` (for example `prompt = "Heiervang, vLLM, Hyprland"`): it is sent
as context with every live update and the final transcription.

When the server runs the `ears_stream` vLLM plugin, ears streams instead of
re-sending the audio on every tick: one WebSocket to `/v1/ears/stream` (the
server URL with `ws://`/`wss://`, same API key), over which only new audio
goes out and the growing transcript comes back as soon as each decode is done
(protocol: [docs/STREAM_PROTOCOL.md](docs/STREAM_PROTOCOL.md)). Push-to-talk
sends the recording every 50 ms; VAD mode streams one utterance per speech
segment, starting with the pre-speech buffer and cancelling it when the
segment is dropped. Nothing to configure: without the plugin (404, no answer
within 2 s, or a model it cannot serve) ears decodes per tick as above, and if
the connection drops mid-utterance that utterance is finished per tick from
the text already settled. The committed text comes from the same final path
either way, so nothing is ever committed twice.

The Qwen continuous path also tracks the exact frozen text prefix. Updated
ghost addons highlight the frozen prefix and underline both parts for inline
preedit; the app decides how those hints are rendered. The stream plugin supplies
model-tokenizer spans for inspection with `stream_wav.py --tokens`.
Use `ears ghost-watch` for the live split in any app, or `--json` for other visualizers.
Frozen means fixed during live decoding; full final correction can replace
it. See [token freeze tracking](docs/TOKEN_FREEZE.md) for the guarantees,
visualization, and protocol fields.

### Spoken commands (VAD)

In VAD mode a whole utterance can be a command instead of text:

```toml
[commands]
enabled = true
enter = ["over"]          # "Enter." or "Over." on its own presses Enter (adds to the built-in "enter")
new_line = ["new line"]   # Shift+Enter: a new line without sending
sign_off = ["over and out"]  # Enter, then standby
undo = ["scratch that"]   # delete the last dictated utterance
back = ["back"]           # "Back 3." / "Back three." deletes the last 3 words (1-10)
backtrack = ["backtrack", "back track"]  # delete the last dictated sentence
standby = ["ears vad", "ears v a d"]     # switch between typing and standby (below)
wake = ["ears on"]                        # resume typing from standby
sleep = ["fuck off clanker"]              # stand by (as well as the built-in "ears off")
literal = ["literal"]     # "Literal enter." types "enter." instead
accept_ms = 200           # how long the accepted command shows (0: off)
steer = ["voice-cmd", "handle"]  # offered every other utterance first (below)
steer_timeout_ms = 800    # slower steering loses, and the words are typed
text_fields_only = true   # type only when a text field has focus (below)
type_anyway = ["steam"]   # window classes that always get typing
sleep_on_language = ["sv"]  # stand by on hearing Swedish (below)

# Phrase lists add to the built-in phrases; they never remove one.

[commands.keys]           # any phrase to any key combination
background = "ctrl+b"     # "Background." on its own presses Ctrl+B
"go back" = "alt+left"
"clear all" = "ctrl+u*40" # a sequence: combos in turn, *N repeats
```

A key value may be a sequence of combinations, separated by spaces or commas,
each with an optional `*N` count, pressed in one go. In readline and Claude
Code a ctrl+u at the start of a line also eats the line break above, so
`ctrl+u*40` clears a whole multi-line input. `keys` in `actions.toml` take the
same form.

**Steering and text fields.** With `steer` set, every utterance that is not
one of the commands above is first given to that program, as its last
argument. If it exits 0 it acted on the words (clicked a button, switched
workspace), and nothing is typed. With `text_fields_only`, ears types only
when the ears fcitx5 addon reports a focused text field; speech anywhere
else is either steering or dropped, with the discard cue. Apps that never
tell the input method about their fields can be listed in `type_anyway`.
If the addon can't be asked, ears types as before.

**Background speech.** Speech in a language you never dictate in is most
likely a TV, a video or someone else's call. With `sleep_on_language`, an
utterance in one of those languages is not typed and puts VAD in standby,
with the standby cue; a wake phrase brings it back. Only Swedish (`"sv"`)
is recognized so far, from words and letters Norwegian, Danish and English
don't use; it takes two of them, so a stray word in a sentence doesn't.

"Scratch that." deletes the last utterance ears typed, with Backspace;
say it again to delete the one before (up to 20). It only works in the
window the text went into (Hyprland tells windows apart), and Enter or a
key command ends what can be scratched, since the text was sent. With
nothing to scratch, the discard cue plays.

**Corrections** fix the words just typed, said on their own right after
them (`corrections = true` in `[commands]`, the default). One grammar:
what to do, then optionally how much.

| say | "fore grounder" becomes |
|---|---|
| "no spaces", "in one word" | foregrounder |
| "with dashes", "kebab case" | fore-grounder |
| "with underscores", "snake case" | fore_grounder |
| "camel case" / "pascal case" | foreGrounder / ForeGrounder |
| "capitalize that" / "title case" | Fore grounder / Fore Grounder |
| "all caps" / "lowercase that" | FORE GROUNDER / fore grounder |
| "no punctuation" | the last utterance without `. , ! ? ; :` |
| "change that to ..." / "make that ..." | the last utterance replaced |

How much: by default the last thing said. For the joins a single word is
joined to the word before it, so words said one at a time work ("fore",
"grounder", "no spaces"), and a sentence longer than three words joins its
last two. "That" means the last utterance whole, and a count reaches back
that many words: "snake case three", "no spaces last four". Verbs that are
ordinary words ("capitalize", "join", "lowercase") need their object
("capitalize that"), so the word alone is still typed.

Key names: `ctrl`, `shift`, `alt`, `super`, `a`-`z`, `0`-`9`, `f1`-`f12`,
`enter`, `tab`, `esc`, `space`, `backspace`, `delete`, the arrows (`up`,
`down`, `left`, `right`), `home`, `end`, `pageup` and `pagedown`, joined
with `+`. A phrase with a combination ears does not understand stays
ordinary dictation.

A command counts only when it is the entire utterance, said on its own
between pauses. "It's over now" is ordinary text. Case and punctuation are
ignored. With ghost text on, a command word turns the accept colour (the
ghost's `frozen_color`) as soon as the live decoder hears it alone, and stays
that colour for `accept_ms` before its key is pressed. If you keep talking it
turns back into ordinary ghost text. The ghost is cleared rather than
committed, the "done" cue plays, and the IPC socket gets a `VoiceCommand` event instead of a
`SegmentCompleted`, so a command is never forwarded to an agent as text.
Commands are off in bash mode and when typing is off (except run commands,
below).

Pick words you would never say alone as content. Rare real words work best:
in tests on Qwen3-ASR, "Transmit", "Execute", "Over" and "Enter" were always
recognized, while "Send" once came back as "Send it" and an invented word
("Kazam") always came back as a real one ("Chasm"). Avoid "yes", "okay" and
"go": they are real answers to agents, and "Okay." is also what the model
writes for silence.

#### Run commands

A phrase can also start a program. Three are built in, for the
[friend](https://github.com/heiervang-technologies/friend) desktop companion:

| Name | Phrases | Runs |
|------|---------|------|
| `friend-wake` | "hey friend", "hi friend", "okay friend", "ok friend" | `friend wake` |
| `friend-name` | "friend", only while friend is on screen | `friend wake --take` |
| `friend-dismiss` | "bye friend", "goodbye friend", "bye bye friend" | `friend dismiss` |

`friend-wake` and `friend-name` are prefix commands: "Hey friend, how are
you?" runs `friend wake --say "how are you?"`. The phrase has to lead the
utterance; "My friend said hey friend" is ordinary text. `friend-name` is
heard only while friend's window runs (its pid file,
`$XDG_RUNTIME_DIR/haios-mascot.pid`, names a live process), so with friend
on screen an utterance starting with "friend" goes to friend, not into the
focused window. Add your own, or change or
remove the built-ins:

```toml
[commands.run]
enabled = true                    # all run commands (default: true)

[commands.run.music]
phrases = ["play music"]          # matched like any command
command = ["playerctl", "play"]   # program and arguments, no shell
prefix = false                    # true: "play music <rest>" also runs, rest appended
rest_flag = ""                    # with prefix: put before the rest, e.g. "--say"
while_running = ""                # pid file: heard only while that process lives
resume = false                    # true: also leave standby, like a wake phrase

[commands.run.friend-wake]
phrases = ["yo friend"]           # overrides only the fields you set

[commands.run.friend-dismiss]
enabled = false                   # removes a built-in
```

Run commands have their own switch and work even with `[commands]
enabled = false`, in every VAD mode: with typing on the phrase turns the
accept colour and is never typed; with typing off (talking-stick routing,
`ears typing off`, an input claim) nothing is typed and a claimant's
`Partial`s leave it out; in standby they are heard too, and standby stays
on. Each time the socket gets a `VoiceCommand` with the entry's name
(`friend-wake`) and what was heard, never a `SegmentCompleted`. The program
starts detached, in its own session with no stdin or output, and ears never
waits for it; one that cannot be started is logged and skipped. "Literal hey
friend" types the words, and a key command with the same phrase wins. Run
commands are off in bash mode.

#### Standby (idle mode, white)

Saying a `standby` phrase on its own ("Ears VAD.") puts VAD in standby: it
keeps listening but types nothing, runs no other command (run commands
excepted), plays no cues,
ducks nothing and publishes nothing on the socket. The same phrase resumes
typing. "Ears on." and "Ears off." switch one way only; said in the mode
they ask for, they just repeat its tone. Utterances heard in standby are transcribed by your server only to
find the phrase; they are not logged. `ears prompt` shows `○ vad` meanwhile.
The keybind (`ears vad`) still turns VAD fully off.

Deciding what is the wake phrase sits behind the `WakeDetector` trait in
`src/wake.rs`: the default matches transcripts, and a small wake word model can
replace it and decide from the audio alone, so standby would not transcribe
at all.

### Input claim (for editor plugins)

An app can take the words instead of having them typed: it connects to the
command socket (`$XDG_RUNTIME_DIR/ears-cmd.sock`) and sends `claim`. While any
claim is held, headless VAD types nothing and draws no ghost text. The
claimant gets everything on the event socket (`ears.sock`) instead:
- `Partial` events with the utterance heard so far, for its own preview;
- `SegmentCompleted` with the final text;
- `VoiceCommand` for spoken commands, which are published but not pressed.

`release`, or closing the connection, gives the claim back, so a client that
crashes cannot leave typing off. Unlike `ears typing off`, a claim is not
persisted and plays no cue. A Neovim plugin, for example, can hold the claim
only while it has focus, so dictation into Neovim goes through the plugin
and every other window is typed into as usual.

### Focus target (dictate where the mouse points)

Typed text and ghost text go to the window with keyboard focus. With
Hyprland's `input:follow_mouse = 3` keyboard focus stays put while the mouse
points elsewhere; to dictate into the window under the pointer instead:

```toml
focus_target = "mouse"     # keyboard (default) | mouse
restore_focus = true       # give focus back after the utterance (default)
```

or at runtime, persisted across restarts and overriding the config:

```bash
ears focus-target mouse    # keyboard | mouse | toggle | status
```

The command socket takes the same as `focus-target-keyboard`,
`focus-target-mouse`, `focus-target-toggle` and `focus-target-status`; the
switch lives in `$XDG_STATE_HOME/ears/focus-target` (`EARS_FOCUS_TARGET_STATE`
overrides the path) and takes effect at the next utterance.

When speech starts (VAD, the TUI's VAD, or push-to-talk `ears toggle`),
before any ghost text is drawn, ears focuses the topmost window under the
pointer on a shown workspace: fullscreen over pinned over floating over
tiled, the most recently focused on top. After the text is delivered (or
the utterance came to nothing) it focuses the previous window again, but
only if the borrowed window still has focus. The pointer does not move:
when `cursor:no_warps` is off, the same `hyprctl --batch` request that
focuses puts the cursor back where it was. Nothing happens when no window
is under the pointer, in standby, command or vision mode, while a client
holds the input claim, or with typing off (so `ears ws-listen`, which never
types, never moves focus). With `input:follow_mouse = 1` focus is not given
back, since Hyprland would return it to the window under the pointer at
once. Hyprland only: elsewhere `mouse` logs a warning and behaves as
`keyboard`.

### All Commands

```
ears                   Launch interactive TUI (default)
ears -p groq           Launch TUI with named profile
ears toggle, t         Toggle recording/transcription
ears vad, v            Toggle VAD mode
ears list, l           List audio devices
ears select, s         Select device interactively
ears current, c        Show current device
ears server [URL]      Show or set whisper server URL
ears mic-check         Measure microphone quality (see above)
ears health            Is VAD working: process, snapshot, mic, server (exit 0-4)
ears focus-target      Dictate into the keyboard focus or under the mouse
ears colour COLOUR     Switch the VAD mode (white blue orange yellow green red pink)
ears mute [on|off]     Mute (red), or back to write mode
ears language [CODE]   Show or choose the dictation language
ears prompt            Prompt marker while recording / VAD (see below)
ears help              Show help
```

### Shell prompt (starship)

`ears prompt` prints a short marker while ears is recording (`● rec`),
transcribing (`◌ …`) or in VAD mode (`◉ vad`, or `○ vad` in standby), and
nothing while idle. It only
reads the state directory and checks that the recorder or VAD process is still
alive, so a crash never leaves a stale marker. It takes about 2 ms, and doesn't
load config or write to the debug log, so it is safe to run on every prompt.

[`examples/starship.toml`](examples/starship.toml) adds one coloured segment per
state to a [starship](https://starship.rs) prompt. Put `${custom.ears_rec}`,
`${custom.ears_vad}` and `${custom.ears_busy}` in your `format`, and copy the
three `[custom.ears_*]` tables. Change the text with `--recording`,
`--transcribing`, `--vad` and `--standby`. The marker updates whenever the prompt is
redrawn, not while you sit at it.

## How It Works

### State Machine

States: `Idle` → `Recording` → `Transcribing` → `Idle`, plus `VadActive` for VAD mode.

State is persisted to `$XDG_RUNTIME_DIR/ears/state` and reconciled on startup.

### Transcription Flow

1. Stops `pw-record` process (SIGTERM)
2. Waits 300ms for file flush
3. Validates WAV file (RIFF header check)
4. Detects language from keyboard layout (if not configured)
5. POSTs audio to `/v1/audio/transcriptions` endpoint
6. Filters silence artifacts ("Thank you.", etc.)
7. Applies text filters (lowercase, punctuation removal)
8. Types text via `wtype` or clipboard paste
9. Runs post-transcribe hook if configured
10. Cleans up temporary files

### Post-Transcribe Hook

Place an executable script at `~/.config/ears/hooks/post-transcribe`. It receives:
- `$1` - Path to a copy of the audio file
- `$2` - The transcribed text

The hook runs asynchronously and may outlive the Ears command. Its private audio
copy is removed when the hook exits, including failure. A hook that delegates
work to another background process must copy the audio before returning.

## Custom Sounds

Place custom WAV files in `~/.local/share/ears-sounds/`:
- `start.wav` - Recording started
- `done.wav` - Transcription complete
- `bell.wav` - Error occurred
- `vad_discard.wav` - VAD heard speech but typed nothing (two low blips).
  The TUI log says why: not speech-like enough, no words heard, filtered
  out, or transcription failed. A candidate that never got the second VAD
  note was not confirmed and stays silent. An empty WAV mutes this cue.

Falls back to embedded sounds if not found. Embedded sounds are cached by content
in `$XDG_CACHE_HOME/ears/sounds` (normally `~/.cache/ears/sounds`), so restarting
Ears reuses the same files. Corrupted entries are repaired automatically.

## Troubleshooting

### "Whisper server not running!"
- Check server: `curl http://localhost:8178/health` (local) or `curl -H "Authorization: Bearer $KEY" https://api.groq.com/openai/v1/models` (cloud)
- Check config: `ears server`

### "No active recording"
- Recording may have timed out (2 minute limit)
- Check state: `cat $XDG_RUNTIME_DIR/ears/state`
- Check logs: `cat $XDG_RUNTIME_DIR/ears/debug.log`

### VAD appears unresponsive

`ears health` reads the health snapshot described below and says what it
means:

```
$ ears health
ears vad: running with warnings (speech too quiet)
  process   pid 1191716, alive
  snapshot  fresh, updated 182 ms ago
  stage     listening for 192 ms
  device    alsa_input.usb-R__DE_R__DE_NT1_5th_Gen_8A8F2746-00.mono-fallback
  backlog   12 ms
  gain      8.0x
  mic       speech too quiet (noise -63 dBFS, speech -57 dBFS); try `ears mic-check`
  asr       ok via stream
  dropped   1 segment(s)
```

| Exit | Meaning |
|---|---|
| 0 | healthy |
| 1 | not running: never started, stopped, or the process that wrote the snapshot is gone (its pid is dead or belongs to another process) |
| 2 | stale or stuck: the process is alive but has not updated the snapshot for 5 s, or the snapshot reports no audio arriving, a stalled stage, an audio backlog, paused typing or an unreachable server |
| 3 | running with warnings: `mic_warning`, any other `*_warning` field, or a degraded server connection |
| 4 | the snapshot cannot be read |

`ears health --json` prints the same verdict (`status`, `exit_code`,
`summary`, `running`, `fresh`, `age_ms`, `stage_for_ms`, `problem`,
`warnings`) with the snapshot as published under `snapshot`. It reads only
the snapshot and `/proc`: no config, no log line, nothing sent to VAD.

Desktop VAD publishes `$XDG_RUNTIME_DIR/ears/vad-health.json` once per second.
It identifies the desktop session, microphone, last audio/VAD progress, speech
probability, rejected-candidate count, audio backlog, and current processing
stage. It contains no audio or transcript text. A separate supervisor reports
missing audio or slow processing in `debug.log`, even if the processing task
is blocked. These are diagnostic warnings, not automatic restarts.

The snapshot also tracks the raw input level: `noise_dbfs` between
utterances (a floor that rises over about a minute, so a burst of sound is
not taken as the room), `speech_dbfs` while speaking, and `clipped_samples`.
They are judged by the `ears mic-check` rules, and `mic_warning` is set to:

| `mic_warning` | When |
|---|---|
| `mic silent` | digital silence and no speech heard |
| `mic clipping` | more than 0.1% of samples at full scale |
| `speech too quiet` | speech below -40 dBFS as the detector hears it, after `auto_gain` (up to 8x) |
| `noisy background` | speech less than 15 dB above a background louder than -45 dBFS |
| `low signal to noise` | speech less than 15 dB above a quieter background: too far from the microphone |

A loud background alone is no warning: what matters is how far the speech
stands above it, and a gain raises both alike. `debug.log` records each
change. Run `ears mic-check` for the full picture.

Each time capture starts, `device` is checked against PipeWire. If it is not
there, capture uses the first of `device_fallbacks` that is, or else
PipeWire's default source, and says so: `debug.log` gets a warning naming
both, `device_missing` is true, `device_opened` names the source in use
(`device_configured` the one asked for), and `mic_warning` is
`configured mic missing` until a capture start finds the device again.

`asr` says whether the transcription server can be reached, so a desktop
indicator can tell "the mic is fine but the server is gone" apart from a
deaf microphone:

```json
"asr": {"state": "ok", "path": "stream", "last_ok_ms": 44969948, "last_error": null}
```

- `state`: `ok` (the live stream is up, or the server answers and no stream
  is in use), `degraded` (the live stream is down or missing but plain HTTP
  requests work), `down` (the last contact failed and none succeeded since),
  `unknown` (no contact yet).
- `path`: how the server was last reached, `stream` or `http`; null while
  down or unknown.
- `last_ok_ms`: last successful contact; `last_error`: why the last contact
  failed, cleared by the next success.

Transcriptions, stream connects and, while the live stream is not up, a
`GET /health` probe every 10 s (2 s timeout) feed it, so it stays current
while nobody speaks. `debug.log` records `transcription server unreachable`
when it goes down.

All `*_ms` times in the snapshot, `updated_monotonic_ms` included, are
CLOCK_MONOTONIC milliseconds: the same clock as Python's `time.monotonic()`,
so `time.monotonic() * 1000 - updated_monotonic_ms` is the snapshot's age.

For detailed periodic measurements, start Ears with:

```bash
RUST_LOG=info,ears::health=debug ears vad
```

`ears vad` is a toggle: stop an existing VAD session before starting this way.
The health snapshot is always available; debug logging is selected at startup.
By default `debug.log` holds INFO and above (ONNX Runtime: warnings only);
`RUST_LOG=debug` brings back the per-invocation and repeated lines. Levels are
listed under Logging in [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).
Only one desktop VAD health owner may run per state directory. Starting another
returns `desktop VAD health owner already active`; stop the existing desktop
session first. The operating system releases this ownership lock after a crash.
The updated HAIos ears bridge uses this snapshot to prevent Friend from showing
healthy listening for a stalled or unrelated Ears process. Existing audio cues
and existing IPC events keep their meanings.

If typing or Enter delivery fails, Ears pauses further keyboard input while
continuing to transcribe. Check the target for partial text, then stop and
restart VAD to resume typing. Friend reports this pause through the health
snapshot. Clipboard paste leaves the transcript on the clipboard. Ears does not
restore an older value, which could overwrite something copied during paste.
If copying the transcript fails, Ears aborts before sending Ctrl+V.

A stopped snapshot is intentionally retained. If rolling back to an older Ears
binary that does not publish health, stop VAD and remove only
`$XDG_RUNTIME_DIR/ears/vad-health.json` before starting the older version; the
bridge then uses its legacy process/state check.

### Text isn't being typed
- Hyprland: ensure `wtype` is installed
- Other: ensure `ydotoold` is running (`pgrep ydotoold`)
- Test manually: `wtype "test"` or `ydotool type "test"`

### Wrong microphone
```bash
ears list       # See all devices
ears select     # Pick the right one
ears current    # Verify
```

## Development

### Project Structure

```
ears/
├── src/
│   ├── main.rs              # Entry point, command dispatch
│   ├── lib.rs               # Library exports
│   ├── cli.rs               # CLI argument parsing (clap)
│   ├── config.rs            # Configuration management
│   ├── state.rs             # Recording state machine
│   ├── lock.rs              # File locking (single instance)
│   ├── process.rs           # Child process management
│   ├── audio.rs             # Audio device discovery
│   ├── whisper.rs           # Whisper HTTP client
│   ├── desktop.rs           # Notifications, feedback, text input, keyboard detection
│   ├── ducker.rs            # System volume ducking during speech
│   ├── text_filters.rs      # Text transformation filters
│   ├── streaming.rs         # Streaming transcription + LocalAgreement
│   ├── streaming_engine.rs  # Streaming engine coordinator
│   ├── vad.rs               # Voice activity detection (Silero)
│   ├── continuous_capture.rs# Continuous audio capture
│   ├── progressive_typing.rs# Progressive text output
│   ├── ipc.rs               # Unix domain socket IPC server
│   ├── ws_input.rs          # WebSocket audio input mode
│   └── tui/
│       ├── mod.rs           # TUI module exports
│       ├── app.rs           # TUI application state
│       ├── ui.rs            # TUI rendering
│       └── event.rs         # TUI event handling
├── sounds/                  # Embedded cue sounds
├── docs/                    # Architecture and design docs
├── tests/                   # Integration and snapshot tests
├── install.sh               # Installation script
├── Cargo.toml               # Rust package manifest
└── README.md                # This file
```

### Build & Test

```bash
cargo build                    # Debug build
cargo build --release          # Release build
cargo test                     # Run all tests
cargo clippy                   # Lint
cargo fmt                      # Format
RUST_LOG=debug cargo run       # Run with debug logging
```

Release maintainers should follow [docs/RELEASING.md](docs/RELEASING.md). The
package version in `Cargo.toml` is the canonical version.

## Security

- Audio is sent to the configured whisper server only (defaults to localhost)
- API keys are stored in `config.toml` (ensure appropriate file permissions)
- Temporary audio files in `$XDG_RUNTIME_DIR` (cleared on logout)
- No audio is saved permanently
- No telemetry

## License

MIT

## Credits

Built with:
- [whisper.cpp](https://github.com/ggerganov/whisper.cpp) - Fast whisper inference
- [PipeWire](https://pipewire.org/) - Modern Linux audio
- [ratatui](https://github.com/ratatui-org/ratatui) - TUI framework
- [wtype](https://github.com/atx/wtype) / [ydotool](https://github.com/ReimuNotMoe/ydotool) - Text input automation

The profile-level `filter_silence_artifacts` setting controls known whole-transcript
hallucination heuristics in HTTP transcription, including grammar-constrained
requests. It defaults to `true` for compatibility. Set it to `false` if legitimate
short utterances such as “Thank you” are being discarded. This is separate from
`[text_filters]` transformations and alphabet filtering. Continuous forced-prefix
and vLLM streaming decoding do not use this HTTP heuristic. Restart an active
listener after changing the setting.
