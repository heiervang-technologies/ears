# RFC 0005: foregrounder, one visual layer for every way of communicating

Status: draft for review, 2026-11-30. Amends RFC 0004 (ears-desktop),
section "The light on both platforms". Design only; no code lands with this
RFC.

## Summary

**foregrounder** is the on-screen layer that shows who is communicating
with the computer, how, and what: your voice rising from the bottom edge,
an agent's voice hanging from the top, subtitles, decision cards. The name
says both things it does: it lies in the foreground, and it grounds you.

Speech is the first modality, not the only one. Gestures, sign language and
drawing are expected to follow. So foregrounder does not belong to ears:

- foregrounder is its **own package in the friend family** (friend is the
  connector between people and machines; HAIos ships both in the flagship
  version).
- **ears is a provider**: it publishes `ears feed` (RFC 0004) and never
  depends on foregrounder at run time.
- The ears installer **selects** foregrounder where the desktop can host it,
  and a fallback light where it cannot.

## Why now

The light already exists twice:

| copy | repo | entry point |
|---|---|---|
| `haios-ears-led` | hai-os, `overlay/bin/` | HAIos session autostart |
| `ears-overlay` | ears, `extensions/overlay/` | ears installer, user unit |

Changes are ported between them by hand (ears #300 ported hai-os#753), each
has its own copy of the scene and of the colour palette, and nothing stops
both from running at once (on 2026-11-29 two lights were seen stacked on
centurion; the cause was not pinned down). The voice top
edge (ears #302) was built in one and is already missing from the other.
Adding modalities on top of this would multiply the copies.

## Goals and non-goals

Goals, in the words they were asked for:

1. **No duplicate foregrounders**: one codebase, one running instance per
   session.
2. **No interconnection issues**: data flows one way, from providers to
   foregrounder. Nothing calls back.
3. **No redundant code or information**: every fact (a palette, a feed
   format, a scene) has one owner.

Non-goals:

- Designing for gestures, sign language or drawing now. The feed format is
  built from the two providers that exist (ears, agent speech through
  `say`) and grows when a third one is real.
- Changing ears core. The #209 guardrails and RFC 0004's debt guardrails
  hold: removing foregrounder changes nothing in ears.

## Roles

| part | owns | does not |
|---|---|---|
| **provider** (ears, `say`, later others) | what is happening: mode, health, level, the words | colours, layout, drawing |
| **foregrounder** | how it looks: palette, scene, animation, layout per screen | reading mics, guessing state from runtime files |
| **renderer** | drawing one feed on one platform | any logic of its own |
| **installer** (ears, friend, hai-os setup) | choosing a renderer | shipping a copy of one |

Today's feed sends `tone` (a colour) with every line. Under this RFC the
provider sends the state and the fault, and foregrounder maps them to
colours. The palette then lives in one place.

## The feed contract

One document in foregrounder's repo, versioned, with a schema the providers
test against. Providers do not keep their own copy of it.

- A provider is a **command that writes JSON lines to stdout**: `ears feed`,
  and for agent speech a small reader of `say`'s talking flag (today's
  `speaker()` in ears #302).
- Every line names its **source** and **modality** (`speech`, later
  `gesture`, `sign`, `drawing`), then the content: state, level, text, who.
- A provider **registers** by installing a descriptor,
  `~/.local/share/foregrounder/providers/<name>.toml`, holding the command
  to run. Uninstalling the provider removes it. foregrounder runs every
  registered provider and reads its output. No sockets to connect, no
  daemon in the middle, nothing written back.
- When the HAIos state bus carries the same facts (RFC-HANDS-FREE H2, the
  speaking record), the `say` provider becomes a reader of the bus. The
  bus is a source for a provider, not a second path into foregrounder.

## One instance

- foregrounder takes a lock in `$XDG_RUNTIME_DIR/foregrounder/lock`. A second
  start hands its arguments to the running one or exits.
- `ears-overlay` and `haios-ears-led` become thin aliases that start
  foregrounder, then are removed after one release.
- The scene for each screen is drawn once, whoever asked for it.

## Selecting a renderer

Detection runs **at install and again at each session start**, because the
same user can log into Hyprland one day and GNOME the next.

| desktop | renderer |
|---|---|
| wlroots compositors, KDE Plasma (layer-shell available) and Quickshell installed | **foregrounder** (Quickshell scene) |
| GNOME, X11, layer-shell missing | **fallback light**: RFC 0004's window-based light, reading the same feed |
| Windows | the ears-desktop app's window-based light (RFC 0004) |
| none of the above, or declined | **no light**: ears works, `ears status` and notifications still report |

- The installer asks once (`--foregrounder` / `--no-foregrounder`), like the
  overlay question today, and installs foregrounder from its own release,
  pinned and checksummed. ears does not vendor it.
- HAIos installs foregrounder with friend by default.
- The fallback is a renderer only: same feed, same contract, same palette
  data from foregrounder's repo.

## Changes to RFC 0004

- "The light" stays the user-facing name for what you see; **foregrounder**
  is the component that draws it on layer-shell desktops.
- "Linux: Quickshell scene unchanged, reading `ears feed`" becomes:
  foregrounder, from its own package, reading `ears feed` among its
  providers.
- `ears-overlay stays the binary on Linux` becomes: `ears-overlay` is an
  alias for one release, then removed.
- `ears feed` gains `source` and `modality`, and drops `tone` once
  foregrounder ships its palette.

## Migration

Each step leaves a working desktop.

1. **Contract**: write the feed document and schema in a new foregrounder
   repo; ears' current feed is version 0.
2. **`ears feed`** in ears core (RFC 0004 phase 1), emitting the contract.
3. **foregrounder 0.1**: today's `extensions/overlay` scene and the voice top
   edge, moved, reading providers. Lock and aliases in place.
4. **Switch installers**: ears installer and hai-os setup install
   foregrounder; `extensions/overlay` and `haios-ears-led` become aliases.
5. **Remove the copies** one release later.

## Open questions

1. friend's owner agrees on the home: a repo of its own in the friend
   family (proposed), or a directory inside friend. friend is GTK4 and
   Python; foregrounder is Quickshell, so sharing a repo means two toolkits
   in one.
2. Whether the fallback light is built in Quickshell-free Qt, GTK, or the
   ears-desktop app's toolkit (RFC 0004 open question 8).
3. Who maintains the `say` provider: agent-tools (where `say` lives) or
   foregrounder.
4. How a provider that needs a camera view (sign language) fits a layer that
   draws edges and captions; deferred until such a provider exists.
