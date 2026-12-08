# Dev mode (green and purple)

Say **"dev mode"** (or "developer mode", "bug report", "feature request"; in
command mode too) and what you say next is a letter to the ears repo, drawn
live in a window at the top right. The light at the bottom turns green with
purple mixed in.

| say | does |
|---|---|
| anything | added to the letter (live partials shown as you speak) |
| "new line" / "new paragraph" | a line break / a blank line |
| "scratch that" | drops the last sentence |
| "clear" | empties the letter, keeps listening |
| "send", "enter", "done", "finish", "file it" | files it as an issue (bug or enhancement), then nudges the ears agent |
| "cancel", "discard" | throws it away |
| "blue" (any colour word) | leaves dev mode; the draft is kept for next time |

After "send" the letter folds into a GitHub issue card, and if an ears agent
is home (`director list`, session `ears` first) the issue flies to it: lit up
and "reading" when it was idle, a spinner with the issue waiting in its inbox
while it is busy with its own work.

## Install

```bash
ln -sf "$PWD/contrib/dev-mode/ears-dev" ~/.local/bin/ears-dev   # window.qml is found next to it
```

ears turns dev mode on when `ears-dev` is on PATH (or `EARS_DEV_COMMAND` names
it). `EARS_DEV_DRY=1` files nothing (issue #9999) and sends nothing. The
contract with ears is in `src/dev.rs`.
