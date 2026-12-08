# Desktop front end (Hyprland)

The helpers ears' command mode and key bindings call on a Hyprland desktop.
Generic: none of them holds a host, a path or a device of one machine.
`examples/hei/config/ears/actions.toml` calls most of them.

| file | what | needs |
|---|---|---|
| `bin/ears-motion` | scroll, autoscroll, pan, zoom, focus a monitor or window by where it sits | hyprctl, jq, ydotool |
| `bin/ears-window` | move a floating window (nudge) or a tiled one (swap); resize; group, explode a group | hyprctl, jq |
| `bin/ears-focus` | "focus middle screen", "focus leftmost", else a name (agent, app, title) | ears-motion, voice-nav (examples/hei/bin) |
| `bin/ears-open` | "open wiremix": any desktop entry, or a terminal app on PATH (only real TUIs) | gtk-launch; Omarchy's launchers for terminal apps |
| `bin/ears-tmux` | press a tmux prefix binding in the focused window's tmux | tmux |
| `bin/ears-pause-music` | pause every MPRIS player and mpv | playerctl |
| `bin/ears-hypr-actions` | write every Hyprland binding into actions.toml as a command-mode action | hyprctl |
| `bin/ears-call-agent` | "call moon": ring an agent by name | HAIos: director, talking-stick |
| `bin/ears-chant-agent` | command mode's escape hatch: hand an unmatched intent to an agent | HAIos: director |
| `bin/ears-waybar-indicator` | waybar custom module | waybar |
| `hypr/ears-binds.conf` | Esc tap = standby / dictation, hold = VAD on / off | keyd (or any two keys) |
| `pipewire/ears-echo-cancel.conf` + `systemd/ears-echo-cancel.service` | `ears_aec_mic`, an echo-cancelled mic: ears stops hearing the speakers (agents' `say`, video). Worth it on any laptop | PipeWire's echo-cancel module (webrtc) |

## Install

```bash
install -m755 contrib/desktop/bin/* ~/.local/bin/
install -Dm644 contrib/desktop/hypr/ears-binds.conf ~/.config/hypr/ears-binds.conf
echo 'source = ~/.config/hypr/ears-binds.conf' >> ~/.config/hypr/hyprland.conf

# echo cancellation: set target.object to your mic first
install -Dm644 contrib/desktop/pipewire/ears-echo-cancel.conf ~/.config/pipewire/ears-echo-cancel.conf
install -Dm644 contrib/desktop/systemd/ears-echo-cancel.service ~/.config/systemd/user/ears-echo-cancel.service
systemctl --user daemon-reload && systemctl --user enable --now ears-echo-cancel
# then in ~/.config/ears/config.toml: device = "ears_aec_mic"
```

`EARS_USER_NAME` names you in the prompt `ears-chant-agent` hands an agent.

Not here, on purpose: tools for one machine (rented GPUs, Discord and Fay
integrations, memory watchdogs), and `ears-voronoi`, which is still an
experiment with its own detector and shader.
