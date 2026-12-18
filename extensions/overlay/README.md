# ears overlay: the light and subtitles

A thin line along the bottom edge of every screen shows what ears is doing,
and moves like liquid with your voice while it listens. Above it, while
`ears subtitles on`, ears' live transcript is drawn: settled words bright, the
ones still forming fainter, a recognised command radiant.

| colour | means |
|---|---|
| dim grey | VAD is off, nothing is recorded |
| cyan | write mode: what you say is typed where the cursor is |
| orange | IPA mode: what you say is typed as IPA phones |
| pale blue | listening, typing off, nothing takes the words |
| white | idle: listening and captioned, nothing typed; mode words and the wake phrase act |
| red, steady | mute: nothing is heard but the wake phrase and colour words |
| yellow | command mode: speech goes to actions, nothing is typed |
| dim yellow, pulsing | command mode while its embeddings load: only exact action names fire yet |
| purple | `ears decide` has a question open (it floats above the line) |
| pink | vision mode (`ears look`) |
| red, breathing | a fault: the mic delivers nothing, or the ASR server is down |
| normal colour, reddish rim | a warning: the configured mic is missing and ears captures from a fallback one, the ASR is slow or degraded, or the mic is silent |

Green (the talking stick, or an answered agent call) and the
push-to-talk colour come from HAIos tools. Without them those states
never show.

## The top edge: the machine's voice (opt-in)

Your voice rises from the floor, the machine's comes down from the ceiling.
While an agent speaks through agent-tools' `say`, a liquid wave in that
agent's colour hangs from the top of every screen, under the bar, and swells
with what the speakers play. Who speaks and the line itself hang just below
it. Nothing is drawn, and nothing is opened, while nobody speaks.

```bash
ears-overlay voice on     # or: touch ~/.config/ears/overlay-voice
ears-overlay voice off
ears-overlay voice        # which is on
```

It is checked live: no restart. `~/.config/hai-os/ears-led-voice`, the
switch of the HAIos prototype (hai-os#726), is accepted too. On HAIos it is
the alternative to subwoof: `voice on` stops subwoof, `voice off` starts it
again (unless `~/.config/hai-os/no-subwoof`), and while subwoof runs the top
edge stays dark, so agent speech is never shown twice.

- **Who speaks:** say's talking flag,
  `~/.local/share/agent-tools/talking/<agent>.json` = `{"started", "pid"}`,
  live only while it is under 120 s old and its pid lives. The newest speaker
  wins. The line comes from say's log, `/tmp/live-subs-say.jsonl`.
- **The wave:** the default sink's monitor (`pw-record` with
  `stream.capture.sink = true`), opened only while a flag is live, so music
  or a video never moves it, and never a microphone. The monitor runs ahead
  of Bluetooth speakers; `EARS_OVERLAY_VOICE_LAG` (seconds, default 0.25;
  `HAIOS_EARS_VOICE_LAG` is accepted too) keeps the wave in step.
- **The colour:** steady per agent (a hash of its name), never the reds that
  mean a fault.

Without agent-tools' `say` there is never a flag, and the top edge stays dark.

## Requirements

- [Quickshell](https://quickshell.org) (`qs`). On Arch it's `pacman -S quickshell`.
- A Wayland compositor with the layer-shell protocol: Hyprland, sway, niri,
  river, KDE Plasma. GNOME doesn't have it.
- Python 3.9 or newer (stdlib only) and `pw-record` for the level meter.

## Install

```bash
curl -fsSL https://ears.hei.tools/install | sh -s -- --overlay
```

Or by hand from a checkout:

```bash
install -m755 extensions/overlay/ears-overlay ~/.local/bin/
install -Dm644 extensions/overlay/ears-overlay.service ~/.config/systemd/user/ears-overlay.service
systemctl --user daemon-reload && systemctl --user enable --now ears-overlay.service
```

Without systemd: `ears-overlay start` (detached) and `ears-overlay stop`.
`ears-overlay run` (the unit's command) takes over from a detached scene,
so the two never draw two lights.
`ears-overlay check` says whether it would start and why.
`touch ~/.config/ears/no-overlay` opts out.

## How it works

`ears-overlay` writes one Quickshell scene (embedded in the script) to
`~/.cache/ears/overlay/shell.qml` and runs it. The scene starts
`ears-overlay feed`, which emits one JSON line per change. The scene never
reads ears' files itself.

The feed reads only what ears publishes in `$XDG_RUNTIME_DIR/ears/`:

| file | for |
|---|---|
| `vad.pid` | VAD counts as running only while this pid lives |
| `vad.standby`, `vad.command`, `vad.vision`, `vad.chant` | the mode |
| `vad.command.loading` | command mode's embeddings are still loading |
| `vad-health.json` | faults and warnings, used only while it belongs to the live VAD in this boot |
| `subtitle.json`, `subtitles.on` | the subtitle line, and the modes it shows in (`subtitle_modes`) |
| `decision.json`, `decision-last.json` | an open `ears decide` question, and what each answer matched |
| `vision.json`, `chant.json` | vision mode and chant meters |

The level comes from its own `pw-record` on the device ears actually opened
(`device_opened` in the health report), and only while VAD runs, so the
overlay never opens a microphone that ears has closed. Mode changes also go
to `$XDG_RUNTIME_DIR/ears/led.json` for other consumers, such as a
desktop shader that follows the ears colour.

The top edge's feed runs on its own thread beside the mic loop and sends
`{"voice": …}` lines; every feed line goes through one lock, so lines never
interleave.

Tests and debugging can redirect inputs with environment variables:
`EARS_OVERLAY_RUN`, `EARS_OVERLAY_PROC`, `EARS_OVERLAY_CONFIG`,
`EARS_OVERLAY_BOOT_ID` and `EARS_OVERLAY_RECORDER` (a stand-in recorder
command); for the top edge `EARS_OVERLAY_TALKING`, `EARS_OVERLAY_SAY_LOG`,
`EARS_OVERLAY_VOICE_RECORDER` (a stand-in monitor) and `EARS_OVERLAY_VOICE`
(`1` or `0` overrides the opt-in).

`extensions/overlay/test-ears-overlay.sh` runs the feed against such stand-ins
(no ears, Quickshell or PipeWire needed).
