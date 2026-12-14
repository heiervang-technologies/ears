# Command composer: new commands by voice

In command mode, say **"new command"**. A form opens and you say the
command into being. ears is in its buffer mode (the dev letter's, in
`src/dev.rs`), and goes back to command mode with the actions read again
once the command is saved.

There are two ways to make one:

- **Say what it is called, and let it guess.** "new command, screenshot"
  lists numbered guesses taken from your Hyprland bindings, your actions,
  your apps and spoken keys. With an `infer` command set, an AI guess is
  added too, tagged **AI GUESS**. Say "one" or "yes" to take a guess,
  then "save".
- **Compose it, like a macro.** "press control t, then type hello, then
  press enter", then "greet tab" (the words that fire it), then "save".

| say | does |
|---|---|
| `one`, `use two`, `yes` | take a guess (`yes` takes the first) |
| `press control shift t`, `press control a then backspace`, `press enter three times` | key steps |
| `type hello world` | text, typed |
| `open spotify`, `focus discord`, `run btop`, `wait one second` | other steps |
| `when I say …`, `also …`, `or …` | another phrase that fires it |
| `remove phrase …` | drop a phrase |
| `call it …`, `rename it to …` | its name |
| `remove step two`, `remove the last step`, `clear the steps` | take steps out |
| `scratch that` | undo the last change in the form |
| `guess`, `figure it out` | guess again (and ask the AI, if one is set) |
| `try it` | run the steps now, without saving |
| `save`, `done` | write it to `actions.toml` |
| `cancel` | nothing is written |

Other phrases in command mode:

| say | does |
|---|---|
| `edit command NAME`, `rename command NAME` | the same form, filled in from that action |
| `delete command NAME` | then `yes` |
| `undo command change` | puts `actions.toml` back as it was before the last change |

What gets written:

- If every step is a key, it becomes `keys = "ctrl+t enter"`.
- A single `open`, `focus` or `run` step becomes that `run`.
- Anything else becomes `run = ["ears-macro", "keys=ctrl+t", "type=hello", …]`.
- New commands go above the generated Hyprland block, marked
  `# made by voice (ears-compose), DATE`.
- An edit to a generated (Hyprland) action is written after that block as an
  override, because the later action of a name wins. Generated actions
  cannot be deleted; change the binding instead.
- Every write first keeps a copy of `actions.toml` in
  `~/.local/state/ears/compose/backups/` (the last 30). After writing, the
  result is checked with TOML and `ears teach`; if either fails, the copy is
  put back.

## AI guesses (optional)

`~/.config/ears/compose.toml`:

```toml
# Any command that reads the prompt on stdin and prints JSON. Examples:
infer = ["codex", "exec", "--skip-git-repo-check", "--ephemeral", "-s", "read-only", "-"]
# infer = ["claude", "-p", "--model", "haiku"]
```

The AI is asked only when no local guess is close (score under 0.8), or when
you say "guess". Its answer is checked before it is shown:

- only known step kinds and key names are accepted;
- `run` steps with `rm`, `sudo`, `kill`, `curl` and the like are refused;
- it never saves on its own: you pick the guess and say "save".

## Install

```
mkdir -p ~/.local/share/ears/command-composer
cp contrib/command-composer/{ears-compose,ears-macro,window.qml} ~/.local/share/ears/command-composer/
ln -sf ~/.local/share/ears/command-composer/ears-compose ~/.local/bin/ears-compose
ln -sf ~/.local/share/ears/command-composer/ears-macro ~/.local/bin/ears-macro
systemctl --user restart ears-vad   # ears finds ears-compose on PATH at start
```

`EARS_COMPOSE_COMMAND` points ears at another composer. `EARS_COMPOSE_DRY=1`
gives a dry run: no window, no `ears teach` check, no AI. The window needs
Quickshell (`qs`) and the HAIos `overlay/ui` Theme. LED: `mode.json` reads
`{"mode": "dev", "sub": "compose"}` while the form is open.
