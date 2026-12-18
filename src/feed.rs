//! `ears feed`: what ears is doing, as JSON lines for displays.
//!
//! This is ears' provider for foregrounder (ears RFC 0005), in contract
//! version 1 (foregrounder's `docs/FEED.md`). Every line carries `v`,
//! `source` (`ears`), `modality` (`speech`) and `kind`:
//!
//! - `state`: `state` (`off`, `standby` for idle, `mute`, `listening`),
//!   `route` (`cursor`, `ipa` for IPA mode, `none`, `embed` for command
//!   mode, `vision`, `decide`), `level` 0..1,
//!   `fault` (`stale`, `mic`, `asr`) and `warn` (`mic-fallback`,
//!   `asr-degraded`, `mic-silent`), `loading` (command mode's embeddings),
//!   `cc` (subtitles show in this mode)
//! - `subtitle`, `vision`, `chant`, `decision`, `decided`: the runtime files
//!   of the same names, when they change
//!
//! It reports what is happening and never how it looks: no colours. The
//! level comes from the VAD's own capture (`level.sock`, [`crate::level`]),
//! so `ears feed` never opens the mic. Routes ears cannot know (the talking
//! stick, a call) belong to their own providers; with typing off ears says
//! `none`.
//!
//! Like `ears-overlay feed`, it only reads files ears writes, and it ends
//! when stdout closes or its parent (the reader) goes.

use serde_json::{json, Map, Value};
use std::io::{self, BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub const VERSION: u64 = 1;
const TICK: Duration = Duration::from_millis(50);
/// State is re-read this often; while VAD runs, a state line goes out at
/// least this often too, so a display sees changes without audio.
const CHECK_EVERY: Duration = Duration::from_millis(500);
/// ears rewrites its health report every second.
const HEALTH_STALE_MS: u64 = 5000;
/// Same bound as ears' own "no audio arriving".
const NO_AUDIO_MS: u64 = 3000;

fn line(kind: &str, fields: Map<String, Value>) -> Value {
    let mut v = Map::new();
    v.insert("v".into(), json!(VERSION));
    v.insert("source".into(), json!("ears"));
    v.insert("modality".into(), json!("speech"));
    v.insert("kind".into(), json!(kind));
    v.extend(fields);
    Value::Object(v)
}

/// The state line's facts, apart from the level.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Look {
    pub state: &'static str,
    pub route: &'static str,
    pub fault: Option<&'static str>,
    pub warn: Option<&'static str>,
    pub loading: bool,
    pub cc: bool,
    /// The sub-mode of command mode that is on ("browse"), sent only then.
    pub sub: Option<String>,
}

impl Look {
    pub fn to_line(&self, level: f32) -> Value {
        let level = if self.state == "off" { 0.0 } else { level };
        let mut f = Map::new();
        f.insert("state".into(), json!(self.state));
        f.insert("route".into(), json!(self.route));
        f.insert("level".into(), json!((level * 1000.0).round() / 1000.0));
        f.insert("fault".into(), json!(self.fault));
        f.insert("warn".into(), json!(self.warn));
        f.insert("loading".into(), json!(self.loading));
        f.insert("cc".into(), json!(self.cc));
        if let Some(sub) = &self.sub {
            f.insert("sub".into(), json!(sub));
        }
        line("state", f)
    }
}

fn pid_alive(pid: i64) -> bool {
    pid > 0
        && i32::try_from(pid)
            .is_ok_and(|pid| nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), None).is_ok())
}

fn read_json(path: &Path) -> Option<Value> {
    serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

/// A runtime file whose owner process (`key` names its pid) is alive.
fn owned(path: &Path, key: &str) -> Option<Value> {
    let v = read_json(path)?;
    pid_alive(v.get(key)?.as_i64()?).then_some(v)
}

/// The decision `ears decide` has open, while its asker lives.
fn decision(dir: &Path) -> Option<Value> {
    owned(&dir.join(crate::decide::FILE), "pid").filter(|d| {
        d.get("options")
            .is_some_and(|o| o.as_array().is_some_and(|a| !a.is_empty()))
    })
}

/// What `ears look` shows, while it runs.
fn vision(dir: &Path) -> Option<Value> {
    owned(&dir.join("vision.json"), "id")
}

/// (fault, warning) from a live health snapshot: a fault means words will
/// not arrive, a warning that they arrive worse or slower.
pub fn diagnose(h: Option<&Value>, now_ms: u64) -> (Option<&'static str>, Option<&'static str>) {
    let Some(h) = h else { return (None, None) };
    let ms = |k: &str| h.get(k).and_then(Value::as_u64);
    let Some(updated) = ms("updated_monotonic_ms") else {
        return (Some("stale"), None);
    };
    if now_ms.saturating_sub(updated) > HEALTH_STALE_MS {
        return (Some("stale"), None);
    }
    if h.get("capture_error").is_some_and(|e| !e.is_null()) {
        return (Some("mic"), None);
    }
    let since = ms("capture_last_ms")
        .or(ms("stage_since_ms"))
        .unwrap_or(now_ms);
    if now_ms.saturating_sub(since) > NO_AUDIO_MS {
        return (Some("mic"), None);
    }
    let asr = h
        .get("asr")
        .and_then(|a| a.get("state"))
        .and_then(Value::as_str);
    if asr == Some("down") {
        return (Some("asr"), None);
    }
    // A fallback mic is the warning that explains the others (no echo
    // cancelling: worse words), and it lasts until the mic is back.
    let mic_warning = h.get("mic_warning").and_then(Value::as_str);
    if mic_warning == Some(crate::health::MIC_MISSING)
        || h.get("device_missing").and_then(Value::as_bool) == Some(true)
    {
        return (None, Some("mic-fallback"));
    }
    if asr == Some("degraded") {
        return (None, Some("asr-degraded"));
    }
    if mic_warning == Some("mic silent") {
        return (None, Some("mic-silent"));
    }
    (None, None)
}

/// Whether subtitles show in this mode: the marker ears keeps while they
/// are on lists the modes they show in (`subtitle_modes`).
fn captioned(dir: &Path, state: &str, route: &str) -> bool {
    if state == "off" || state == "mute" {
        return false;
    }
    let Ok(text) = std::fs::read_to_string(dir.join(crate::subtitles::MARKER)) else {
        return false;
    };
    let modes: Vec<&str> = text.split_whitespace().collect();
    let mode = match (state, route) {
        (_, "decide") => "decide",
        ("standby", _) => "standby",
        (_, "embed") => "command",
        _ => "dictation",
    };
    if modes.is_empty() {
        ["standby", "dictation", "command"].contains(&mode)
    } else {
        modes.contains(&mode)
    }
}

/// What ears is doing now. `health`: the snapshot of the live VAD (None
/// when it is not running or not this boot's); `typing_on`: the typing
/// switch.
pub fn look(
    dir: &Path,
    vad_alive: bool,
    health: Option<&Value>,
    typing_on: bool,
    now_ms: u64,
) -> Look {
    let mode_file = read_json(&dir.join(crate::vad_mode::FILE));
    let mode = mode_file
        .as_ref()
        .and_then(|m| m.get("mode")?.as_str().map(str::to_owned));
    let marker = |name: &str| dir.join(name).exists();
    let state = if !vad_alive {
        "off"
    } else if mode.as_deref() == Some("mute") {
        "mute"
    } else if mode.as_deref() == Some("standby") || marker(crate::prompt::STANDBY_MARKER) {
        "standby"
    } else {
        "listening"
    };
    let command = mode.as_deref() == Some("command") || marker(crate::command_mode::MARKER);
    let route = if vision(dir).is_some()
        || mode.as_deref() == Some("vision")
        || marker(crate::streaming_engine::VISION_MARKER)
    {
        "vision"
    } else if decision(dir).is_some() {
        "decide"
    } else if command {
        "embed"
    } else if typing_on && mode.as_deref() == Some("ipa") {
        "ipa"
    } else if typing_on {
        "cursor"
    } else {
        "none"
    };
    let (fault, warn) = if vad_alive {
        diagnose(health, now_ms)
    } else {
        (None, None)
    };
    Look {
        state,
        route,
        fault,
        warn,
        loading: state != "off" && command && marker(crate::command_mode::LOADING),
        cc: captioned(dir, state, route),
        sub: mode_file
            .as_ref()
            .filter(|_| vad_alive && route == "embed")
            .and_then(|m| m.get("sub")?.as_str().map(str::to_owned)),
    }
}

/// A runtime file passed on when it changes (by mtime).
struct Watched {
    path: PathBuf,
    seen: Option<Option<std::time::SystemTime>>,
}

impl Watched {
    fn new(path: PathBuf) -> Self {
        Self { path, seen: None }
    }

    /// Some(mtime) when it changed since the last call; the inner None
    /// means the file is gone.
    fn changed(&mut self) -> Option<Option<std::time::SystemTime>> {
        let stamp = std::fs::metadata(&self.path)
            .and_then(|m| m.modified())
            .ok();
        if self.seen == Some(stamp) {
            return None;
        }
        self.seen = Some(stamp);
        Some(stamp)
    }
}

/// The level from the VAD's level socket, kept up to date by a thread that
/// reconnects while VAD is down. 0 when nobody publishes one.
struct Level(Arc<AtomicU32>);

impl Level {
    fn follow(socket: PathBuf) -> Self {
        let level = Arc::new(AtomicU32::new(0f32.to_bits()));
        let shared = level.clone();
        let _ = std::thread::Builder::new()
            .name("ears-feed-level".into())
            .spawn(move || loop {
                if let Ok(stream) = UnixStream::connect(&socket) {
                    for l in BufReader::new(stream).lines() {
                        let Ok(l) = l else { break };
                        if let Some(x) = serde_json::from_str::<Value>(&l)
                            .ok()
                            .and_then(|v| v.get("level")?.as_f64())
                        {
                            shared.store((x as f32).clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
                        }
                    }
                }
                shared.store(0f32.to_bits(), Ordering::Relaxed);
                std::thread::sleep(CHECK_EVERY);
            });
        Self(level)
    }

    fn get(&self) -> f32 {
        f32::from_bits(self.0.load(Ordering::Relaxed))
    }
}

fn emit(out: &mut impl Write, v: &Value) -> io::Result<()> {
    serde_json::to_writer(&mut *out, v)?;
    out.write_all(b"\n")?;
    out.flush()
}

/// Write the feed to `out` until it closes. `once`: the current state line
/// only.
pub fn run(state_dir: &Path, once: bool, out: &mut impl Write) -> io::Result<()> {
    let now_ms = crate::health::monotonic_ms;
    let current = || {
        let report = crate::health_report::read(state_dir);
        let vad_alive = crate::health_report::pid_file_alive(&state_dir.join("vad.pid"));
        let health = report.running.then_some(report.snapshot).flatten();
        look(
            state_dir,
            vad_alive,
            health.as_ref(),
            crate::typing_switch::load(),
            now_ms(),
        )
    };
    if once {
        return emit(out, &current().to_line(0.0));
    }
    let level = Level::follow(state_dir.join(crate::level::LEVEL_SOCKET));
    let mut subtitle = Watched::new(state_dir.join(crate::subtitles::FILE));
    let mut vision_file = Watched::new(state_dir.join("vision.json"));
    let mut chant = Watched::new(state_dir.join(crate::chant::FILE));
    let mut chant_on = None;
    let mut decision_seen: Option<Option<Value>> = None;
    let mut decided = Watched::new(state_dir.join(crate::decide::LAST));
    let mut shown: Option<(Look, f32)> = None;
    let mut look_now = current();
    let mut checked = Instant::now();
    let mut sent = Instant::now();
    // A reader that died without closing our stdout for writing (it ran us
    // in a session of its own, or was killed) would leave us polling until
    // the next change hits EPIPE: end with the parent instead.
    let parent = nix::unistd::getppid();
    loop {
        if checked.elapsed() >= CHECK_EVERY {
            if nix::unistd::getppid() != parent {
                return Ok(());
            }
            look_now = current();
            checked = Instant::now();
        }
        let lv = if look_now.state == "off" {
            0.0
        } else {
            (level.get() * 1000.0).round() / 1000.0
        };
        let due = look_now.state != "off" && sent.elapsed() >= CHECK_EVERY;
        if due || shown.as_ref() != Some(&(look_now.clone(), lv)) {
            emit(out, &look_now.to_line(lv))?;
            shown = Some((look_now.clone(), lv));
            sent = Instant::now();
        }
        if let Some(stamp) = subtitle.changed() {
            let text = stamp.and_then(|_| read_json(&subtitle.path));
            if stamp.is_none() || text.is_some() {
                let mut f = Map::new();
                f.insert(
                    "line".into(),
                    text.unwrap_or_else(|| json!({"text": "", "settled": 0, "final": true})),
                );
                emit(out, &line("subtitle", f))?;
            }
        }
        if vision_file.changed().is_some() {
            let mut f = Map::new();
            f.insert("vision".into(), vision(state_dir).unwrap_or(Value::Null));
            emit(out, &line("vision", f))?;
        }
        let on = state_dir.join(crate::chant::MARKER).exists();
        let chant_changed = chant.changed().is_some();
        if chant_on != Some(on) || (on && chant_changed) {
            chant_on = Some(on);
            let body = if on {
                read_json(&chant.path)
                    .unwrap_or_else(|| json!({"meters": [], "heard": "", "live": false}))
            } else {
                Value::Null
            };
            let mut f = Map::new();
            f.insert("chant".into(), body);
            emit(out, &line("chant", f))?;
        }
        // Feedback first: an answer closes the decision in the same breath.
        if let Some(Some(_)) = decided.changed() {
            if let Some(d) = read_json(&decided.path) {
                let mut f = Map::new();
                f.insert("decided".into(), d);
                emit(out, &line("decided", f))?;
            }
        }
        let d = decision(state_dir);
        let key = d.as_ref().and_then(|d| d.get("id").cloned());
        if decision_seen
            .as_ref()
            .map(|s| s.as_ref().and_then(|d| d.get("id").cloned()))
            != Some(key)
        {
            let mut f = Map::new();
            f.insert("decision".into(), d.clone().unwrap_or(Value::Null));
            emit(out, &line("decision", f))?;
            decision_seen = Some(d);
        }
        std::thread::sleep(TICK);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn health(now: u64) -> Value {
        json!({"updated_monotonic_ms": now, "capture_last_ms": now, "asr": {"state": "ok"}})
    }

    #[test]
    fn every_line_names_its_version_source_and_modality_and_has_no_colour() {
        let dir = tempfile::tempdir().unwrap();
        let l = look(dir.path(), true, Some(&health(10_000)), true, 10_000).to_line(0.5);
        assert_eq!(l["v"], 1);
        assert_eq!(l["source"], "ears");
        assert_eq!(l["modality"], "speech");
        assert_eq!(l["kind"], "state");
        assert_eq!(l["state"], "listening");
        assert_eq!(l["route"], "cursor");
        assert_eq!(l["level"], 0.5);
        assert!(l.get("tone").is_none());
    }

    #[test]
    fn off_has_no_level_and_no_faults() {
        let dir = tempfile::tempdir().unwrap();
        let lk = look(dir.path(), false, Some(&health(0)), true, 99_999);
        assert_eq!(lk.state, "off");
        assert_eq!((lk.fault, lk.warn), (None, None));
        assert_eq!(lk.to_line(0.7)["level"], 0.0);
    }

    #[test]
    fn modes_and_routes_come_from_ears_files() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        let at = |typing| look(d, true, Some(&health(1)), typing, 1);
        assert_eq!(at(false).route, "none");
        std::fs::write(d.join(crate::vad_mode::FILE), r#"{"mode":"standby"}"#).unwrap();
        assert_eq!(at(true).state, "standby");
        std::fs::write(d.join(crate::vad_mode::FILE), r#"{"mode":"mute"}"#).unwrap();
        assert_eq!(at(true).state, "mute");
        std::fs::write(d.join(crate::vad_mode::FILE), r#"{"mode":"ipa"}"#).unwrap();
        assert_eq!(at(true).state, "listening");
        assert_eq!(at(true).route, "ipa");
        assert_eq!(at(false).route, "none");
        std::fs::write(d.join(crate::vad_mode::FILE), r#"{"mode":"command"}"#).unwrap();
        assert_eq!(at(true).route, "embed");
        assert!(!at(true).loading);
        std::fs::write(d.join(crate::command_mode::LOADING), "").unwrap();
        assert!(at(true).loading);
        // An open decision lies over the mode, while its asker lives.
        let me = std::process::id();
        std::fs::write(
            d.join(crate::decide::FILE),
            json!({"pid": me, "id": "q", "options": ["yes", "no"]}).to_string(),
        )
        .unwrap();
        assert_eq!(at(true).route, "decide");
        std::fs::write(
            d.join(crate::decide::FILE),
            json!({"pid": 0, "id": "q", "options": ["yes"]}).to_string(),
        )
        .unwrap();
        assert_eq!(at(true).route, "embed", "a dead asker's decision is over");
        std::fs::write(
            d.join(crate::vad_mode::FILE),
            r#"{"mode":"command","sub":"browse"}"#,
        )
        .unwrap();
        assert_eq!(at(true).sub.as_deref(), Some("browse"));
        assert_eq!(at(true).to_line(0.0)["sub"], "browse");
        assert_eq!(
            look(d, false, Some(&health(0)), true, 99_999).sub,
            None,
            "nothing while VAD is off"
        );
    }

    #[test]
    fn faults_and_warnings_follow_the_overlay_rules() {
        let now = 100_000;
        assert_eq!(diagnose(Some(&health(now)), now), (None, None));
        assert_eq!(diagnose(Some(&health(now - 6000)), now).0, Some("stale"));
        let mut h = health(now);
        h["capture_last_ms"] = json!(now - 4000);
        assert_eq!(diagnose(Some(&h), now).0, Some("mic"));
        let mut h = health(now);
        h["asr"] = json!({"state": "down"});
        assert_eq!(diagnose(Some(&h), now).0, Some("asr"));
        let mut h = health(now);
        h["asr"] = json!({"state": "degraded"});
        h["device_missing"] = json!(true);
        assert_eq!(diagnose(Some(&h), now), (None, Some("mic-fallback")));
        h["device_missing"] = json!(false);
        assert_eq!(diagnose(Some(&h), now), (None, Some("asr-degraded")));
    }

    #[test]
    fn subtitles_show_in_the_modes_the_marker_lists() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        assert!(!captioned(d, "listening", "cursor"));
        std::fs::write(d.join(crate::subtitles::MARKER), "").unwrap();
        assert!(captioned(d, "listening", "cursor"));
        assert!(
            !captioned(d, "listening", "decide"),
            "default modes leave decide out"
        );
        std::fs::write(d.join(crate::subtitles::MARKER), "command").unwrap();
        assert!(captioned(d, "listening", "embed"));
        assert!(!captioned(d, "standby", "cursor"));
        assert!(!captioned(d, "off", "embed"));
    }

    #[test]
    fn once_writes_one_state_line() {
        let dir = tempfile::tempdir().unwrap();
        let mut out = Vec::new();
        run(dir.path(), true, &mut out).unwrap();
        let text = String::from_utf8(out).unwrap();
        assert_eq!(text.lines().count(), 1);
        let v: Value = serde_json::from_str(text.trim()).unwrap();
        assert_eq!(v["kind"], "state");
        assert_eq!(v["state"], "off");
    }
}
