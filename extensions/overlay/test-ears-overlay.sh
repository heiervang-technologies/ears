#!/usr/bin/env bash
# Tests for ears-overlay's feed, against stand-ins only: no ears, Quickshell,
# PipeWire or say needed, and nothing on this machine is read or touched
# (a live call, a live say, the running overlay). Run from anywhere:
#   extensions/overlay/test-ears-overlay.sh
set -uo pipefail

OVERLAY="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/ears-overlay"
FAILED=0
ok()  { echo "ok   $1"; }
bad() { echo "FAIL $1"; FAILED=$((FAILED + 1)); }
is()  { if [[ "$1" == "$2" ]]; then ok "$3"; else bad "$3 — got '$1', want '$2'"; fi; }

command -v python3 >/dev/null || { echo "COULD NOT CHECK: no python3"; exit 2; }

tmp=$(mktemp -d); trap 'rm -rf "$tmp"' EXIT
# Hermetic: every input the feed reads points into $tmp. A live holocall call
# ($XDG_RUNTIME_DIR/haios-call.json) once turned the route to "call" here.
unset EARS_OVERLAY_VOICE EARS_OVERLAY_VOICE_LAG HAIOS_EARS_VOICE_LAG EARS_OVERLAY_RECORDER \
  EARS_OVERLAY_VOICE_RECORDER EARS_TYPING_STATE
export HOME="$tmp/home" XDG_RUNTIME_DIR="$tmp/xdg" XDG_CACHE_HOME="$tmp/cache" \
  XDG_STATE_HOME="$tmp/state" EARS_OVERLAY_RUN="$tmp/run" EARS_OVERLAY_PROC="$tmp/proc" \
  EARS_OVERLAY_CONFIG="$tmp/config.toml" EARS_OVERLAY_BOOT_ID="$tmp/boot_id" \
  HAIOS_CALL_FILE="$tmp/no-call.json" \
  EARS_OVERLAY_TALKING="$tmp/talking" EARS_OVERLAY_SAY_LOG="$tmp/say.jsonl"
mkdir -p "$HOME" "$XDG_RUNTIME_DIR" "$EARS_OVERLAY_RUN" "$EARS_OVERLAY_PROC" "$EARS_OVERLAY_TALKING" \
  "$tmp/bin"

# Call a function of ears-overlay itself (it has no .py suffix).
ov() {
  python3 -c '
import importlib.machinery as m, importlib.util as u, sys
loader = m.SourceFileLoader("ears_overlay", sys.argv[1])
mod = u.module_from_spec(u.spec_from_loader("ears_overlay", loader))
loader.exec_module(mod)
print(eval(sys.argv[2], vars(mod)))' "$OVERLAY" "$1"
}
now() { date +%s; }
flag() { printf '{"started": %s, "pid": %s}' "$2" "$3" >"$EARS_OVERLAY_TALKING/$1.json"; }
sleep 0 & dead=$!; wait "$dead"  # a pid that has just ended

# The base feed still works, and is not on anyone's call.
once=$("$OVERLAY" feed --once)
is "$(python3 -c 'import json,sys; d=json.loads(sys.argv[1]); print(d["state"], d["route"])' "$once")" \
  "off cursor" "feed --once: VAD off, the cursor route (no live call leaks in)"

# Who speaks: only a live talking flag (young, pid alive); the newest wins.
who() { ov '(speaker() or {}).get("who", "-")'; }
is "$(who)" - "no talking flag: nobody speaks"
flag zap "$(now)" "$dead"
is "$(who)" - "a flag whose pid is dead: nobody speaks"
flag zap "$(( $(now) - 300 ))" $$
is "$(who)" - "a flag older than the contract allows: nobody speaks"
echo '{not json' >"$EARS_OVERLAY_TALKING/zap.json"
is "$(who)" - "a torn flag: nobody speaks"
flag zap "$(now)" $$
flag rex "$(( $(now) - 5 ))" $$
: >"$EARS_OVERLAY_TALKING/zap.json.tmp.1"
is "$(who)" zap "live flags: the newest speaker"
flag rex "$(( $(now) + 1 ))" $$
is "$(who)" rex "a newer flag: the newer speaker"
rm "$EARS_OVERLAY_TALKING/rex.json"

# What is said: the newest log line, not one from before this speaker began.
printf '{"text": "old news", "persona": "zap", "time": %s}\n' "$(( $(now) - 60 ))" >"$EARS_OVERLAY_SAY_LOG"
is "$(ov 'speaker()["text"]')" "" "a line from a previous say is not shown"
echo '{"text": "hello there", "persona": "zap"}' >>"$EARS_OVERLAY_SAY_LOG"
is "$(ov 'speaker()["text"]')" "hello there" "the line being said"

is "$(ov 'voice_tone("zap") == voice_tone("zap") != voice_tone("rex")')" True "a steady colour per agent"
is "$(ov 'all(not (h < 35/360 or h > 325/360) for h in [__import__("colorsys").rgb_to_hls(*(int(voice_tone(n)[i:i+2], 16)/255 for i in (1,3,5)))[0] for n in ["zap","rex","osiris","a","hei","big-dog","x"*40]])')" \
  True "agent colours stay out of the fault reds"

# The feed: opted in, it carries the speaker, the line, and the level of a
# stand-in monitor (full scale). The stand-in leaves a mark when opened.
monitor='touch "$EARS_OVERLAY_TALKING/../monitor.opened"; python3 -c "import sys,time
while True: sys.stdout.buffer.write(b\"\\xff\\x7f\" * 800); sys.stdout.flush(); time.sleep(0.05)"'
voice_feed() {
  rm -f "$tmp/monitor.opened"
  EARS_OVERLAY_VOICE_LAG=0 EARS_OVERLAY_VOICE_RECORDER="$monitor" \
    timeout "${2:-2}" "$OVERLAY" feed 2>/dev/null >"$tmp/feed.out" &
  local pid=$!
  [[ -n "${1:-}" ]] && { sleep 1; eval "$1"; }
  wait "$pid"
  grep '"voice"' "$tmp/feed.out"
}
lines=$(EARS_OVERLAY_VOICE=1 voice_feed)
grep -q '"who": "zap".*"text": "hello there"' <<<"$lines" && ok "opted in: who speaks and what" \
  || bad "no speaker line in the feed: $(head -c 300 <<<"$lines")"
grep -q '"level": 1.0' <<<"$lines" && ok "opted in: the top edge follows the monitor level" \
  || bad "no voice level from the monitor"
python3 -c 'import json,sys
for l in open(sys.argv[1]): json.loads(l)' "$tmp/feed.out" 2>/dev/null \
  && ok "every feed line is whole JSON (two threads, no interleaving)" || bad "a torn feed line"

lines=$(EARS_OVERLAY_VOICE=1 voice_feed 'echo "{\"text\": \"and then this\"}" >>"$EARS_OVERLAY_SAY_LOG"' 2.5)
grep -q '"text": "and then this"' <<<"$lines" && ok "a line logged after the flag went up is shown" \
  || bad "the line logged at playback start never reached the feed"

lines=$(EARS_OVERLAY_VOICE=0 voice_feed)
grep -q '"who": "zap"' <<<"$lines" && bad "the top edge lit without the opt-in" \
  || ok "not opted in: the top edge stays dark"
[[ -e "$tmp/monitor.opened" ]] && bad "the monitor was opened without the opt-in" \
  || ok "not opted in: the monitor is never opened"

rm "$EARS_OVERLAY_TALKING/zap.json"
lines=$(EARS_OVERLAY_VOICE=1 voice_feed)
grep -q '"who": "[^"]' <<<"$lines" && bad "the top edge lit with nobody speaking" \
  || ok "nobody speaks: the top edge stays dark"
[[ -e "$tmp/monitor.opened" ]] && bad "the monitor was opened with nobody speaking" \
  || ok "nobody speaks: the monitor is never opened"
flag zap "$(now)" $$

# The opt-in files, checked live; the HAIos prototype's file still counts.
is "$(ov "voice_opted_in()")" False "no opt-in file: off"
mkdir -p "$HOME/.config/hai-os" "$HOME/.config/ears"
: >"$HOME/.config/hai-os/ears-led-voice"
is "$(ov "voice_opted_in()")" True "~/.config/hai-os/ears-led-voice still opts in"
rm "$HOME/.config/hai-os/ears-led-voice"
lines=$(voice_feed ': >"$HOME/.config/ears/overlay-voice"' 2.5)
grep -q '"who": "zap"' <<<"$lines" && ok "opting in takes effect without a restart" \
  || bad "the opt-in file was not picked up live"

# The alternative to subwoof: while it runs the top edge stays dark; voice
# on stops it, voice off starts it again (unless no-subwoof).
cat >"$tmp/bin/subwoof" <<EOF
#!/bin/sh
echo "\$@" >>"$tmp/subwoof.log"
EOF
chmod +x "$tmp/bin/subwoof"
sleep 30 & sw=$!
echo "$sw" >"$XDG_RUNTIME_DIR/subwoof.pid"
lines=$(EARS_OVERLAY_VOICE=1 voice_feed)
grep -q '"who": "zap"' <<<"$lines" && bad "the top edge lit while subwoof runs" \
  || ok "subwoof running: the top edge stays dark"
rm -f "$HOME/.config/ears/overlay-voice"
PATH="$tmp/bin:$PATH" "$OVERLAY" voice on >/dev/null
[[ -f "$HOME/.config/ears/overlay-voice" ]] && ok "voice on: opted in" || bad "voice on did not opt in"
is "$(cat "$tmp/subwoof.log" 2>/dev/null)" stop "voice on stops a running subwoof"
kill "$sw" 2>/dev/null; wait "$sw" 2>/dev/null
: >"$tmp/subwoof.log"; : >"$HOME/.config/hai-os/ears-led-voice"
PATH="$tmp/bin:$PATH" "$OVERLAY" voice off >/dev/null
[[ ! -f "$HOME/.config/ears/overlay-voice" && ! -f "$HOME/.config/hai-os/ears-led-voice" ]] \
  && ok "voice off: opted out, the HAIos alias too" || bad "voice off left an opt-in file"
for _ in 1 2 3 4 5 6 7 8 9 10; do [[ -s "$tmp/subwoof.log" ]] && break; sleep 0.1; done
is "$(cat "$tmp/subwoof.log")" start "voice off starts subwoof again"
: >"$tmp/subwoof.log"; : >"$HOME/.config/hai-os/no-subwoof"
PATH="$tmp/bin:$PATH" "$OVERLAY" voice off >/dev/null; sleep 0.3
is "$(cat "$tmp/subwoof.log")" "" "voice off leaves subwoof off with no-subwoof"
is "$(PATH="$tmp/nobin:/usr/bin:/bin" "$OVERLAY" voice sideways 2>/dev/null; echo $?)" 2 "voice takes on or off"

# The feed ends with the scene that started it, even idle (qs leaves its
# Process children running when it is stopped).
sh -c '"$1" feed >/dev/null 2>&1 & echo $! >"$2"; exec sleep 30' sh "$OVERLAY" "$tmp/feed.pid" & parent=$!
sleep 1; kill "$parent"; wait "$parent" 2>/dev/null
for _ in 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20; do
  kill -0 "$(cat "$tmp/feed.pid")" 2>/dev/null || break; sleep 0.1; done
kill -0 "$(cat "$tmp/feed.pid")" 2>/dev/null && { bad "an orphaned feed lingers"; kill "$(cat "$tmp/feed.pid")"; } \
  || ok "the feed ends when its scene does"

# The scene: under the bar, click-through, one wave function for both edges.
grep -q 'namespace: "ears-voice"' "$OVERLAY" && grep -q 'ExclusionMode.Normal' "$OVERLAY" \
  && ok "the top edge sits under the bar, not over it" || bad "the top edge would cover the bar"
[[ $(grep -c 'root.wave(' "$OVERLAY") -eq 2 ]] && ok "both edges draw the one wave()" \
  || bad "the edges do not share wave()"

# Voice.run survives an unexpected error: it logs it and runs again, instead of
# the thread dying while the mic loop carries on (ears#302 review).
got="$(python3 - "$OVERLAY" 2>"$tmp/voice-err.log" <<'PYT'
import importlib.machinery as m, importlib.util as u, sys
loader = m.SourceFileLoader("ears_overlay", sys.argv[1])
mod = u.module_from_spec(u.spec_from_loader("ears_overlay", loader)); loader.exec_module(mod)
mod.VOICE_RETRY_S = 0.01
mod.os.kill = lambda *a: None  # don't end this test process
calls = []
def flaky(self):
    calls.append(1)
    if len(calls) == 1:
        raise RuntimeError("boom")
v = mod.Voice(); mod.Voice._run = flaky; v.run()
print(len(calls))
PYT
)"
is "$got" "2" "an unexpected voice-feed error is retried, not fatal"
grep -q "voice feed error; retrying" "$tmp/voice-err.log" && grep -q "RuntimeError: boom" "$tmp/voice-err.log" \
  && ok "and the error is logged with its traceback" || bad "the voice-feed error was not logged"

[[ $FAILED -eq 0 ]] && echo "all ok" || { echo "$FAILED failed"; exit 1; }
