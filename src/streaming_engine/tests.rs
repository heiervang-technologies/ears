use super::ghost::{Partial, StreamLink};
use super::*;
use std::time::Duration;

fn drain(rx: &mut mpsc::UnboundedReceiver<StreamingEvent>) -> Vec<String> {
    let mut out = Vec::new();
    while let Ok(ev) = rx.try_recv() {
        out.push(format!("{:?}", ev));
    }
    out
}

/// Engine wired to a detector with short (3-frame) thresholds and an
/// event receiver, driven by injected probabilities.
fn seq_engine() -> (StreamingEngine, mpsc::UnboundedReceiver<StreamingEvent>) {
    seq_engine_at("http://localhost:8178", PathBuf::new())
}

fn seq_engine_at(
    whisper_url: &str,
    temp_dir: PathBuf,
) -> (StreamingEngine, mpsc::UnboundedReceiver<StreamingEvent>) {
    seq_engine_vad(
        whisper_url,
        temp_dir,
        VadConfig {
            min_speech_duration_ms: 96,
            max_silence_duration_ms: 96,
            pre_speech_buffer_ms: 64,
            ..VadConfig::default()
        },
    )
}

fn seq_engine_vad(
    whisper_url: &str,
    temp_dir: PathBuf,
    vad: VadConfig,
) -> (StreamingEngine, mpsc::UnboundedReceiver<StreamingEvent>) {
    let mut engine = StreamingEngine::new(
        Arc::new(WhisperClient::new(whisper_url)),
        StreamingConfig::default(),
        vad,
        ProgressiveTypingConfig::default(),
        temp_dir,
    )
    .unwrap();
    let (tx, rx) = mpsc::unbounded_channel();
    engine.set_event_sender(tx);
    (engine, rx)
}

fn feed(engine: &mut StreamingEngine, probs: &[f32]) -> Vec<SpeechSegment> {
    let mut segs = Vec::new();
    for &p in probs {
        let outcome = engine.vad_detector.inject_probability(p);
        if let Some(seg) = engine.handle_vad_outcome(outcome) {
            segs.push(seg);
        }
    }
    segs
}

#[test]
fn test_rejected_candidate_emits_speech_rejected() {
    let (mut engine, mut rx) = seq_engine();
    feed(&mut engine, &[0.9]);
    assert_eq!(drain(&mut rx), vec!["SpeechProbable"]);

    // Silence outlasting the dip tolerance: the candidate is rejected.
    feed(&mut engine, &[0.0, 0.0, 0.0, 0.0]);
    assert_eq!(drain(&mut rx), vec!["SpeechRejected"]);

    // Nothing further while silent.
    feed(&mut engine, &[0.0, 0.0]);
    assert!(drain(&mut rx).is_empty());
}

#[test]
fn test_confirmed_speech_emits_started_and_ended_not_rejected() {
    let (mut engine, mut rx) = seq_engine();
    let segs = feed(&mut engine, &[0.9, 0.9, 0.9, 0.0, 0.0, 0.0]);
    assert_eq!(segs.len(), 1);
    assert_eq!(
        drain(&mut rx),
        vec!["SpeechProbable", "SpeechStarted", "SpeechEnded"]
    );
}

#[test]
fn test_rejected_then_confirmed_sequence() {
    let (mut engine, mut rx) = seq_engine();
    feed(&mut engine, &[0.9, 0.0, 0.0, 0.0, 0.0, 0.0]);
    assert_eq!(drain(&mut rx), vec!["SpeechProbable", "SpeechRejected"]);

    let segs = feed(&mut engine, &[0.9, 0.9, 0.9, 0.0, 0.0, 0.0]);
    assert_eq!(segs.len(), 1);
    assert_eq!(
        drain(&mut rx),
        vec!["SpeechProbable", "SpeechStarted", "SpeechEnded"]
    );
}

#[test]
fn test_short_word_kept_from_a_rejected_candidate_is_announced() {
    let (mut engine, mut rx) = seq_engine();
    // Two clear frames, then silence: too short to confirm, kept anyway.
    let segs = feed(&mut engine, &[0.9, 0.9, 0.0, 0.0, 0.0, 0.0]);
    assert_eq!(segs.len(), 1);
    assert!(segs[0].verify);
    assert_eq!(
        drain(&mut rx),
        vec!["SpeechProbable", "SpeechStarted", "SpeechEnded"]
    );
}

#[test]
fn test_typing_failure_suppresses_enter_and_suspends_typing() {
    use crate::progressive_typing::ProgressiveTypingError;
    let (mut engine, mut rx) = seq_engine();
    let dir = tempfile::tempdir().unwrap();
    let monitor = crate::health::HealthMonitor::start(dir.path()).unwrap();
    let health = monitor.health();
    engine.set_health(health.clone());
    engine.accumulated_text = "hello world".to_string();

    let delivered = engine.handle_typing_outcome(
        Err(ProgressiveTypingError::TextInputError(
            "child process timed out".to_string(),
        )),
        Instant::now(),
    );

    assert!(
        !delivered,
        "Enter must not follow a failed/timed-out typing"
    );
    assert!(engine.typing_suspended());
    assert!(health.snapshot().typing_paused);
    assert_eq!(
        engine.committed_text(),
        "hello world",
        "transcript history is preserved"
    );
    assert!(engine.progressive_typing.typed_text().is_empty());
    let events = drain(&mut rx);
    assert_eq!(events.len(), 1);
    assert!(events[0].starts_with("Error("), "{}", events[0]);
    assert!(events[0].contains("not retried"));
    assert!(events[0].contains("restart listening"));

    // A later successful-looking outcome does not lift the suspension.
    engine.handle_typing_outcome(Ok(3), Instant::now());
    assert!(engine.typing_suspended());

    // Explicit resume starts clean.
    engine.resume_typing();
    assert!(!engine.typing_suspended());
    assert!(!health.snapshot().typing_paused);
    assert!(engine.committed_text().is_empty());
}

#[test]
fn test_reset_clears_typing_suspension() {
    let (mut engine, _rx) = seq_engine();
    engine.suspend_typing();
    assert!(engine.typing_suspended());
    engine.reset();
    assert!(!engine.typing_suspended());
}

#[test]
fn test_typing_success_keeps_state_and_allows_enter() {
    let (mut engine, mut rx) = seq_engine();
    engine.accumulated_text = "hello".to_string();
    let delivered = engine.handle_typing_outcome(Ok(5), Instant::now());
    assert!(delivered);
    assert_eq!(engine.committed_text(), "hello");
    assert_eq!(engine.stats().chars_typed, 5);
    assert!(drain(&mut rx).is_empty());
}

/// Fake `earsghost` addon: records every line, answers "OK preedit".
fn fake_ghost_addon(dir: &std::path::Path) -> (PathBuf, std::sync::mpsc::Receiver<String>) {
    use std::io::{BufRead, Write};
    let path = dir.join("ghost.sock");
    let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { return };
            let mut w = stream.try_clone().unwrap();
            for line in std::io::BufReader::new(stream).lines() {
                let Ok(line) = line else { break };
                let reply: &[u8] = if line == "S" {
                    b"OK preedit TestApp\n"
                } else {
                    b"OK preedit\n"
                };
                let _ = tx.send(line);
                let _ = w.write_all(reply);
            }
        }
    });
    (path, rx)
}

fn ghost_engine(dir: &std::path::Path) -> (StreamingEngine, std::sync::mpsc::Receiver<String>) {
    ghost_engine_at(dir, "http://localhost:8178")
}

/// Ghost engine whose final transcriptions go to `whisper_url`.
fn ghost_engine_at(
    dir: &std::path::Path,
    whisper_url: &str,
) -> (StreamingEngine, std::sync::mpsc::Receiver<String>) {
    let (mut engine, _rx) = seq_engine_at(whisper_url, dir.to_path_buf());
    engine.typing_mode = TypingMode::Wtype;
    let (path, lines) = fake_ghost_addon(dir);
    engine.set_ghost_client(Some(crate::ghost::GhostClient::with_focus_probe(
        path,
        || Some("TestApp".to_string()),
    )));
    assert_eq!(lines.recv().unwrap(), "S", "probe on enable");
    (engine, lines)
}

/// Next command the engine sent, skipping focus status queries.
fn next_cmd(lines: &std::sync::mpsc::Receiver<String>) -> String {
    loop {
        let line = lines.recv().unwrap();
        if line != "S" {
            return line;
        }
    }
}

#[test]
fn test_ghost_commits_are_spaced_and_clear_nothing_extra() {
    let dir = tempfile::tempdir().unwrap();
    let (mut engine, lines) = ghost_engine(dir.path());
    engine.ghost_commit("hello world");
    engine.ghost_commit("second one");
    assert_eq!(next_cmd(&lines), "C hello world");
    assert_eq!(next_cmd(&lines), "C  second one");
    assert_eq!(engine.stats().chars_typed, 11 + 11);
}

#[test]
fn test_ghost_rejected_candidate_clears_visible_ghost() {
    let dir = tempfile::tempdir().unwrap();
    let (mut engine, lines) = ghost_engine(dir.path());
    // Simulate a visible partial, then a rejected candidate.
    engine.ghost.as_mut().unwrap().showing = true;
    feed(&mut engine, &[0.9]);
    feed(&mut engine, &[0.0, 0.0, 0.0, 0.0]);
    assert_eq!(next_cmd(&lines), "X");
    assert!(!engine.ghost.as_ref().unwrap().showing);
}

#[test]
fn test_ghost_stale_partials_are_ignored() {
    let dir = tempfile::tempdir().unwrap();
    let (mut engine, lines) = ghost_engine(dir.path());
    feed(&mut engine, &[0.9, 0.9, 0.9]); // confirmed speech
    let ghost = engine.ghost.as_mut().unwrap();
    let current = ghost.utterance;
    ghost
        .partial_tx
        .send(Partial::plain(current + 7, Ok("old".into())))
        .unwrap();
    ghost
        .partial_tx
        .send(Partial::plain(current, Ok("fresh".into())))
        .unwrap();
    engine.ghost_poll_partials();
    assert_eq!(next_cmd(&lines), "P fresh");
    assert!(
        lines.try_iter().all(|l| l == "S"),
        "stale partial must not be shown"
    );
}

fn spec() -> crate::continuous::ContinuousSpec {
    crate::continuous::ContinuousSpec {
        server_url: "http://127.0.0.1:9".into(),
        api_key: None,
        model: Some("Qwen/Qwen3-ASR-1.7B".into()),
        language: Some("en".into()),
        context: None,
        rollback_words: None,
        min_step_ms: None,
    }
}

#[test]
fn test_ghost_continuous_decoder_follows_its_utterance() {
    let dir = tempfile::tempdir().unwrap();
    let (mut engine, lines) = ghost_engine(dir.path());
    engine.set_continuous(Some(spec()));
    feed(&mut engine, &[0.9, 0.9, 0.9]); // confirmed speech
    let ghost = engine.ghost.as_mut().unwrap();
    let current = ghost.utterance;
    let mut stale = Partial::plain(current + 1, Ok("old".into()));
    stale.decoder = Some(spec().decoder());
    ghost.partial_tx.send(stale).unwrap();
    engine.ghost_poll_partials();
    assert!(
        engine.ghost.as_ref().unwrap().decoder.is_none(),
        "a stale utterance's decoder is dropped"
    );
    let ghost = engine.ghost.as_mut().unwrap();
    let mut fresh = Partial::plain(current, Ok("fresh".into()));
    fresh.decoder = Some(spec().decoder());
    ghost.partial_tx.send(fresh).unwrap();
    engine.ghost_poll_partials();
    assert_eq!(next_cmd(&lines), "P fresh");
    assert!(engine.ghost.as_ref().unwrap().decoder.is_some());
    // The next utterance starts from a fresh decoder.
    engine.ghost.as_mut().unwrap().next_utterance();
    assert!(engine.ghost.as_ref().unwrap().decoder.is_none());
}

#[test]
fn test_ghost_unsupported_server_falls_back_to_repeat() {
    let dir = tempfile::tempdir().unwrap();
    let (mut engine, _lines) = ghost_engine(dir.path());
    engine.set_continuous(Some(spec()));
    let ghost = engine.ghost.as_mut().unwrap();
    let mut refused = Partial::plain(ghost.utterance, Err("unsupported".into()));
    refused.unsupported = true;
    ghost.partial_tx.send(refused).unwrap();
    engine.ghost_poll_partials();
    assert!(!engine.continuous_http);
}

#[test]
fn test_ghost_muting_clears_visible_ghost() {
    let dir = tempfile::tempdir().unwrap();
    let (mut engine, lines) = ghost_engine(dir.path());
    engine.ghost.as_mut().unwrap().showing = true;
    engine.set_typing_enabled(false, false, TypingMode::None, false);
    assert_eq!(next_cmd(&lines), "X");
}

#[test]
fn test_ghost_reset_drops_old_partials() {
    let dir = tempfile::tempdir().unwrap();
    let (mut engine, lines) = ghost_engine(dir.path());
    engine.ghost.as_mut().unwrap().showing = true;
    let old = engine.ghost.as_ref().unwrap().utterance;
    engine.reset();
    assert_eq!(next_cmd(&lines), "X");
    feed(&mut engine, &[0.9, 0.9, 0.9]);
    engine
        .ghost
        .as_ref()
        .unwrap()
        .partial_tx
        .send(Partial::plain(old, Ok("stale".into())))
        .unwrap();
    engine.ghost_poll_partials();
    std::thread::sleep(std::time::Duration::from_millis(50));
    assert!(
        lines.try_iter().all(|l| l == "S"),
        "pre-reset partial shown"
    );
}

#[test]
fn test_ghost_respects_typing_switch_off() {
    let dir = tempfile::tempdir().unwrap();
    let (mut engine, lines) = ghost_engine(dir.path());
    engine.typing_mode = TypingMode::None;
    feed(&mut engine, &[0.9, 0.9, 0.9]);
    let current = engine.ghost.as_ref().unwrap().utterance;
    engine
        .ghost
        .as_ref()
        .unwrap()
        .partial_tx
        .send(Partial::plain(current, Ok("secret".into())))
        .unwrap();
    engine.ghost_poll_partials();
    engine.ghost_commit("secret");
    std::thread::sleep(std::time::Duration::from_millis(50));
    assert!(lines.try_recv().is_err(), "nothing may reach the app");
}

fn spec_at(url: &str) -> crate::continuous::ContinuousSpec {
    crate::continuous::ContinuousSpec {
        server_url: url.into(),
        ..spec()
    }
}

/// What `process_audio` does for the ghost between segments, then a
/// moment for the socket tasks to run.
async fn ghost_tick(engine: &mut StreamingEngine) {
    engine.ghost_poll_partials();
    engine.ghost_maybe_start_partial();
    tokio::time::sleep(Duration::from_millis(5)).await;
}

async fn tick_until(engine: &mut StreamingEngine, done: impl Fn(&StreamingEngine) -> bool) {
    for _ in 0..400 {
        if done(engine) {
            return;
        }
        ghost_tick(engine).await;
    }
    panic!("condition never held");
}

fn stream_up(engine: &StreamingEngine) -> bool {
    matches!(engine.ghost.as_ref().unwrap().stream, StreamLink::Up(_))
}

/// Tick until the addon gets a command other than a status query.
async fn next_cmd_ticking(
    engine: &mut StreamingEngine,
    lines: &std::sync::mpsc::Receiver<String>,
) -> String {
    for _ in 0..400 {
        ghost_tick(engine).await;
        if let Some(line) = lines.try_iter().find(|l| l != "S") {
            return line;
        }
    }
    panic!("the ghost addon never got a command");
}

fn stream_partial(id: u64, text: &str, stable_chars: usize) -> serde_json::Value {
    serde_json::json!({"type": "partial", "utterance": id, "seq": 1, "text": text,
            "stable_chars": stable_chars, "language": "English", "audio_ms": 1000,
            "decode_ms": 50})
}

fn transcription(text: &str) -> wiremock::ResponseTemplate {
    wiremock::ResponseTemplate::new(200).set_body_json(serde_json::json!({"text": text}))
}

fn chat_reply(content: &str) -> wiremock::ResponseTemplate {
    wiremock::ResponseTemplate::new(200).set_body_json(serde_json::json!({
        "choices": [{"message": {"content": content}, "finish_reason": "stop"}]
    }))
}

#[tokio::test]
async fn test_ghost_stream_utterance_follows_the_segment() {
    use crate::stream_client::fake::{FakeServer, Mode};
    use wiremock::{matchers::path, Mock, MockServer};
    let whisper = MockServer::start().await;
    Mock::given(path("/v1/audio/transcriptions"))
        .respond_with(transcription("hello stream."))
        .mount(&whisper)
        .await;
    let server = FakeServer::start(Mode::Normal).await;
    let dir = tempfile::tempdir().unwrap();
    let (mut engine, lines) = ghost_engine_at(dir.path(), &whisper.uri());
    engine.set_continuous(Some(spec_at(&server.url)));
    tick_until(&mut engine, stream_up).await;

    feed(&mut engine, &[0.9, 0.9, 0.9]);
    ghost_tick(&mut engine).await;
    let start = server.wait_for(|l| l.starts_with("start ")).await;
    assert!(start.contains(r#""language":"en""#), "{start}");
    let id = server.starts()[0];
    server.say(stream_partial(id, "hello stream", 5));
    assert_eq!(
        next_cmd_ticking(&mut engine, &lines).await,
        "F 5 hello stream"
    );
    assert_eq!(
        engine
            .ghost
            .as_ref()
            .unwrap()
            .stream_state
            .as_ref()
            .unwrap()
            .stable,
        "hello"
    );

    let segs = feed(&mut engine, &[0.9, 0.0, 0.0, 0.0]);
    assert_eq!(segs.len(), 1);
    let total = segs[0].samples.len();
    engine
        .process_segment(segs.into_iter().next().unwrap())
        .await
        .unwrap();
    server.wait_for(|l| l == format!("end {id}")).await;
    // Every sample went out exactly once, before `end`.
    assert_eq!(server.audio_bytes(), 2 * total);
    assert_eq!(
        next_cmd_ticking(&mut engine, &lines).await,
        "C hello stream."
    );
    assert_eq!(server.starts(), vec![id]);
}

#[tokio::test]
async fn test_ghost_stream_drops_stale_partials_and_cancels_on_reset() {
    use crate::stream_client::fake::{FakeServer, Mode};
    let server = FakeServer::start(Mode::Normal).await;
    let dir = tempfile::tempdir().unwrap();
    let (mut engine, lines) = ghost_engine(dir.path());
    engine.set_continuous(Some(spec_at(&server.url)));
    tick_until(&mut engine, stream_up).await;

    feed(&mut engine, &[0.9, 0.9, 0.9]);
    ghost_tick(&mut engine).await;
    server.wait_for(|l| l.starts_with("start ")).await;
    let old = server.starts()[0];
    engine.reset();
    server.wait_for(|l| l == format!("cancel {old}")).await;

    feed(&mut engine, &[0.9, 0.9, 0.9]);
    ghost_tick(&mut engine).await;
    server
        .wait_for(|l| l.starts_with("start ") && !l.contains(&format!(":{old},")))
        .await;
    let fresh = server.starts()[1];
    assert!(fresh > old, "stream utterance ids only increase");
    server.say(stream_partial(old, "old words", 0));
    server.say(stream_partial(fresh, "fresh words", 0));
    assert_eq!(next_cmd_ticking(&mut engine, &lines).await, "P fresh words");

    // Muting cancels the stream utterance too.
    engine.set_typing_enabled(false, false, TypingMode::None, false);
    server.wait_for(|l| l == format!("cancel {fresh}")).await;
    ghost_tick(&mut engine).await;
    assert_eq!(server.starts().len(), 2, "no stream while muted");
}

#[tokio::test]
async fn test_ghost_without_stream_endpoint_decodes_per_tick() {
    use wiremock::{matchers::path, Mock, MockServer};
    // wiremock answers the upgrade with 404: the plugin is not installed.
    let server = MockServer::start().await;
    Mock::given(path("/v1/chat/completions"))
        .respond_with(chat_reply("over http"))
        .mount(&server)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let (mut engine, lines) = ghost_engine(dir.path());
    engine.set_continuous(Some(spec_at(&server.uri())));
    tick_until(&mut engine, |e| {
        matches!(
            e.ghost.as_ref().unwrap().stream,
            StreamLink::Unsupported { .. }
        )
    })
    .await;
    feed(&mut engine, &[0.9; 24]);
    assert_eq!(next_cmd_ticking(&mut engine, &lines).await, "P over http");
}

#[tokio::test]
async fn test_ghost_lost_stream_falls_back_without_duplicate_commit() {
    use crate::stream_client::fake::{FakeServer, Mode};
    use wiremock::{matchers::path, Mock, MockServer};
    let http = MockServer::start().await;
    Mock::given(path("/v1/chat/completions"))
        .respond_with(chat_reply(" then http"))
        .mount(&http)
        .await;
    Mock::given(path("/v1/audio/transcriptions"))
        .respond_with(transcription("streamed words then http."))
        .mount(&http)
        .await;
    // One URL for both: the stream here, plain HTTP passed to wiremock.
    let server = FakeServer::start_with_http(Mode::Normal, Some(*http.address())).await;
    let dir = tempfile::tempdir().unwrap();
    let (mut engine, lines) = ghost_engine_at(dir.path(), &server.url);
    engine.set_continuous(Some(spec_at(&server.url)));
    tick_until(&mut engine, stream_up).await;

    feed(&mut engine, &[0.9; 24]);
    ghost_tick(&mut engine).await;
    server.wait_for(|l| l.starts_with("start ")).await;
    let id = server.starts()[0];
    server.say(stream_partial(id, "streamed words so far", 14));
    assert_eq!(
        next_cmd_ticking(&mut engine, &lines).await,
        "F 14 streamed words so far"
    );

    server.drop_connections();
    // The per-tick decoder carries on from the settled text.
    assert_eq!(
        next_cmd_ticking(&mut engine, &lines).await,
        "F 14 streamed words then http"
    );
    let requests = http.received_requests().await.unwrap();
    let chat: serde_json::Value = serde_json::from_slice(
        &requests
            .iter()
            .find(|r| r.url.path() == "/v1/chat/completions")
            .unwrap()
            .body,
    )
    .unwrap();
    let messages = chat["messages"].as_array().unwrap();
    assert_eq!(
        messages.last().unwrap()["content"],
        "language English<asr_text>streamed words"
    );

    let segs = feed(&mut engine, &[0.0, 0.0, 0.0]);
    engine
        .process_segment(segs.into_iter().next().unwrap())
        .await
        .unwrap();
    let commits: Vec<String> = lines.try_iter().filter(|l| l.starts_with("C ")).collect();
    assert_eq!(commits, vec!["C streamed words then http."]);
    tokio::time::sleep(Duration::from_millis(50)).await;
    let finals = http
        .received_requests()
        .await
        .unwrap()
        .iter()
        .filter(|r| r.url.path() == "/v1/audio/transcriptions")
        .count();
    assert_eq!(finals, 1);
    // The utterance was never replayed into a new stream.
    assert_eq!(server.starts(), vec![id]);
}

#[test]
fn test_guided_segments_are_discrete_without_progressive_typing() {
    let (mut engine, _rx) = seq_engine();
    assert!(!engine.config.progressive_typing);
    engine.set_guided_grammar(Some("root ::= command".to_string()));

    assert_eq!(engine.commit_transcript("git status"), "git status");
    assert_eq!(engine.committed_text(), "git status");

    assert_eq!(engine.commit_transcript("cargo test"), "cargo test");
    assert_eq!(engine.committed_text(), "cargo test");
}

#[test]
fn test_dictation_segments_still_accumulate() {
    let (mut engine, _rx) = seq_engine();
    engine.commit_transcript("hello");
    engine.commit_transcript("world");
    assert_eq!(engine.committed_text(), "hello world");
}

#[test]
fn test_switching_guided_mode_clears_typing_state() {
    let (mut engine, _rx) = seq_engine();
    engine.accumulated_text = "previous dictation".to_string();

    engine.set_guided_grammar(Some("root ::= command".to_string()));
    assert!(engine.committed_text().is_empty());

    // Replacing one grammar with another keeps command state.
    engine.commit_transcript("pwd");
    engine.set_guided_grammar(Some("root ::= other".to_string()));
    assert_eq!(engine.committed_text(), "pwd");

    engine.set_guided_grammar(None);
    assert!(engine.committed_text().is_empty());
}

#[test]
fn test_streaming_stats_default() {
    let stats = StreamingStats::default();
    assert_eq!(stats.segments_processed, 0);
    assert_eq!(stats.avg_latency_ms, 0);
    assert_eq!(stats.chars_typed, 0);
}

#[test]
fn kept_segment_audio_is_a_16k_mono_wav_of_the_samples() {
    let dir = tempfile::tempdir().unwrap();
    let samples = vec![0.25f32; 1600];
    let path = keep_segment_audio(dir.path(), &samples).expect("clip kept");
    let bytes = std::fs::read(&path).unwrap();
    assert_eq!(&bytes[..4], b"RIFF");
    assert_eq!(u16::from_le_bytes([bytes[22], bytes[23]]), 1); // mono
    assert_eq!(
        u32::from_le_bytes([bytes[24], bytes[25], bytes[26], bytes[27]]),
        16000
    );
    assert_eq!(bytes.len(), 44 + samples.len() * 2);
    assert!(std::path::Path::new(&path).starts_with(dir.path()));
}

#[test]
fn kept_segment_audio_is_bounded() {
    let dir = tempfile::tempdir().unwrap();
    let unrelated = dir.path().join("notes.wav");
    std::fs::write(&unrelated, b"x").unwrap();
    let mut paths = Vec::new();
    for _ in 0..KEEP_AUDIO_MAX + 3 {
        paths.push(keep_segment_audio(dir.path(), &[0.0; 160]).unwrap());
        // Distinct mtimes so "oldest" is well defined.
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let kept = std::fs::read_dir(dir.path())
        .unwrap()
        .filter(|e| {
            e.as_ref()
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with("utterance_")
        })
        .count();
    assert_eq!(kept, KEEP_AUDIO_MAX);
    assert!(!std::path::Path::new(&paths[0]).exists(), "oldest pruned");
    assert!(std::path::Path::new(paths.last().unwrap()).exists());
    assert!(unrelated.exists(), "only our clips are pruned");
}

#[test]
fn segment_completed_serializes_audio_path_only_when_kept() {
    let plain = serde_json::to_value(StreamingEvent::SegmentCompleted {
        text: "hi".into(),
        duration_ms: 5,
        audio_path: None,
    })
    .unwrap();
    assert_eq!(
        plain,
        serde_json::json!({"SegmentCompleted": {"text": "hi", "duration_ms": 5}})
    );
    let kept = serde_json::to_value(StreamingEvent::SegmentCompleted {
        text: "hi".into(),
        duration_ms: 5,
        audio_path: Some("/x/utterance_1.wav".into()),
    })
    .unwrap();
    assert_eq!(kept["SegmentCompleted"]["audio_path"], "/x/utterance_1.wav");
}

#[tokio::test]
async fn test_keep_audio_reports_the_utterance_wav_on_segment_completed() {
    use wiremock::{matchers::path, Mock, MockServer};
    let whisper = MockServer::start().await;
    Mock::given(path("/v1/audio/transcriptions"))
        .respond_with(transcription("hello jasonelle"))
        .mount(&whisper)
        .await;
    let work = tempfile::tempdir().unwrap();
    let keep = tempfile::tempdir().unwrap();
    let (mut engine, mut rx) = seq_engine_at(&whisper.uri(), work.path().to_path_buf());
    engine.set_keep_audio_dir(Some(keep.path().to_path_buf()));

    let segs = feed(&mut engine, &[0.9, 0.9, 0.9, 0.9, 0.0, 0.0, 0.0]);
    assert_eq!(segs.len(), 1);
    let samples = segs[0].samples.len();
    assert!(samples > 0);
    engine
        .process_segment(segs.into_iter().next().unwrap())
        .await
        .unwrap();

    let mut audio = None;
    while let Ok(ev) = rx.try_recv() {
        if let StreamingEvent::SegmentCompleted {
            text, audio_path, ..
        } = ev
        {
            assert_eq!(text, "hello jasonelle");
            audio = audio_path;
        }
    }
    let audio = audio.expect("SegmentCompleted carries audio_path");
    assert!(std::path::Path::new(&audio).starts_with(keep.path()));
    // The kept clip is exactly the segment ASR heard: 44-byte header + s16.
    assert_eq!(
        std::fs::metadata(&audio).unwrap().len() as usize,
        44 + samples * 2
    );
    // The ASR temp file is still cleaned up.
    assert_eq!(std::fs::read_dir(work.path()).unwrap().count(), 0);
}

#[tokio::test]
async fn test_without_keep_audio_no_audio_path_and_no_clip() {
    use wiremock::{matchers::path, Mock, MockServer};
    let whisper = MockServer::start().await;
    Mock::given(path("/v1/audio/transcriptions"))
        .respond_with(transcription("hello"))
        .mount(&whisper)
        .await;
    let work = tempfile::tempdir().unwrap();
    let (mut engine, mut rx) = seq_engine_at(&whisper.uri(), work.path().to_path_buf());
    let segs = feed(&mut engine, &[0.9, 0.9, 0.9, 0.9, 0.0, 0.0, 0.0]);
    engine
        .process_segment(segs.into_iter().next().unwrap())
        .await
        .unwrap();
    let mut seen = false;
    while let Ok(ev) = rx.try_recv() {
        if let StreamingEvent::SegmentCompleted { audio_path, .. } = ev {
            assert!(audio_path.is_none());
            seen = true;
        }
    }
    assert!(seen);
    assert_eq!(std::fs::read_dir(work.path()).unwrap().count(), 0);
}

#[tokio::test]
async fn test_unlikely_segment_is_dropped_before_transcription() {
    use wiremock::{matchers::path, Mock, MockServer};
    let whisper = MockServer::start().await;
    Mock::given(path("/v1/audio/transcriptions"))
        .respond_with(transcription("Thank you."))
        .expect(0)
        .mount(&whisper)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let (mut engine, mut rx) = seq_engine_at(&whisper.uri(), dir.path().to_path_buf());
    engine.min_mean_probability = 0.6;

    // Its mean (0.3) is far below the floor (0.6): dropped unheard. Just
    // below it, the model would decide (see the next test).
    let mut segs = feed(&mut engine, &[0.55, 0.55, 0.55, 0.0, 0.0, 0.0]);
    assert_eq!(segs.len(), 1);
    segs[0].mean_probability = 0.3;
    engine
        .process_segment(segs.into_iter().next().unwrap())
        .await
        .unwrap();
    assert!(engine.accumulated_text.is_empty());
    assert!(
        drain(&mut rx).contains(&"SegmentDiscarded { reason: \"not speech-like enough\" }".into()),
        "a dropped segment is reported, not silent"
    );
}

/// A segment scoring just below `min_mean_probability` is transcribed, and
/// kept only if the model's no-speech check hears speech.
async fn borderline_segment(language: &str) -> (String, Vec<String>) {
    use wiremock::{matchers::path, Mock, MockServer};
    let whisper = MockServer::start().await;
    Mock::given(path("/v1/audio/transcriptions"))
        .respond_with(transcription("Open."))
        .expect(1)
        .mount(&whisper)
        .await;
    Mock::given(path("/v1/models"))
        .respond_with(
            wiremock::ResponseTemplate::new(200)
                .set_body_json(serde_json::json!({"data": [{"id": "asr"}]})),
        )
        .mount(&whisper)
        .await;
    Mock::given(path("/v1/chat/completions"))
        .respond_with(chat_reply(&format!("language {language}<asr_text>Open.")))
        .expect(1)
        .mount(&whisper)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let (mut engine, mut rx) = seq_engine_at(&whisper.uri(), dir.path().to_path_buf());
    engine.min_mean_probability = 0.6;
    let segs = feed(&mut engine, &[0.55, 0.55, 0.55, 0.0, 0.0, 0.0]);
    assert!((segs[0].mean_probability - 0.55).abs() < 1e-6);
    engine
        .process_segment(segs.into_iter().next().unwrap())
        .await
        .unwrap();
    (engine.accumulated_text.clone(), drain(&mut rx))
}

#[tokio::test]
async fn test_borderline_segment_is_kept_when_the_model_hears_speech() {
    let (text, _) = borderline_segment("English").await;
    assert!(text.contains("Open"), "{text:?}");
}

#[tokio::test]
async fn test_borderline_segment_is_dropped_when_the_model_hears_none() {
    let (text, events) = borderline_segment("None").await;
    assert!(text.is_empty(), "{text:?}");
    assert!(
        events.iter().any(|e| e.starts_with("SegmentDiscarded")),
        "{events:?}"
    );
}

#[tokio::test]
async fn test_segment_with_no_words_is_reported_as_discarded() {
    let (mut engine, mut rx, _server, _dir) = command_engine("").await;
    let segs = feed(&mut engine, &[0.9, 0.9, 0.9, 0.0, 0.0, 0.0]);
    drain(&mut rx);
    engine
        .process_segment(segs.into_iter().next().unwrap())
        .await
        .unwrap();
    let events = drain(&mut rx);
    assert!(
        events.contains(&"SegmentDiscarded { reason: \"no words heard\" }".into()),
        "{events:?}"
    );
}

async fn command_engine(
    heard: &str,
) -> (
    StreamingEngine,
    mpsc::UnboundedReceiver<StreamingEvent>,
    wiremock::MockServer,
    tempfile::TempDir,
) {
    use wiremock::{matchers::path, Mock, MockServer};
    let whisper = MockServer::start().await;
    Mock::given(path("/v1/audio/transcriptions"))
        .respond_with(transcription(heard))
        .mount(&whisper)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let (mut engine, rx) = seq_engine_at(&whisper.uri(), dir.path().to_path_buf());
    // Never drive the real keyboard from a test.
    engine.typing_mode = TypingMode::None;
    engine.set_commands(crate::commands::VoiceCommands {
        enabled: true,
        enter: vec!["over".into()],
        ..Default::default()
    });
    (engine, rx, whisper, dir)
}

#[tokio::test]
async fn test_command_utterance_is_not_dictation() {
    let (mut engine, mut rx, _server, _dir) = command_engine("Over.").await;
    let segs = feed(&mut engine, &[0.9, 0.9, 0.9, 0.0, 0.0, 0.0]);
    drain(&mut rx);
    engine
        .process_segment(segs.into_iter().next().unwrap())
        .await
        .unwrap();
    assert!(engine.accumulated_text.is_empty(), "a command is not typed");
    let events = drain(&mut rx);
    assert!(
        !events.iter().any(|e| e.starts_with("SegmentCompleted")),
        "a command is never published as dictation: {events:?}"
    );
    assert!(
        events.contains(&"VoiceCommand { name: \"enter\", text: \"Over.\" }".into()),
        "with typing off the command is still published: {events:?}"
    );
}

#[tokio::test]
async fn test_command_word_inside_a_sentence_is_dictation() {
    let (mut engine, mut rx, _server, _dir) = command_engine("It's over now.").await;
    let segs = feed(&mut engine, &[0.9, 0.9, 0.9, 0.0, 0.0, 0.0]);
    drain(&mut rx);
    engine
        .process_segment(segs.into_iter().next().unwrap())
        .await
        .unwrap();
    assert_eq!(engine.accumulated_text.trim(), "It's over now.");
    assert!(drain(&mut rx)
        .iter()
        .any(|e| e.starts_with("SegmentCompleted")));
}

#[tokio::test]
async fn test_literal_types_the_command_word() {
    let (mut engine, mut rx, _server, _dir) = command_engine("Literal over.").await;
    let segs = feed(&mut engine, &[0.9, 0.9, 0.9, 0.0, 0.0, 0.0]);
    drain(&mut rx);
    engine
        .process_segment(segs.into_iter().next().unwrap())
        .await
        .unwrap();
    assert_eq!(engine.accumulated_text.trim(), "over.");
}

fn over_commands(accept_ms: u64) -> crate::commands::VoiceCommands {
    crate::commands::VoiceCommands {
        enabled: true,
        enter: vec!["over".into()],
        accept_ms,
        ..Default::default()
    }
}

#[test]
fn test_ghost_command_partial_is_drawn_in_accept_colour() {
    let dir = tempfile::tempdir().unwrap();
    let (mut engine, lines) = ghost_engine(dir.path());
    engine.set_commands(over_commands(200));
    feed(&mut engine, &[0.9, 0.9, 0.9]); // confirmed speech
    let ghost = engine.ghost.as_mut().unwrap();
    let current = ghost.utterance;
    ghost
        .partial_tx
        .send(Partial::plain(current, Ok("Over.".into())))
        .unwrap();
    ghost
        .partial_tx
        .send(Partial::plain(current, Ok("Over the hill".into())))
        .unwrap();
    engine.ghost_poll_partials();
    assert_eq!(next_cmd(&lines), "F 5 Over.", "whole command is frozen");
    assert_eq!(next_cmd(&lines), "P Over the hill", "dictation is not");
}

#[tokio::test]
async fn test_ghost_accept_flashes_then_clears_without_committing() {
    let dir = tempfile::tempdir().unwrap();
    let (mut engine, lines) = ghost_engine(dir.path());
    engine.set_commands(over_commands(1));
    engine.ghost_accept("Over.").await;
    assert_eq!(next_cmd(&lines), "F 5 Over.");
    assert_eq!(next_cmd(&lines), "X");
    // With no hold, the ghost just goes.
    engine.set_commands(over_commands(0));
    engine.ghost.as_mut().unwrap().showing = true;
    engine.ghost_accept("Over.").await;
    assert_eq!(next_cmd(&lines), "X");
    assert!(lines.try_iter().all(|l| l == "S"), "nothing committed");
}

/// Ghost engine on a fake stream whose finals are committed as is.
async fn live_final_engine(
    dir: &std::path::Path,
    transcriptions: u64,
) -> (
    StreamingEngine,
    std::sync::mpsc::Receiver<String>,
    crate::stream_client::fake::FakeServer,
    wiremock::MockServer,
) {
    use crate::stream_client::fake::{FakeServer, Mode};
    use wiremock::{matchers::path, Mock, MockServer};
    let whisper = MockServer::start().await;
    Mock::given(path("/v1/audio/transcriptions"))
        .respond_with(transcription("from the full transcription."))
        .expect(transcriptions)
        .mount(&whisper)
        .await;
    Mock::given(path("/v1/chat/completions"))
        .respond_with(chat_reply("language English<asr_text>yes"))
        .mount(&whisper)
        .await;
    let server = FakeServer::start(Mode::Normal).await;
    let (mut engine, lines) = ghost_engine_at(dir, &whisper.uri());
    engine.set_continuous(Some(spec_at(&server.url)));
    engine.set_final_correction(false);
    tick_until(&mut engine, stream_up).await;
    (engine, lines, server, whisper)
}

async fn speak_and_finish(
    engine: &mut StreamingEngine,
    server: &crate::stream_client::fake::FakeServer,
    final_text: Option<&str>,
) {
    feed(engine, &[0.9, 0.9, 0.9]);
    ghost_tick(engine).await;
    server.wait_for(|l| l.starts_with("start ")).await;
    let id = server.starts()[0];
    let segs = feed(engine, &[0.9, 0.0, 0.0, 0.0]);
    let finish = async {
        server.wait_for(|l| l == format!("end {id}")).await;
        if let Some(text) = final_text {
            server.say(
                serde_json::json!({"type": "final", "utterance": id, "text": text,
                    "audio_ms": 1000, "decode_ms": 40}),
            );
        }
    };
    let (result, ()) = tokio::join!(
        engine.process_segment(segs.into_iter().next().unwrap()),
        finish
    );
    result.unwrap();
}

#[tokio::test]
async fn test_live_final_is_committed_without_a_second_transcription() {
    let dir = tempfile::tempdir().unwrap();
    let (mut engine, lines, server, _whisper) = live_final_engine(dir.path(), 0).await;
    speak_and_finish(&mut engine, &server, Some("Here is the live final.")).await;
    assert_eq!(
        next_cmd_ticking(&mut engine, &lines).await,
        "C Here is the live final."
    );
}

/// The next commit the addon gets, past the partials it drew.
async fn next_commit(
    engine: &mut StreamingEngine,
    lines: &std::sync::mpsc::Receiver<String>,
) -> String {
    loop {
        let line = next_cmd_ticking(engine, lines).await;
        if !line.starts_with("P ") {
            return line;
        }
    }
}

/// Speak, have the stream push `partial` covering `audio_ms`, end the
/// segment after silence and send the final `final_text` (if any) once the
/// client asks for it. Returns how long processing the segment took.
async fn speak_partial_and_finish(
    engine: &mut StreamingEngine,
    server: &crate::stream_client::fake::FakeServer,
    partial: &str,
    audio_ms: u64,
    final_text: Option<&str>,
) -> Duration {
    feed(engine, &[0.9, 0.9, 0.9]);
    ghost_tick(engine).await;
    server.wait_for(|l| l.starts_with("start ")).await;
    let id = server.starts()[0];
    server.say(
        serde_json::json!({"type": "partial", "utterance": id, "seq": 1,
        "text": partial, "stable_chars": 0, "audio_ms": audio_ms}),
    );
    tick_until(engine, |e| e.ghost.as_ref().unwrap().stream_tail.is_some()).await;
    let segs = feed(engine, &[0.9, 0.0, 0.0, 0.0]);
    let finish = async {
        server.wait_for(|l| l == format!("end {id}")).await;
        if let Some(text) = final_text {
            server.say(
                serde_json::json!({"type": "final", "utterance": id, "text": text,
                    "audio_ms": 1000, "decode_ms": 40}),
            );
        }
    };
    let start = Instant::now();
    let (result, ()) = tokio::join!(
        engine.process_segment(segs.into_iter().next().unwrap()),
        finish
    );
    result.unwrap();
    start.elapsed()
}

/// `final_from_partial = covered`: a last partial that decoded the audio up
/// to the end of speech is committed without its final (none is sent here,
/// which would otherwise mean the 1.5 s timeout and a full transcription).
#[tokio::test]
async fn test_a_covering_partial_is_committed_without_its_final() {
    let dir = tempfile::tempdir().unwrap();
    let (mut engine, lines, server, _whisper) = live_final_engine(dir.path(), 0).await;
    engine.set_final_from_partial(crate::config::FinalFromPartial::Covered);
    let took =
        speak_partial_and_finish(&mut engine, &server, "Here is the partial.", 60_000, None).await;
    assert_eq!(
        next_commit(&mut engine, &lines).await,
        "C Here is the partial."
    );
    assert_eq!(engine.final_by, Some("partial"));
    assert!(took < Duration::from_millis(1000), "{took:?}");
}

/// A partial short of the end of speech: the final is awaited, as before.
#[tokio::test]
async fn test_a_short_partial_waits_for_the_final() {
    let dir = tempfile::tempdir().unwrap();
    let (mut engine, lines, server, _whisper) = live_final_engine(dir.path(), 0).await;
    engine.set_final_from_partial(crate::config::FinalFromPartial::Covered);
    speak_partial_and_finish(
        &mut engine,
        &server,
        "Here is the",
        0,
        Some("Here is the live final."),
    )
    .await;
    assert_eq!(
        next_commit(&mut engine, &lines).await,
        "C Here is the live final."
    );
    assert_eq!(engine.final_by, Some("final"));
}

#[test]
fn test_final_from_partial_needs_coverage() {
    use crate::config::FinalFromPartial as F;
    let dir = tempfile::tempdir().unwrap();
    let (mut engine, _lines) = ghost_engine(dir.path());
    let tail = |audio_ms, lag_ms, text: &str| super::ghost::StreamTail {
        id: 7,
        utterance: 0,
        text: text.into(),
        audio_ms,
        lag_ms,
    };
    let text = "That is the whole thing.";
    let mut check = |mode, t: super::ghost::StreamTail, id, waited| {
        engine.set_final_from_partial(mode);
        engine.ghost.as_mut().unwrap().stream_tail = Some(t);
        engine
            .final_from_partial(id, 3000, waited)
            .map(|(_, how)| how)
    };
    assert_eq!(check(F::Off, tail(3100, 20, text), 7, 700), None);
    assert_eq!(
        check(F::Covered, tail(3000, 20, text), 7, 700),
        Some("decoded to the end of speech")
    );
    // Stopped changing before the end: only `settled` trusts that, and
    // only when the stream kept pace and had time to decode the end.
    assert_eq!(check(F::Covered, tail(2800, 20, text), 7, 700), None);
    assert_eq!(
        check(F::Settled, tail(2800, 20, text), 7, 700),
        Some("unchanged to the end of speech")
    );
    assert_eq!(check(F::Settled, tail(2800, 500, text), 7, 700), None);
    assert_eq!(check(F::Settled, tail(2800, 20, text), 7, 200), None);
    // Another stream utterance or a filtered silence artifact is rejected.
    assert_eq!(check(F::Covered, tail(3100, 20, text), 8, 700), None);
    assert_eq!(
        check(F::Covered, tail(3100, 20, "Thank you."), 7, 700),
        None
    );
    // Short results require full coverage (not `Settled` lag estimate) and
    // are still verified by the in-memory no-speech check before commit.
    assert_eq!(check(F::Settled, tail(2800, 20, "Okay."), 7, 700), None);
    assert_eq!(
        check(F::Covered, tail(3100, 20, "Okay."), 7, 700),
        Some("decoded to the end of speech")
    );
}

#[tokio::test]
async fn test_short_live_final_uses_no_speech_check_without_full_retranscription() {
    use crate::stream_client::fake::{FakeServer, Mode};
    use wiremock::{matchers::path, Mock, MockServer};
    let dir = tempfile::tempdir().unwrap();
    let whisper = MockServer::start().await;
    // Expect 0 full HTTP /v1/audio/transcriptions calls; verification happens
    // via /v1/chat/completions in-memory instead.
    Mock::given(path("/v1/audio/transcriptions"))
        .respond_with(transcription("from the full transcription."))
        .expect(0)
        .mount(&whisper)
        .await;
    Mock::given(path("/v1/models"))
        .respond_with(
            wiremock::ResponseTemplate::new(200)
                .set_body_json(serde_json::json!({"data": [{"id": "qwen-asr"}]})),
        )
        .mount(&whisper)
        .await;
    Mock::given(path("/v1/chat/completions"))
        .respond_with(
            wiremock::ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "choices": [{"message": {"content": "language None<asr_text>"}}]
            })),
        )
        .expect(1)
        .mount(&whisper)
        .await;
    let server = FakeServer::start(Mode::Normal).await;
    let (mut engine, lines) = ghost_engine_at(dir.path(), &whisper.uri());
    engine.set_continuous(Some(spec_at(&server.url)));
    engine.set_final_correction(false);
    tick_until(&mut engine, stream_up).await;

    feed(&mut engine, &[0.55, 0.55, 0.55]);
    ghost_tick(&mut engine).await;
    server.wait_for(|l| l.starts_with("start ")).await;
    let id = server.starts()[0];
    let segs = feed(&mut engine, &[0.55, 0.0, 0.0, 0.0]);
    let finish = async {
        server.wait_for(|l| l == format!("end {id}")).await;
        server.say(serde_json::json!({
            "type": "final",
            "utterance": id,
            "text": "Okay.",
            "audio_ms": 1000,
            "decode_ms": 40
        }));
    };
    let (result, ()) = tokio::join!(
        engine.process_segment(segs.into_iter().next().unwrap()),
        finish
    );
    result.unwrap();
    assert!(
        lines.try_iter().all(|l| !l.starts_with("C ")),
        "no-speech short final must be dropped without committing"
    );
}

#[tokio::test]
async fn test_missing_live_final_falls_back_to_the_full_transcription() {
    let dir = tempfile::tempdir().unwrap();
    let (mut engine, lines, server, _whisper) = live_final_engine(dir.path(), 1).await;
    speak_and_finish(&mut engine, &server, None).await;
    assert_eq!(
        next_cmd_ticking(&mut engine, &lines).await,
        "C from the full transcription."
    );
}

fn window_a() -> Option<String> {
    Some("0xa".into())
}

fn window_b() -> Option<String> {
    Some("0xb".into())
}

#[test]
fn test_scratch_deletes_utterances_newest_first_in_their_window() {
    use crate::commands::Command;
    let dir = tempfile::tempdir().unwrap();
    let (mut engine, _rx) = seq_engine_at("http://127.0.0.1:9", dir.path().to_path_buf());
    engine.focus_probe = window_a;
    engine.accumulated_text = "first".into();
    engine.note_typed(5, 0);
    engine.accumulated_text = "first second".into();
    engine.note_typed(7, 5);

    let cut = engine.delete_cut(&Command::Undo).unwrap();
    assert_eq!(
        &engine.accumulated_text[cut..],
        " second",
        "the newest utterance, with its space"
    );
    engine.forget_typed_after(cut);
    assert_eq!(engine.accumulated_text, "first");
    assert_eq!(engine.delete_cut(&Command::Undo), Ok(0));

    // Never into another window.
    engine.focus_probe = window_b;
    assert!(engine.delete_cut(&Command::Undo).is_err());
    engine.focus_probe = || None;
    assert!(
        engine.delete_cut(&Command::Undo).is_err(),
        "unknown focus is not trusted"
    );

    // Typing into another window starts a new history there.
    engine.focus_probe = window_b;
    engine.note_typed(3, 5);
    assert_eq!(engine.undo_marks.len(), 1);
}

#[test]
fn test_nothing_to_scratch_is_reported() {
    use crate::commands::Command;
    let dir = tempfile::tempdir().unwrap();
    let (mut engine, mut rx) = seq_engine_at("http://127.0.0.1:9", dir.path().to_path_buf());
    engine.focus_probe = window_a;
    engine.typing_mode = TypingMode::Wtype;
    engine.delete_typed(&Command::Undo, "Scratch that.");
    assert!(drain(&mut rx).contains(&"SegmentDiscarded { reason: \"nothing to delete\" }".into()));
    engine.accumulated_text = "x".repeat(1001);
    engine.note_typed(1001, 0);
    assert_eq!(engine.delete_cut(&Command::Undo), Err("too long to delete"));
}

#[test]
fn test_back_deletes_words_across_utterances_but_not_before_them() {
    use crate::commands::Command;
    let dir = tempfile::tempdir().unwrap();
    let (mut engine, _rx) = seq_engine_at("http://127.0.0.1:9", dir.path().to_path_buf());
    engine.focus_probe = window_a;
    // "Earlier" was typed before the remembered utterances (e.g. before an Enter).
    engine.accumulated_text = "Earlier one two".into();
    engine.note_typed(8, 7);
    engine.accumulated_text = "Earlier one two three four".into();
    engine.note_typed(11, 15);

    let cut = engine.delete_cut(&Command::Back(3)).unwrap();
    assert_eq!(&engine.accumulated_text[cut..], " two three four");
    engine.forget_typed_after(cut);
    assert_eq!(engine.accumulated_text, "Earlier one");
    assert_eq!(
        engine.undo_marks.len(),
        1,
        "the emptied utterance is forgotten"
    );
    assert_eq!(engine.undo_marks[0].chars, 4, "the cut one keeps its rest");

    // More words than were dictated stops at the first remembered utterance.
    let cut = engine.delete_cut(&Command::Back(10)).unwrap();
    assert_eq!(&engine.accumulated_text[..cut], "Earlier");
    engine.forget_typed_after(cut);
    assert!(engine.undo_marks.is_empty());
    assert_eq!(
        engine.delete_cut(&Command::Back(1)),
        Err("nothing to delete")
    );
}

#[test]
fn test_backtrack_deletes_the_last_sentence() {
    use crate::commands::Command;
    let dir = tempfile::tempdir().unwrap();
    let (mut engine, _rx) = seq_engine_at("http://127.0.0.1:9", dir.path().to_path_buf());
    engine.focus_probe = window_a;
    engine.accumulated_text = "Hello there. How are you?".into();
    engine.note_typed(25, 0);
    let cut = engine.delete_cut(&Command::Backtrack).unwrap();
    assert_eq!(&engine.accumulated_text[cut..], " How are you?");
    engine.forget_typed_after(cut);
    let cut = engine.delete_cut(&Command::Backtrack).unwrap();
    assert_eq!(cut, 0, "no sentence before it: everything dictated goes");
}

#[test]
fn test_cut_helpers() {
    assert_eq!(cut_words("a bb ccc", 0, 1), 4);
    assert_eq!(cut_words("a bb ccc ", 0, 2), 1);
    assert_eq!(cut_words("a bb ccc", 0, 9), 0);
    assert_eq!(cut_words("keep a bb", 4, 5), 4);
    assert_eq!(cut_sentence("One. Two! Three", 0), 9);
    assert_eq!(cut_sentence("One. Two!  ", 0), 4);
    assert_eq!(cut_sentence("Wait… what", 0), "Wait…".len());
    assert_eq!(cut_sentence("Earlier. new words", 8), 8);
}

async fn run_one(
    engine: &mut StreamingEngine,
    rx: &mut mpsc::UnboundedReceiver<StreamingEvent>,
) -> Vec<String> {
    let segs = feed(engine, &[0.9, 0.9, 0.9, 0.0, 0.0, 0.0]);
    let mut events = drain(rx);
    engine
        .process_segment(segs.into_iter().next().unwrap())
        .await
        .unwrap();
    events.extend(drain(rx));
    events
}

#[tokio::test]
async fn test_wake_phrase_enters_standby_and_marks_it() {
    let (mut engine, mut rx, _server, dir) = command_engine("Ears VAD.").await;
    engine.set_commands(crate::commands::VoiceCommands {
        enabled: true,
        ..Default::default()
    });
    let marker = dir.path().join("vad.standby");
    std::fs::write(&marker, b"").unwrap();
    engine.set_standby_marker(marker.clone());
    assert!(!marker.exists(), "a stale marker is removed");

    let events = run_one(&mut engine, &mut rx).await;
    assert!(engine.is_standby());
    assert!(marker.exists());
    assert!(engine.accumulated_text.is_empty());
    assert!(
        events.contains(&"VoiceCommand { name: \"standby\", text: \"Ears VAD.\" }".into()),
        "{events:?}"
    );

    // Said again in standby, it resumes, and that switch is published.
    let events = run_one(&mut engine, &mut rx).await;
    assert!(!engine.is_standby());
    assert!(!marker.exists());
    assert!(
        events.contains(&"VoiceCommand { name: \"resume\", text: \"Ears VAD.\" }".into()),
        "{events:?}"
    );
    assert!(
        !events.iter().any(|e| e.starts_with("Speech")),
        "standby speech is not announced: {events:?}"
    );
}

#[tokio::test]
async fn test_standby_types_and_publishes_nothing() {
    let (mut engine, mut rx, _server, _dir) = command_engine("Over.").await;
    engine.mode = crate::vad_mode::Mode::Standby;
    let events = run_one(&mut engine, &mut rx).await;
    assert!(engine.is_standby());
    assert!(engine.accumulated_text.is_empty());
    assert!(
        events.is_empty(),
        "no cues, commands or text in standby: {events:?}"
    );
}

#[tokio::test]
async fn test_audio_wake_detector_skips_transcription_in_standby() {
    use wiremock::{matchers::path, Mock, MockServer};
    struct Model(crate::wake::AudioVerdict);
    impl crate::wake::WakeDetector for Model {
        fn check_audio(&mut self, _: &[f32]) -> crate::wake::AudioVerdict {
            self.0
        }
    }
    let whisper = MockServer::start().await;
    Mock::given(path("/v1/audio/transcriptions"))
        .respond_with(transcription("Hello."))
        .expect(0)
        .mount(&whisper)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let (mut engine, mut rx) = seq_engine_at(&whisper.uri(), dir.path().to_path_buf());
    engine.typing_mode = TypingMode::None;
    engine.mode = crate::vad_mode::Mode::Standby;
    engine.set_wake(Box::new(Model(crate::wake::AudioVerdict::NotWake)));
    assert!(run_one(&mut engine, &mut rx).await.is_empty());
    engine.set_wake(Box::new(Model(crate::wake::AudioVerdict::Wake(
        crate::wake::Wake::Toggle,
    ))));
    let events = run_one(&mut engine, &mut rx).await;
    assert!(!engine.is_standby());
    assert!(
        events.contains(&"VoiceCommand { name: \"resume\", text: \"\" }".into()),
        "{events:?}"
    );
}

#[tokio::test]
async fn test_ears_off_and_on_switch_one_way_and_are_never_typed() {
    let enabled = crate::commands::VoiceCommands {
        enabled: true,
        ..Default::default()
    };
    let (mut engine, mut rx, _server, _dir) = command_engine("Ears off.").await;
    engine.set_commands(enabled.clone());
    run_one(&mut engine, &mut rx).await;
    assert!(engine.is_standby());
    let events = run_one(&mut engine, &mut rx).await;
    assert!(engine.is_standby(), "off again stays off");
    assert!(events.is_empty(), "{events:?}");

    let (mut engine, mut rx, _server, _dir) = command_engine("Ears on.").await;
    engine.set_commands(enabled);
    let events = run_one(&mut engine, &mut rx).await;
    assert!(!engine.is_standby(), "on while typing stays on");
    assert!(engine.accumulated_text.is_empty(), "and is not typed");
    assert!(
        !events.iter().any(|e| e.starts_with("SegmentCompleted")),
        "{events:?}"
    );
    engine.mode = crate::vad_mode::Mode::Standby;
    run_one(&mut engine, &mut rx).await;
    assert!(!engine.is_standby());
}

#[tokio::test]
async fn test_a_language_you_dont_dictate_in_stands_by() {
    let swedish = "Jag tänkte att vi kunde gå och handla mat senare.";
    let (mut engine, mut rx, _server, _dir) = command_engine(swedish).await;
    engine.set_commands(crate::commands::VoiceCommands {
        enabled: true,
        sleep_on_language: vec!["sv".into()],
        ..Default::default()
    });
    let events = run_one(&mut engine, &mut rx).await;
    assert!(engine.is_standby());
    assert!(engine.accumulated_text.is_empty(), "and is not typed");
    assert!(
        events.contains(&format!(
            "VoiceCommand {{ name: \"standby\", text: {swedish:?} }}"
        )),
        "{events:?}"
    );

    // Without the setting it is dictation like any other.
    let (mut engine, mut rx, _server, _dir) = command_engine(swedish).await;
    engine.set_commands(crate::commands::VoiceCommands {
        enabled: true,
        ..Default::default()
    });
    run_one(&mut engine, &mut rx).await;
    assert!(!engine.is_standby());
}

#[tokio::test]
async fn test_over_and_out_sends_and_stands_by() {
    let (mut engine, mut rx, _server, _dir) = command_engine("Over and out.").await;
    let events = run_one(&mut engine, &mut rx).await;
    assert!(engine.is_standby());
    assert!(engine.accumulated_text.is_empty(), "it is not typed");
    let sent = events
        .iter()
        .position(|e| e == "VoiceCommand { name: \"sign_off\", text: \"Over and out.\" }");
    let standby = events
        .iter()
        .position(|e| e == "VoiceCommand { name: \"standby\", text: \"Over and out.\" }");
    assert!(
        sent.is_some() && sent < standby,
        "Enter, then standby: {events:?}"
    );
}

/// `[commands.run]` with one prefix entry, "hey friend", whose program
/// writes its arguments to `out`.
fn recording_run_commands(out: &std::path::Path, enabled: bool) -> crate::commands::VoiceCommands {
    let script = format!("printf '%s\\n' \"$@\" > {}", out.display());
    let toml = format!(
        "enabled = {enabled}\n[run.friend-wake]\ncommand = [\"sh\", \"-c\", {script:?}, \"sh\", \"wake\"]\n"
    );
    toml::from_str(&toml).unwrap()
}

/// Lines `out` gets once the detached program has written it.
async fn ran_with(out: &std::path::Path) -> Vec<String> {
    for _ in 0..200 {
        if let Ok(text) = std::fs::read_to_string(out) {
            if text.ends_with('\n') {
                return text.lines().map(String::from).collect();
            }
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the run command never ran");
}

#[tokio::test]
async fn test_run_command_with_typing_off_runs_and_is_only_published() {
    let (mut engine, mut rx, _server, dir) = command_engine("Hey, friend, how are you?").await;
    let out = dir.path().join("argv");
    // Commands off as in a stock config: run commands still work.
    engine.set_commands(recording_run_commands(&out, false));
    let events = run_one(&mut engine, &mut rx).await;
    assert_eq!(ran_with(&out).await, ["wake", "--say", "how are you?"]);
    assert!(engine.accumulated_text.is_empty(), "never typed");
    assert!(
        events.contains(
            &"VoiceCommand { name: \"friend-wake\", text: \"Hey, friend, how are you?\" }".into()
        ),
        "{events:?}"
    );
    assert!(
        !events
            .iter()
            .any(|e| e.starts_with("SegmentCompleted") || e.starts_with("TranscriptUpdate")),
        "never delivered as text: {events:?}"
    );
}

#[tokio::test]
async fn test_run_phrase_inside_a_sentence_is_dictation() {
    let (mut engine, mut rx, _server, dir) = command_engine("My friend said hey friend.").await;
    let out = dir.path().join("argv");
    engine.set_commands(recording_run_commands(&out, true));
    let events = run_one(&mut engine, &mut rx).await;
    assert!(events.iter().any(|e| e.starts_with("SegmentCompleted")));
    assert!(!events.iter().any(|e| e.starts_with("VoiceCommand")));
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(!out.exists(), "nothing ran");
}

#[tokio::test]
async fn test_run_command_works_in_standby_without_resuming() {
    let (mut engine, mut rx, _server, dir) = command_engine("Hey friend.").await;
    let out = dir.path().join("argv");
    engine.set_commands(recording_run_commands(&out, true));
    engine.mode = crate::vad_mode::Mode::Standby;
    let events = run_one(&mut engine, &mut rx).await;
    assert_eq!(ran_with(&out).await, ["wake"]);
    assert!(engine.is_standby(), "standby is kept");
    assert_eq!(
        events,
        ["VoiceCommand { name: \"friend-wake\", text: \"Hey friend.\" }"],
        "only the command is published in standby"
    );
}

#[tokio::test]
async fn test_run_command_with_typing_on_flashes_accept_and_types_nothing() {
    use wiremock::{matchers::path, Mock, MockServer};
    let whisper = MockServer::start().await;
    Mock::given(path("/v1/audio/transcriptions"))
        .respond_with(transcription("Hey friend."))
        .mount(&whisper)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let (mut engine, lines) = ghost_engine_at(dir.path(), &whisper.uri());
    let (tx, mut rx) = mpsc::unbounded_channel();
    engine.set_event_sender(tx);
    let out = dir.path().join("argv");
    let mut commands = recording_run_commands(&out, false);
    commands.accept_ms = 1;
    engine.set_commands(commands);
    let events = run_one(&mut engine, &mut rx).await;
    assert_eq!(ran_with(&out).await, ["wake"]);
    let sent: Vec<String> = lines.try_iter().filter(|l| l != "S").collect();
    assert!(
        sent.contains(&"F 11 Hey friend.".into()),
        "accept colour: {sent:?}"
    );
    assert!(
        !sent.iter().any(|l| l.starts_with('C')),
        "nothing committed: {sent:?}"
    );
    assert!(engine.accumulated_text.is_empty());
    assert!(
        events.contains(&"VoiceCommand { name: \"friend-wake\", text: \"Hey friend.\" }".into()),
        "{events:?}"
    );
}

#[test]
fn test_run_command_partial_is_frozen_or_withheld_from_the_claimant() {
    let dir = tempfile::tempdir().unwrap();
    let (mut engine, lines) = ghost_engine(dir.path());
    engine.set_commands(Default::default());
    feed(&mut engine, &[0.9, 0.9, 0.9]); // confirmed speech
    let ghost = engine.ghost.as_mut().unwrap();
    let current = ghost.utterance;
    ghost
        .partial_tx
        .send(Partial::plain(current, Ok("Hey friend, how".into())))
        .unwrap();
    engine.ghost_poll_partials();
    assert_eq!(
        next_cmd(&lines),
        "F 15 Hey friend, how",
        "drawn as a command"
    );

    // Claimed: the claimant gets partials, but not a run command's words.
    let (tx, mut rx) = mpsc::unbounded_channel();
    engine.set_event_sender(tx);
    engine.typing_mode = TypingMode::None;
    engine.set_claimed(true);
    let ghost = engine.ghost.as_mut().unwrap();
    for text in ["Hey friend", "Hello there"] {
        ghost
            .partial_tx
            .send(Partial::plain(current, Ok(text.into())))
            .unwrap();
    }
    engine.ghost_poll_partials();
    assert_eq!(
        drain(&mut rx),
        ["Partial { text: \"Hello there\", settled: 0 }"],
        "run command partial withheld"
    );
}

#[tokio::test]
async fn test_run_command_with_resume_runs_and_leaves_standby() {
    let (mut engine, mut rx, _server, dir) = command_engine("Centurion.").await;
    let out = dir.path().join("argv");
    let script = format!("printf '%s\\n' \"$@\" > {}", out.display());
    let toml = format!(
        "enabled = true\n[run.centurion]\nphrases = [\"centurion\"]\nresume = true\n\
         command = [\"sh\", \"-c\", {script:?}, \"sh\", \"stick\", \"centurion\"]\n"
    );
    engine.set_commands(toml::from_str(&toml).unwrap());
    engine.mode = crate::vad_mode::Mode::Standby;
    let events = run_one(&mut engine, &mut rx).await;
    assert_eq!(ran_with(&out).await, ["stick", "centurion"]);
    assert!(!engine.is_standby(), "resume = true leaves standby");
    assert!(
        events.contains(&"VoiceCommand { name: \"resume\", text: \"Centurion.\" }".into()),
        "{events:?}"
    );
}

#[tokio::test]
async fn test_resume_run_command_outranks_a_wake_phrase() {
    // "ears on" is a built-in wake phrase; a resume run command on it
    // still runs, and ears is on afterwards.
    let (mut engine, mut rx, _server, dir) = command_engine("Ears on.").await;
    let out = dir.path().join("argv");
    let script = format!("printf '%s\\n' \"$@\" > {}", out.display());
    let toml = format!(
        "enabled = true\n[run.regular]\nphrases = [\"ears on\"]\nresume = true\n\
         command = [\"sh\", \"-c\", {script:?}, \"sh\", \"cursor\"]\n"
    );
    engine.set_commands(toml::from_str(&toml).unwrap());
    engine.mode = crate::vad_mode::Mode::Standby;
    run_one(&mut engine, &mut rx).await;
    assert_eq!(ran_with(&out).await, ["cursor"]);
    assert!(!engine.is_standby());
    // Said while typing, it runs too, and typing stays on.
    std::fs::remove_file(&out).unwrap();
    run_one(&mut engine, &mut rx).await;
    assert_eq!(ran_with(&out).await, ["cursor"]);
    assert!(!engine.is_standby());
}

#[tokio::test]
async fn test_silent_stream_is_reconnected_after_a_missing_final() {
    let dir = tempfile::tempdir().unwrap();
    let (mut engine, lines, server, _whisper) = live_final_engine(dir.path(), 1).await;
    let monitor = crate::health::HealthMonitor::start(dir.path()).unwrap();
    let health = monitor.health();
    engine.set_health(health.clone());
    ghost_tick(&mut engine).await;
    assert_eq!(health.asr_stream_status(), crate::health::StreamStatus::Up);
    speak_and_finish(&mut engine, &server, None).await;
    // Nothing came back for the whole wait: the socket is not trusted.
    assert!(!stream_up(&engine));
    assert_eq!(
        next_cmd_ticking(&mut engine, &lines).await,
        "C from the full transcription."
    );
    tick_until(&mut engine, stream_up).await;
    assert_eq!(health.asr_stream_status(), crate::health::StreamStatus::Up);
    assert_eq!(
        health.snapshot().asr.state,
        crate::health::AsrState::Ok,
        "the full transcription and the new stream both reached the server"
    );
}

#[tokio::test]
async fn test_server_without_stream_endpoint_is_asked_again_later() {
    use wiremock::{matchers::path, Mock, MockServer};
    let server = MockServer::start().await;
    Mock::given(path("/v1/chat/completions"))
        .respond_with(chat_reply("over http"))
        .mount(&server)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let (mut engine, _lines) = ghost_engine(dir.path());
    engine.set_continuous(Some(spec_at(&server.uri())));
    let unsupported = |e: &StreamingEngine| {
        matches!(
            e.ghost.as_ref().unwrap().stream,
            StreamLink::Unsupported { .. }
        )
    };
    tick_until(&mut engine, unsupported).await;
    // Not before the retry time...
    ghost_tick(&mut engine).await;
    assert!(unsupported(&engine));
    // ...but once it has passed, the stream is tried again.
    engine.ghost.as_mut().unwrap().stream = StreamLink::Unsupported {
        retry_at: Instant::now(),
    };
    engine.ghost_stream_link();
    assert!(matches!(
        engine.ghost.as_ref().unwrap().stream,
        StreamLink::Connecting(_)
    ));
    tick_until(&mut engine, unsupported).await;
}

#[test]
fn test_stream_reconnect_backoff_doubles_to_thirty_seconds() {
    use super::ghost::stream_backoff;
    let secs: Vec<u64> = (1..=8).map(|n| stream_backoff(n).as_secs()).collect();
    assert_eq!(secs, vec![1, 2, 4, 8, 16, 30, 30, 30]);
    assert_eq!(stream_backoff(u32::MAX), Duration::from_secs(30));
}

/// Let the next connect attempt go now instead of after its backoff.
fn retry_stream_now(engine: &mut StreamingEngine) {
    let ghost = engine.ghost.as_mut().unwrap();
    if let StreamLink::Down { retry_at } = &mut ghost.stream {
        *retry_at = Some(Instant::now());
    }
}

/// What `process_audio` does for the stream in every mode, then a moment
/// for the socket tasks to run.
async fn link_tick(engine: &mut StreamingEngine) {
    engine.ghost_stream_link();
    tokio::time::sleep(Duration::from_millis(5)).await;
}

async fn link_until(engine: &mut StreamingEngine, done: impl Fn(&StreamingEngine) -> bool) {
    for _ in 0..400 {
        if done(engine) {
            return;
        }
        link_tick(engine).await;
    }
    panic!("condition never held");
}

fn stream_down(engine: &StreamingEngine) -> bool {
    matches!(
        engine.ghost.as_ref().unwrap().stream,
        StreamLink::Down { retry_at: Some(_) }
    )
}

#[tokio::test]
async fn test_lost_stream_reconnects_with_backoff_even_in_standby() {
    use crate::stream_client::fake::{FakeServer, Mode};
    let server = FakeServer::start(Mode::Normal).await;
    let dir = tempfile::tempdir().unwrap();
    let (mut engine, _lines) = ghost_engine(dir.path());
    let monitor = crate::health::HealthMonitor::start(dir.path()).unwrap();
    let health = monitor.health();
    engine.set_health(health.clone());
    engine.set_continuous(Some(spec_at(&server.url)));
    link_until(&mut engine, stream_up).await;
    // Standing by, nothing is fed to the stream and nothing reads its
    // events: only the per-frame link upkeep can notice the loss.
    engine.mode = crate::vad_mode::Mode::Standby;

    // The server restarts: the connection closes, new ones fail.
    server.set_down(true);
    link_until(&mut engine, stream_down).await;
    let ghost = engine.ghost.as_ref().unwrap();
    assert_eq!(ghost.stream_failures, 1);
    assert!(ghost.stream_down_since.is_some());
    let StreamLink::Down {
        retry_at: Some(retry_at),
    } = ghost.stream
    else {
        unreachable!()
    };
    let wait = retry_at.saturating_duration_since(Instant::now());
    assert!(wait > Duration::from_millis(500) && wait <= Duration::from_secs(1));
    assert_eq!(
        health.asr_stream_status(),
        crate::health::StreamStatus::Down
    );

    // Each failed attempt doubles the wait.
    retry_stream_now(&mut engine);
    link_tick(&mut engine).await;
    assert!(matches!(
        engine.ghost.as_ref().unwrap().stream,
        StreamLink::Connecting(_)
    ));
    link_until(&mut engine, |e| {
        e.ghost.as_ref().unwrap().stream_failures == 2
    })
    .await;
    let StreamLink::Down {
        retry_at: Some(retry_at),
    } = engine.ghost.as_ref().unwrap().stream
    else {
        panic!("a failed reconnect leaves the stream down");
    };
    let wait = retry_at.saturating_duration_since(Instant::now());
    assert!(wait > Duration::from_millis(1500) && wait <= Duration::from_secs(2));

    // Not before its time...
    link_tick(&mut engine).await;
    assert!(stream_down(&engine));
    // ...and once the server is back, the next attempt gets it.
    server.set_down(false);
    retry_stream_now(&mut engine);
    link_until(&mut engine, stream_up).await;
    let ghost = engine.ghost.as_ref().unwrap();
    assert_eq!(ghost.stream_failures, 0, "backoff reset on success");
    assert!(ghost.stream_down_since.is_none());
    assert_eq!(health.asr_stream_status(), crate::health::StreamStatus::Up);
}

#[tokio::test]
async fn test_utterance_in_flight_finishes_per_tick_and_the_next_streams_again() {
    use crate::stream_client::fake::{FakeServer, Mode};
    use wiremock::{matchers::path, Mock, MockServer};
    let http = MockServer::start().await;
    Mock::given(path("/v1/chat/completions"))
        .respond_with(chat_reply(" then http"))
        .mount(&http)
        .await;
    Mock::given(path("/v1/audio/transcriptions"))
        .respond_with(transcription("streamed words then http."))
        .mount(&http)
        .await;
    let server = FakeServer::start_with_http(Mode::Normal, Some(*http.address())).await;
    let dir = tempfile::tempdir().unwrap();
    let (mut engine, lines) = ghost_engine_at(dir.path(), &server.url);
    engine.set_continuous(Some(spec_at(&server.url)));
    tick_until(&mut engine, stream_up).await;

    feed(&mut engine, &[0.9; 24]);
    ghost_tick(&mut engine).await;
    server.wait_for(|l| l.starts_with("start ")).await;
    let first = server.starts()[0];
    server.say(stream_partial(first, "streamed words so far", 14));
    assert_eq!(
        next_cmd_ticking(&mut engine, &lines).await,
        "F 14 streamed words so far"
    );

    // Lost mid-utterance; the server is back at once, and the reconnect
    // comes up while the utterance is still going.
    server.drop_connections();
    assert_eq!(
        next_cmd_ticking(&mut engine, &lines).await,
        "F 14 streamed words then http"
    );
    retry_stream_now(&mut engine);
    tick_until(&mut engine, stream_up).await;
    feed(&mut engine, &[0.9; 4]);
    for _ in 0..10 {
        ghost_tick(&mut engine).await;
    }
    // The utterance in flight is not moved onto the new connection.
    assert_eq!(server.starts(), vec![first]);

    let segs = feed(&mut engine, &[0.0, 0.0, 0.0]);
    engine
        .process_segment(segs.into_iter().next().unwrap())
        .await
        .unwrap();
    let commits: Vec<String> = lines.try_iter().filter(|l| l.starts_with("C ")).collect();
    assert_eq!(commits, vec!["C streamed words then http."]);

    // The next utterance streams again, on the new connection.
    feed(&mut engine, &[0.9, 0.9, 0.9]);
    ghost_tick(&mut engine).await;
    server
        .wait_for(|l| l.starts_with("start ") && !l.contains(&format!(":{first},")))
        .await;
    let second = server.starts()[1];
    assert!(second > first);
    server.say(stream_partial(second, "back on the stream", 0));
    assert_eq!(
        next_cmd_ticking(&mut engine, &lines).await,
        "P  back on the stream",
        "spaced after the committed utterance"
    );
}

#[test]
fn test_shell_prompt_picks_bash_per_utterance() {
    let (mut engine, _rx) = seq_engine();
    engine.typing_mode = TypingMode::Wtype;
    engine.set_shell_grammar(Some("root ::= body".to_string()));
    engine.shell_probe = || true;
    feed(&mut engine, &[0.9]);
    assert_eq!(engine.guided_grammar.as_deref(), Some("root ::= body"));
    feed(&mut engine, &[0.0, 0.0, 0.0, 0.0]);

    engine.shell_probe = || false;
    feed(&mut engine, &[0.9]);
    assert_eq!(engine.guided_grammar, None);
    feed(&mut engine, &[0.0, 0.0, 0.0, 0.0]);

    // Standing by, the wake phrase must stay hearable: no grammar.
    engine.shell_probe = || true;
    engine.mode = crate::vad_mode::Mode::Standby;
    feed(&mut engine, &[0.9]);
    assert_eq!(engine.guided_grammar, None);
    feed(&mut engine, &[0.0, 0.0, 0.0, 0.0]);
    engine.mode = crate::vad_mode::Mode::Dictation;

    // A configured grammar (bash_mode) holds everywhere.
    engine.shell_probe = || false;
    engine.set_guided_grammar(Some("root ::= always".to_string()));
    feed(&mut engine, &[0.9]);
    assert_eq!(engine.guided_grammar.as_deref(), Some("root ::= always"));
    feed(&mut engine, &[0.0, 0.0, 0.0, 0.0]);
    // Settings that turn it off hand back to the shell probe.
    engine.set_guided_grammar(None);
    feed(&mut engine, &[0.9]);
    assert_eq!(engine.guided_grammar, None);
}

#[tokio::test]
async fn test_ghost_stream_sends_the_shell_grammar_and_cleans_partials() {
    use crate::stream_client::fake::{FakeServer, Mode};
    let server = FakeServer::start(Mode::Normal).await;
    let dir = tempfile::tempdir().unwrap();
    let (mut engine, lines) = ghost_engine(dir.path());
    engine.set_continuous(Some(spec_at(&server.url)));
    engine.set_shell_grammar(Some("root ::= body".to_string()));
    engine.shell_probe = || true;
    tick_until(&mut engine, stream_up).await;

    feed(&mut engine, &[0.9, 0.9, 0.9]);
    ghost_tick(&mut engine).await;
    let start = server.wait_for(|l| l.starts_with("start ")).await;
    assert!(start.contains(r#""grammar":"root ::= body""#), "{start}");
    let id = server.starts()[0];
    server.say(stream_partial(id, "ls dash la.", 2));
    assert_eq!(next_cmd_ticking(&mut engine, &lines).await, "F 2 ls -la");
}

#[tokio::test]
async fn test_request_wake_switches_standby_like_the_phrases() {
    let (mut engine, _rx, _server, dir) = command_engine("unused").await;
    let marker = dir.path().join("vad.standby");
    engine.set_standby_marker(marker.clone());

    engine.request_wake(crate::wake::Wake::Off);
    assert!(engine.is_standby());
    assert!(marker.exists());

    engine.request_wake(crate::wake::Wake::Off);
    assert!(engine.is_standby(), "standing by again stays in standby");

    engine.request_wake(crate::wake::Wake::On);
    assert!(!engine.is_standby());
    assert!(!marker.exists());

    engine.request_wake(crate::wake::Wake::Toggle);
    assert!(engine.is_standby());
}

// --- Modes: the files and switches each transition leaves behind ----------
//
// Captured from `main` before modes became one value (`crate::vad_mode`), so
// that the refactor is checked against what ears did, not what it should do.
// Only the last three rows changed with it: they were two modes at once.

/// Marker files other programs read (haios-ears-led, ears-motion, ears
/// prompt), in the order they are listed.
const MODE_MARKERS: [&str; 3] = ["vad.standby", "vad.command", "vad.vision"];

fn markers_in(dir: &std::path::Path) -> Vec<&'static str> {
    MODE_MARKERS
        .into_iter()
        .filter(|m| dir.join(m).exists())
        .collect()
}

/// The published mode switches (`VoiceCommand` names) and errors.
fn switches(events: &[String]) -> Vec<String> {
    events
        .iter()
        .filter_map(|e| {
            if let Some(rest) = e.strip_prefix("VoiceCommand { name: \"") {
                rest.split('"').next().map(str::to_string)
            } else if e.starts_with("Error(") {
                Some("error".into())
            } else {
                None
            }
        })
        .collect()
}

/// An engine wired as `ears vad` wires it: standby marker, command mode
/// (actions from a server that is never up), vision on; its ASR at
/// `whisper_url`.
fn mode_engine(
    whisper_url: &str,
) -> (
    StreamingEngine,
    mpsc::UnboundedReceiver<StreamingEvent>,
    tempfile::TempDir,
) {
    crate::desktop::AudioFeedback::set_volume(0);
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    let (mut engine, rx) = seq_engine_at(whisper_url, d.to_path_buf());
    // Never drive the real keyboard from a test.
    engine.typing_mode = TypingMode::None;
    engine.set_commands(crate::commands::VoiceCommands {
        enabled: true,
        ..Default::default()
    });
    engine.set_standby_marker(d.join("vad.standby"));
    engine.set_command_mode_dir(d);
    std::fs::write(
        d.join("actions.toml"),
        "server = \"http://127.0.0.1:9\"\n[[action]]\nname = \"enter\"\nkeys = \"enter\"\ntext = [\"press enter\"]\n",
    )
    .unwrap();
    engine.command_paths = Some(crate::command_mode::Paths {
        actions: d.join("actions.toml"),
        voice: d.join("command-anchors.json"),
        text_cache: d.join("command-text-anchors.json"),
        state_dir: d.to_path_buf(),
    });
    engine.set_vision_enabled(true);
    (engine, rx, dir)
}

#[derive(Debug, Clone, Copy)]
enum ModeStep {
    Wake(crate::wake::Wake),
    Command(Option<bool>),
    Colour(Option<crate::colour_mode::Colour>),
}

/// Drive the IPC requests (`ears standby|command|colour`) in `steps` from a
/// fresh engine: the markers left, and the switches published.
async fn after_steps(steps: &[ModeStep]) -> (Vec<&'static str>, Vec<String>) {
    use crate::vad_mode::{Marker, ModeKind};
    let (mut engine, mut rx, dir) = mode_engine("http://127.0.0.1:9");
    for step in steps {
        match *step {
            ModeStep::Wake(w) => engine.request_wake(w),
            ModeStep::Command(on) => engine.request_command_mode(on).await,
            ModeStep::Colour(c) => engine.request_colour(c).await,
        }
    }
    let events = drain(&mut rx);
    // mode.json always agrees with the engine, and the markers with it.
    let kind = engine.mode();
    assert_eq!(crate::vad_mode::read(dir.path()), Some(kind), "{steps:?}");
    let expected: Vec<&str> = kind.markers().into_iter().map(Marker::name).collect();
    assert_eq!(markers_in(dir.path()), expected, "{steps:?}");
    assert_eq!(engine.is_standby(), kind == ModeKind::Standby);
    assert_eq!(engine.in_command_mode(), kind == ModeKind::Command);
    (markers_in(dir.path()), switches(&events))
}

/// Blue and green are left out: they start `haios-voice-route` (or this
/// test binary as `ears typing`), which must not run from a test.
fn mode_table() -> Vec<(Vec<ModeStep>, Vec<&'static str>, Vec<&'static str>)> {
    use crate::colour_mode::Colour::*;
    use crate::wake::Wake::*;
    use ModeStep::*;
    vec![
        (vec![], vec![], vec![]),
        (vec![Wake(Off)], vec!["vad.standby"], vec!["standby"]),
        (
            vec![Wake(Off), Wake(Off)],
            vec!["vad.standby"],
            vec!["standby"],
        ),
        (vec![Wake(Off), Wake(On)], vec![], vec!["standby", "resume"]),
        (
            vec![Wake(Toggle), Wake(Toggle)],
            vec![],
            vec!["standby", "resume"],
        ),
        (vec![Wake(On)], vec![], vec![]),
        (
            vec![Command(Some(true))],
            vec!["vad.command"],
            vec!["command-mode"],
        ),
        (
            vec![Command(Some(true)), Command(Some(true))],
            vec!["vad.command"],
            vec!["command-mode"],
        ),
        (
            vec![Command(Some(true)), Command(Some(false))],
            vec![],
            vec!["command-mode", "dictation-mode"],
        ),
        (
            vec![Command(None), Command(None)],
            vec![],
            vec!["command-mode", "dictation-mode"],
        ),
        (vec![Command(Some(false))], vec![], vec![]),
        (
            vec![Colour(Some(Yellow))],
            vec!["vad.command"],
            vec!["command-mode"],
        ),
        (
            vec![Colour(Some(Yellow)), Colour(Some(Yellow))],
            vec!["vad.command"],
            vec!["command-mode"],
        ),
        (
            vec![Colour(Some(Yellow)), Colour(Some(White))],
            vec!["vad.standby"],
            vec!["command-mode", "dictation-mode", "standby"],
        ),
        (
            vec![Colour(Some(White)), Colour(Some(Yellow))],
            vec!["vad.command"],
            vec!["standby", "resume", "command-mode"],
        ),
        (vec![Colour(Some(Pink))], vec!["vad.vision"], vec![]),
        (
            vec![Colour(Some(Pink)), Colour(Some(Yellow))],
            vec!["vad.command"],
            vec!["command-mode"],
        ),
        (
            vec![Colour(Some(Yellow)), Colour(Some(Pink))],
            vec!["vad.vision"],
            vec!["command-mode", "dictation-mode"],
        ),
        (
            vec![Colour(Some(Pink)), Colour(Some(White))],
            vec!["vad.standby"],
            vec!["standby"],
        ),
        (
            vec![Colour(Some(White)), Colour(Some(Pink))],
            vec!["vad.vision"],
            vec!["standby", "resume"],
        ),
        (vec![Colour(None)], vec!["vad.standby"], vec!["standby"]),
        (
            vec![Command(Some(true)), Wake(Off)],
            vec!["vad.standby"],
            vec!["command-mode", "dictation-mode", "standby"],
        ),
        (
            vec![Command(Some(true)), Wake(On)],
            vec!["vad.command"],
            vec!["command-mode"],
        ),
        (
            vec![Colour(Some(Pink)), Wake(On)],
            vec!["vad.vision"],
            vec![],
        ),
        (
            vec![Colour(Some(Pink)), Command(Some(true))],
            vec!["vad.command"],
            vec!["command-mode"],
        ),
        // Two modes at once before `vad_mode`: `ears command on` in standby
        // left both markers (orange light, yet actions fired) and is now
        // woken first, as saying "command" is; standing by in vision mode
        // left both (pink light while standing by, back to vision on
        // waking) and now leaves vision mode, as "white" does.
        (
            vec![Wake(Off), Command(Some(true))],
            vec!["vad.command"],
            vec!["standby", "resume", "command-mode"],
        ),
        (
            vec![Colour(Some(Pink)), Wake(Off)],
            vec!["vad.standby"],
            vec!["standby"],
        ),
        (
            vec![Colour(Some(Pink)), Wake(Off), Wake(On)],
            vec![],
            vec!["standby", "resume"],
        ),
        // Red: mute, left by the wake phrase or a colour word; "ears off"
        // keeps it muted.
        (vec![Colour(Some(Red))], vec![], vec!["mute"]),
        (vec![Colour(Some(Red)), Wake(Off)], vec![], vec!["mute"]),
        (
            vec![Colour(Some(Red)), Wake(On)],
            vec![],
            vec!["mute", "resume"],
        ),
        (
            vec![Colour(Some(Red)), Colour(Some(White))],
            vec!["vad.standby"],
            vec!["mute", "standby"],
        ),
        (
            vec![Colour(Some(Red)), Colour(Some(Yellow))],
            vec!["vad.command"],
            vec!["mute", "resume", "command-mode"],
        ),
        (
            vec![Colour(Some(Yellow)), Colour(Some(Red))],
            vec![],
            vec!["command-mode", "dictation-mode", "mute"],
        ),
        (
            vec![Wake(Off), Colour(Some(Red))],
            vec![],
            vec!["standby", "mute"],
        ),
        (
            vec![Colour(Some(Red)), Colour(None)],
            vec![],
            vec!["mute", "resume", "colour-blue"],
        ),
        // Orange without an IPA server: nothing changes.
        (vec![Colour(Some(Orange))], vec![], vec![]),
    ]
}

#[tokio::test]
async fn test_mode_transitions_leave_the_markers_main_leaves() {
    for (steps, markers, published) in mode_table() {
        let (got_markers, got_published) = after_steps(&steps).await;
        assert_eq!(got_markers, markers, "markers after {steps:?}");
        assert_eq!(got_published, published, "published after {steps:?}");
    }
}

#[tokio::test]
async fn test_saying_command_in_standby_wakes_into_command_mode() {
    use wiremock::{matchers::path, Mock, MockServer};
    let whisper = MockServer::start().await;
    Mock::given(path("/v1/audio/transcriptions"))
        .respond_with(transcription("Command."))
        .mount(&whisper)
        .await;
    let (mut engine, mut rx, dir) = mode_engine(&whisper.uri());
    engine.request_wake(crate::wake::Wake::Off);
    let events = run_one(&mut engine, &mut rx).await;
    assert!(engine.in_command_mode() && !engine.is_standby());
    assert_eq!(markers_in(dir.path()), vec!["vad.command"]);
    assert_eq!(
        switches(&events),
        vec!["standby", "resume", "command-mode"],
        "{events:?}"
    );
}

#[tokio::test]
async fn test_markers_left_by_an_earlier_run_are_removed() {
    let dir = tempfile::tempdir().unwrap();
    for m in MODE_MARKERS {
        std::fs::write(dir.path().join(m), b"").unwrap();
    }
    std::fs::write(dir.path().join("mode.json"), r#"{"mode":"vision"}"#).unwrap();
    let (mut engine, _rx) = seq_engine();
    engine.set_standby_marker(dir.path().join("vad.standby"));
    engine.set_command_mode_dir(dir.path());
    assert_eq!(markers_in(dir.path()), Vec::<&str>::new());
    assert_eq!(
        crate::vad_mode::read(dir.path()),
        Some(crate::vad_mode::ModeKind::Dictation)
    );
}

#[tokio::test]
async fn test_ws_listen_publishes_no_mode_files() {
    // ws-listen wires neither the standby marker nor the command dir.
    let dir = tempfile::tempdir().unwrap();
    let (mut engine, _rx) = seq_engine_at("http://127.0.0.1:9", dir.path().to_path_buf());
    engine.request_wake(crate::wake::Wake::Off);
    assert!(engine.is_standby());
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
}

/// Whether each transcription request carried a `prompt` (ASR context),
/// and the prompts themselves.
async fn asr_prompts(server: &wiremock::MockServer) -> Vec<Option<String>> {
    server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .filter(|r| r.url.path() == "/v1/audio/transcriptions")
        .map(|r| {
            let body = String::from_utf8_lossy(&r.body).to_string();
            body.split_once("name=\"prompt\"\r\n\r\n")
                .map(|(_, rest)| rest.split("\r\n").next().unwrap_or("").to_string())
        })
        .collect()
}

#[tokio::test]
async fn test_asr_context_only_in_command_mode_and_standby() {
    use wiremock::{matchers::path, Mock, MockServer};
    let whisper = MockServer::start().await;
    Mock::given(path("/v1/audio/transcriptions"))
        .respond_with(transcription("Command."))
        .mount(&whisper)
        .await;
    let (mut engine, mut rx, _dir) = mode_engine(&whisper.uri());
    engine.set_cs(crate::config::CsConfig::default());
    // Dictation: "command" enters command mode, heard with no context.
    run_one(&mut engine, &mut rx).await;
    assert!(engine.in_command_mode());
    // Command mode: "command" leaves it, heard with the actions as context.
    run_one(&mut engine, &mut rx).await;
    assert!(!engine.in_command_mode());
    // Standby: heard with the wake phrases and "command" as context.
    engine.request_wake(crate::wake::Wake::Off);
    run_one(&mut engine, &mut rx).await;

    let prompts = asr_prompts(&whisper).await;
    assert_eq!(prompts.len(), 3, "{prompts:?}");
    assert_eq!(prompts[0], None, "never in dictation");
    let command = prompts[1].as_deref().expect("command mode has a context");
    assert!(command.starts_with("command, "), "{command}");
    assert!(command.contains("press enter"), "{command}");
    let standby = prompts[2].as_deref().expect("standby has a context");
    assert!(standby.contains("command"), "{standby}");
    assert!(!standby.contains("press enter"), "{standby}");
}

#[tokio::test]
async fn test_asr_context_off_sends_no_prompt() {
    use wiremock::{matchers::path, Mock, MockServer};
    let whisper = MockServer::start().await;
    Mock::given(path("/v1/audio/transcriptions"))
        .respond_with(transcription("Command."))
        .mount(&whisper)
        .await;
    let (mut engine, mut rx, _dir) = mode_engine(&whisper.uri());
    engine.set_cs(crate::config::CsConfig {
        context: false,
        ..Default::default()
    });
    run_one(&mut engine, &mut rx).await;
    run_one(&mut engine, &mut rx).await;
    engine.request_wake(crate::wake::Wake::Off);
    run_one(&mut engine, &mut rx).await;
    assert_eq!(asr_prompts(&whisper).await, vec![None, None, None]);
}

/// The cs journal hook: voice commands and standby near misses are kept,
/// dictated text and room speech never ([`crate::cs::mine`]).
#[tokio::test]
async fn test_cs_journal_keeps_commands_and_standby_but_not_dictation() {
    let journaled = |heard: &'static str, standby: bool| async move {
        let (mut engine, mut rx, _server, _dir) = command_engine(heard).await;
        if standby {
            engine.mode = crate::vad_mode::Mode::Standby;
        }
        let (tx, lines) = std::sync::mpsc::sync_channel(8);
        engine.set_cs_journal(Some(crate::cs::mine::Journal::with_sender(tx)));
        run_one(&mut engine, &mut rx).await;
        lines.try_iter().collect::<Vec<_>>()
    };
    assert!(journaled("It's over now.", false).await.is_empty());
    let enter = journaled("Over.", false).await;
    assert_eq!(enter.len(), 1);
    assert_eq!(enter[0].mode, "dictation");
    assert_eq!(enter[0].target.as_deref(), Some("enter"));
    // Standby: a near miss of "ears off" is kept, room speech is not.
    let missed = journaled("Ears of.", true).await;
    assert_eq!(missed.len(), 1);
    assert_eq!(missed[0].mode, "standby");
    assert_eq!(missed[0].text, "ears of");
    assert!(!missed[0].is_matched());
    assert!(journaled("What time is it?", true).await.is_empty());
}

// ---- Command latency: stage timing, words first, early end ----

/// An actions file on `server` in `dir`: "close" (also "close window"),
/// "next" and "next window" (two actions, one starting the other) and
/// "call" taking a name.
fn latency_paths(dir: &std::path::Path, server: &str) -> crate::command_mode::Paths {
    let actions = format!(
        "server = \"{server}\"\n\
         [[action]]\nname = \"close\"\nkeys = \"ctrl+w\"\ntext = [\"close window\", \"shut it\"]\n\
         [[action]]\nname = \"next\"\nkeys = \"tab\"\ntext = [\"next\"]\n\
         [[action]]\nname = \"next-window\"\nkeys = \"super+tab\"\ntext = [\"next window\"]\n\
         [[action]]\nname = \"call\"\nrun = [\"true\"]\nrest = true\ntext = [\"call\"]\n"
    );
    std::fs::write(dir.join("actions.toml"), actions).unwrap();
    crate::command_mode::Paths {
        actions: dir.join("actions.toml"),
        voice: dir.join("command-anchors.json"),
        text_cache: dir.join("command-text-anchors.json"),
        state_dir: dir.to_path_buf(),
    }
}

/// An ASR answering `text` after `asr`, and an embedding server that
/// embeds audio in `embedding` (texts at once).
async fn latency_servers(
    text: &str,
    asr: Duration,
    embedding: Duration,
) -> (wiremock::MockServer, wiremock::MockServer) {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, Request, ResponseTemplate};
    let whisper = MockServer::start().await;
    Mock::given(path("/v1/audio/transcriptions"))
        .respond_with(transcription(text).set_delay(asr))
        .mount(&whisper)
        .await;
    let embed = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/props"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({})))
        .mount(&embed)
        .await;
    Mock::given(method("POST"))
        .and(path("/embeddings"))
        .respond_with(move |request: &Request| {
            let body: serde_json::Value = request.body_json().unwrap();
            match body["content"].as_array() {
                Some(texts) => {
                    let items: Vec<_> = (0..texts.len())
                        .map(|i| serde_json::json!({"index": i, "embedding": [[1.0, i as f32]]}))
                        .collect();
                    ResponseTemplate::new(200).set_body_json(items)
                }
                None if body["content"].get("multimodal_data").is_some() => {
                    ResponseTemplate::new(200)
                        .set_body_json(serde_json::json!([{"embedding": [0.0, 1.0]}]))
                        .set_delay(embedding)
                }
                None => ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!([{"embedding": [1.0, 0.5]}])),
            }
        })
        .mount(&embed)
        .await;
    (whisper, embed)
}

/// What `command-last.json` says about one command-mode utterance heard
/// as `text`, the ASR taking `asr` and the audio embedding `embedding`;
/// `before`: wait for the embedding as before words fired first.
async fn command_latency(
    text: &str,
    asr: Duration,
    embedding: Duration,
    before: bool,
) -> serde_json::Value {
    crate::desktop::AudioFeedback::set_volume(0);
    let (whisper, embed) = latency_servers(text, asr, embedding).await;
    let dir = tempfile::tempdir().unwrap();
    let paths = latency_paths(dir.path(), &embed.uri());
    let mode = crate::command_mode::CommandMode::start(paths.clone())
        .await
        .unwrap();
    let (mut engine, _rx) = seq_engine_at(&whisper.uri(), dir.path().to_path_buf());
    engine.typing_mode = TypingMode::None;
    engine.command_paths = Some(paths);
    engine.wait_for_embedding = before;
    engine.set_mode(crate::vad_mode::Mode::Command(Box::new(
        crate::vad_mode::CommandState::new(mode),
    )));
    let wav = dir.path().join("segment.wav");
    let tone: Vec<f32> = (0..8000).map(|i| (i as f32 * 0.05).sin() * 0.3).collect();
    engine.save_wav(&wav, &tone).unwrap();
    engine.ended = Some((Instant::now(), 400));
    engine.command_segment(&wav).await;
    let last = std::fs::read(dir.path().join(crate::command_mode::LAST)).unwrap();
    serde_json::from_slice(&last).unwrap()
}

fn ms(last: &serde_json::Value, stage: &str) -> f64 {
    last["timing"][stage]
        .as_f64()
        .unwrap_or_else(|| panic!("no {stage} in {last}"))
}

#[tokio::test]
async fn test_exact_words_fire_without_waiting_for_the_audio_embedding() {
    let asr = Duration::from_millis(110);
    let embedding = Duration::from_millis(300);
    let mut rows = Vec::new();
    for (case, text) in [
        ("exact", "Close window."),
        ("not exact", "Could you shut the window"),
    ] {
        for before in [true, false] {
            let last = command_latency(text, asr, embedding, before).await;
            rows.push((case, before, last));
        }
    }
    eprintln!("| utterance | routing | ASR done | embedding done | decision | by |");
    eprintln!("|---|---|---|---|---|---|");
    for (case, before, last) in &rows {
        eprintln!(
            "| {case} | {} | {:.0} ms | {:.0} ms | {:.0} ms | {} |",
            if *before {
                "before (wait for both)"
            } else {
                "after (words first)"
            },
            ms(last, "asr_ms"),
            ms(last, "embedding_ms"),
            ms(last, "decision_ms"),
            last["by"].as_str().unwrap_or("-"),
        );
    }
    let decision = |case: &str, before: bool| {
        let (_, _, last) = rows.iter().find(|r| r.0 == case && r.1 == before).unwrap();
        ms(last, "decision_ms")
    };
    // Words first: decided on the ASR, well before the embedding is in.
    assert!(decision("exact", false) < 250.0, "{rows:?}");
    assert!(decision("exact", true) >= 300.0, "{rows:?}");
    // Not exact: both still wait for the embedding.
    assert!(decision("not exact", false) >= 300.0, "{rows:?}");
    assert!(decision("not exact", true) >= 300.0, "{rows:?}");
    let (_, _, early) = rows.iter().find(|r| r.0 == "exact" && !r.1).unwrap();
    assert_eq!(early["by"], "words");
    assert_eq!(early["mode"], "command");
    // The embedding still came in, after the action, for the record...
    assert!(ms(early, "embedding_ms") >= 300.0 && ms(early, "action_ms") < 250.0);
    assert!(early["audio"].is_object(), "{early}");
    assert_eq!(early["timing"]["silence_ms"], 400);
}

#[tokio::test]
async fn test_words_first_still_teaches_the_voice() {
    crate::desktop::AudioFeedback::set_volume(0);
    let (whisper, embed) = latency_servers(
        "Shut it.",
        Duration::from_millis(10),
        Duration::from_millis(100),
    )
    .await;
    let dir = tempfile::tempdir().unwrap();
    let paths = latency_paths(dir.path(), &embed.uri());
    let mode = crate::command_mode::CommandMode::start(paths.clone())
        .await
        .unwrap();
    let (mut engine, _rx) = seq_engine_at(&whisper.uri(), dir.path().to_path_buf());
    engine.typing_mode = TypingMode::None;
    engine.command_paths = Some(paths.clone());
    engine.set_mode(crate::vad_mode::Mode::Command(Box::new(
        crate::vad_mode::CommandState::new(mode),
    )));
    let wav = dir.path().join("segment.wav");
    let tone: Vec<f32> = (0..8000).map(|i| (i as f32 * 0.05).sin() * 0.3).collect();
    engine.save_wav(&wav, &tone).unwrap();
    engine.command_segment(&wav).await;
    let voice = crate::command_mode::VoiceAnchors::load(&paths.voice);
    assert_eq!(voice.anchors.len(), 1);
    assert_eq!(voice.anchors[0].action, "close");
    assert_eq!(voice.anchors[0].source, "auto");
}

/// Frames of silence (32 ms each) before VAD ends an utterance whose live
/// partial is `partial`.
fn silence_to_end(engine: &mut StreamingEngine, partial: &str) -> u64 {
    feed(engine, &[0.9, 0.9, 0.9, 0.9]);
    let ghost = engine.ghost.as_mut().unwrap();
    let u = ghost.utterance;
    ghost
        .partial_tx
        .send(Partial::streamed(u, partial.into(), 0))
        .unwrap();
    engine.ghost_poll_partials();
    let mut frames = 0;
    loop {
        frames += 1;
        let outcome = engine.vad_detector.inject_probability(0.0);
        if engine.handle_vad_outcome(outcome).is_some() {
            break;
        }
        engine.aim_early_end();
        assert!(frames < 200, "never ended");
    }
    engine.ghost.as_mut().unwrap().next_utterance();
    frames * 32
}

fn early_end_engine(dir: &std::path::Path) -> StreamingEngine {
    let (mut engine, _lines) = ghost_engine(dir);
    engine.vad_detector = VadSegmentDetector::new(VadConfig {
        min_speech_duration_ms: 96,
        max_silence_duration_ms: 1200,
        pre_speech_buffer_ms: 64,
        command_silence_ms: 400,
        finished_silence_ms: 700,
        exact_silence_ms: 150,
        ..VadConfig::default()
    })
    .unwrap();
    engine.typing_mode = TypingMode::None;
    engine.set_commands(crate::commands::VoiceCommands {
        enabled: true,
        enter: vec!["enter".into(), "over".into()],
        ..crate::commands::VoiceCommands::default()
    });
    engine
}

#[tokio::test]
async fn test_a_whole_command_ends_the_utterance_at_a_short_pause() {
    let dir = tempfile::tempdir().unwrap();
    let mut engine = early_end_engine(dir.path());
    let cases_dictation = [
        ("Enter.", "dictation: whole command"),
        ("Ears off.", "dictation: sleep phrase"),
        ("Over.", "dictation: prefix of \"over and out\""),
        ("Ship it over", "dictation: ends in a command"),
        ("Ship it.", "dictation: finished sentence"),
        ("Hey friend", "dictation: open run phrase"),
    ];
    let paths = latency_paths(dir.path(), "http://127.0.0.1:9");
    let cases_command = [
        ("Close window.", "command: whole action phrasing"),
        ("Next window.", "command: whole action phrasing"),
        ("Next.", "command: prefix of \"next window\""),
        ("Call Moon.", "command: open (rest) action"),
        ("Could you close it", "command: not a phrasing"),
    ];
    let mut rows = Vec::new();
    for before in [true, false] {
        engine.set_mode(crate::vad_mode::Mode::Dictation);
        for (partial, case) in cases_dictation {
            if before {
                engine.exact_phrases = Some((engine.mode.kind(), None));
            }
            rows.push((case, partial, before, silence_to_end(&mut engine, partial)));
        }
        let mode = crate::command_mode::CommandMode::start_loading(paths.clone()).unwrap();
        engine.set_mode(crate::vad_mode::Mode::Command(Box::new(
            crate::vad_mode::CommandState::new(mode),
        )));
        for (partial, case) in cases_command {
            if before {
                engine.exact_phrases = Some((engine.mode.kind(), None));
            }
            rows.push((case, partial, before, silence_to_end(&mut engine, partial)));
        }
    }
    eprintln!("| case | live partial | silence before end, before | after |");
    eprintln!("|---|---|---|---|");
    let after = |p: &str| rows.iter().find(|r| r.1 == p && !r.2).unwrap().3;
    for (case, partial, _, was) in rows.iter().filter(|r| r.2) {
        eprintln!(
            "| {case} | {partial:?} | {was} ms | {} ms |",
            after(partial)
        );
    }
    // 150 ms is five 32 ms frames.
    assert_eq!(after("Enter."), 160);
    assert_eq!(after("Ears off."), 160);
    assert_eq!(after("Close window."), 160);
    assert_eq!(after("Next window."), 160);
    // The prefix guard: the start of a longer phrase keeps its old wait.
    assert_eq!(after("Over."), 416);
    // Command mode never waits for a finished sentence: 400 at most.
    assert_eq!(after("Next."), 416);
    assert_eq!(after("Call Moon."), 416);
    // A run command ends like a key command: its phrase may take more words.
    assert_eq!(after("Hey friend"), 416);
    assert_eq!(after("Ship it over"), 416);
    assert_eq!(after("Ship it."), 704);
    assert_eq!(after("Could you close it"), 416);
    // Nothing that was not a whole command changed.
    for (_, partial, _, was) in rows.iter().filter(|r| r.2) {
        if after(partial) != 160 {
            assert_eq!(after(partial), *was, "{partial}");
        }
    }
}

/// Frames of silence before the end when the partial `partial` arrives
/// after `before` frames of it; `None` if speech went on first.
fn end_with_late_partial(engine: &mut StreamingEngine, partial: &str, before: usize) -> u64 {
    feed(engine, &[0.9, 0.9, 0.9, 0.9]);
    let mut frames = 0;
    for _ in 0..before {
        frames += 1;
        assert!(feed(engine, &[0.0]).is_empty());
        engine.aim_early_end();
    }
    let ghost = engine.ghost.as_mut().unwrap();
    let u = ghost.utterance;
    ghost
        .partial_tx
        .send(Partial::streamed(u, partial.into(), 0))
        .unwrap();
    engine.ghost_poll_partials();
    engine.aim_early_end();
    loop {
        frames += 1;
        let outcome = engine.vad_detector.inject_probability(0.0);
        if engine.handle_vad_outcome(outcome).is_some() {
            break;
        }
        engine.aim_early_end();
        assert!(frames < 200, "never ended");
    }
    engine.ghost.as_mut().unwrap().next_utterance();
    frames * 32
}

fn with_early_finish(engine: &mut StreamingEngine, ms: u64) {
    engine.vad_detector = VadSegmentDetector::new(VadConfig {
        early_finish_ms: ms,
        ..engine.vad_detector.config().clone()
    })
    .unwrap();
}

/// `early_finish_ms` ends a finished sentence sooner once the stream has
/// heard `SETTLE_MS` of the silence without changing it; nothing else moves.
#[tokio::test]
async fn test_a_settled_finished_sentence_ends_at_early_finish() {
    let dir = tempfile::tempdir().unwrap();
    let mut engine = early_end_engine(dir.path());
    engine.set_mode(crate::vad_mode::Mode::Dictation);
    // Off by default: as before.
    assert_eq!(silence_to_end(&mut engine, "Ship it."), 704);
    with_early_finish(&mut engine, 350);
    // The partial arrived during speech: settled by 250 ms, ends at 350.
    assert_eq!(silence_to_end(&mut engine, "Ship it."), 352);
    // It arrived 160 ms into the silence: the stream must hear 250 more.
    assert_eq!(end_with_late_partial(&mut engine, "Ship it.", 5), 416);
    // Arriving late enough, the settle wait passes `finished_silence_ms`:
    // the old wait applies.
    assert_eq!(end_with_late_partial(&mut engine, "Ship it.", 15), 704);
    // A sentence that does not read finished, and commands, keep theirs.
    assert_eq!(silence_to_end(&mut engine, "Ship it and."), 1216);
    assert_eq!(silence_to_end(&mut engine, "Ship it over"), 416);
    assert_eq!(silence_to_end(&mut engine, "Enter."), 160);
    // Only shorter than `finished_silence_ms` counts.
    with_early_finish(&mut engine, 700);
    assert_eq!(silence_to_end(&mut engine, "Ship it."), 704);
}

/// A finished reading whose last change came well before the pause still
/// ends the utterance early when the stream kept pace: it decoded the end
/// of speech and found nothing to change. Not when it lagged.
#[tokio::test]
async fn test_an_unchanged_reading_older_than_the_pause_still_ends_early() {
    use crate::endpoint::Ending;
    let dir = tempfile::tempdir().unwrap();
    let mut engine = early_end_engine(dir.path());
    engine.set_mode(crate::vad_mode::Mode::Dictation);
    let run = |engine: &mut StreamingEngine, lag_ms: Option<u64>| {
        feed(engine, &[0.9, 0.9, 0.9, 0.9]);
        let ghost = engine.ghost.as_mut().unwrap();
        let u = ghost.utterance;
        ghost.stream_tail = lag_ms.map(|lag_ms| super::ghost::StreamTail {
            id: 1,
            utterance: u,
            text: "Ship it.".into(),
            audio_ms: 100,
            lag_ms,
        });
        let old = Instant::now() - Duration::from_secs(2);
        engine.ending = Some((u, Ending::Finished, old, 0));
        let mut frames = 0;
        let rule = loop {
            frames += 1;
            let rule = engine.early_end.map(|(_, _, rule)| rule);
            let outcome = engine.vad_detector.inject_probability(0.0);
            if engine.handle_vad_outcome(outcome).is_some() {
                break rule;
            }
            engine.aim_early_end();
            assert!(frames < 200, "never ended");
        };
        engine.ghost.as_mut().unwrap().next_utterance();
        engine.ending = None;
        (frames * 32, rule)
    };
    // Before: "reading older than the pause", the full wait.
    assert_eq!(run(&mut engine, None), (1216, None));
    assert_eq!(engine.no_early, "reading older than the pause");
    assert_eq!(run(&mut engine, Some(500)), (1216, None));
    // Keeping pace: the finished wait.
    assert_eq!(run(&mut engine, Some(20)), (704, Some("unchanged")));
    // With early_finish_ms, at least a decode step + lag + margin (270).
    with_early_finish(&mut engine, 350);
    assert_eq!(
        run(&mut engine, Some(20)),
        (352, Some("settled, unchanged"))
    );
    with_early_finish(&mut engine, 200);
    assert_eq!(
        run(&mut engine, Some(20)),
        (288, Some("settled, unchanged"))
    );
}

/// A pause that read as an ending is followed while it lasts and forgotten
/// when speech goes on (after logging it) or the utterance ends.
#[tokio::test]
async fn test_a_pause_that_read_finished_is_tracked() {
    use crate::endpoint::Ending;
    let dir = tempfile::tempdir().unwrap();
    let mut engine = early_end_engine(dir.path());
    engine.set_mode(crate::vad_mode::Mode::Dictation);
    feed(&mut engine, &[0.9, 0.9, 0.9, 0.9]);
    let ghost = engine.ghost.as_mut().unwrap();
    let u = ghost.utterance;
    ghost
        .partial_tx
        .send(Partial::streamed(u, "Please orient yourself.".into(), 0))
        .unwrap();
    engine.ghost_poll_partials();
    engine.aim_early_end();
    assert_eq!(engine.pause, None, "no pause while speaking");
    for _ in 0..10 {
        assert!(feed(&mut engine, &[0.0]).is_empty());
        engine.aim_early_end();
    }
    assert_eq!(engine.pause, Some((Ending::Finished, 32, 320)));
    // "... in the repo": speech goes on, the pause is logged and dropped.
    feed(&mut engine, &[0.9]);
    engine.aim_early_end();
    assert_eq!(engine.pause, None);
    assert!(engine.vad_detector.is_speaking());
    // A pause that ends the utterance is not one that went on.
    for _ in 0..3 {
        feed(&mut engine, &[0.0]);
        engine.aim_early_end();
    }
    assert!(engine.pause.is_some());
    let mut ended = false;
    for _ in 0..40 {
        ended |= !feed(&mut engine, &[0.0]).is_empty();
        engine.aim_early_end();
    }
    assert!(ended);
    assert_eq!(engine.pause, None);
}

/// Frames of silence (32 ms each) before VAD ends an utterance with no
/// live reading at all.
fn silence_only_to_end(engine: &mut StreamingEngine) -> u64 {
    feed(engine, &[0.9, 0.9, 0.9, 0.9]);
    engine.ending = None;
    let mut frames = 0;
    loop {
        frames += 1;
        let outcome = engine.vad_detector.inject_probability(0.0);
        if engine.handle_vad_outcome(outcome).is_some() {
            break;
        }
        engine.aim_early_end();
        assert!(frames < 200, "never ended");
    }
    engine.ghost.as_mut().unwrap().next_utterance();
    frames * 32
}

/// Command mode is not streamed, so it has no reading: it ends after
/// `command_silence_ms`, not `max_silence_duration_ms` (live 15:16-15:27
/// on 2026-11-15: "Open files.", "Scroll down." waited 1500 ms).
#[tokio::test]
async fn test_command_mode_without_a_reading_ends_at_command_silence() {
    let dir = tempfile::tempdir().unwrap();
    let mut engine = early_end_engine(dir.path());
    assert_eq!(
        silence_only_to_end(&mut engine),
        1216,
        "dictation as before"
    );
    let paths = latency_paths(dir.path(), "http://127.0.0.1:9");
    engine.command_paths = Some(paths.clone());
    let mode = crate::command_mode::CommandMode::start_loading(paths).unwrap();
    engine.set_mode(crate::vad_mode::Mode::Command(Box::new(
        crate::vad_mode::CommandState::new(mode),
    )));
    assert_eq!(silence_only_to_end(&mut engine), 416);
    assert_eq!(engine.early_end, None);
    // A chant still waits the breath out.
    engine.set_chant(Some(true));
    assert_eq!(silence_only_to_end(&mut engine), 1216);
}

/// Open a decision for `engine` (this process is the asker, so it lives).
fn open_decision(engine: &mut StreamingEngine, dir: &std::path::Path, other: bool) {
    let decision = serde_json::json!({
        "id": "d1", "question": "Ship it?", "options": ["yes", "no"],
        "pid": std::process::id(), "other": other,
    });
    std::fs::write(dir.join(crate::decide::FILE), decision.to_string()).unwrap();
    engine.set_decisions_dir(dir);
    assert!(engine.deciding());
}

/// Frames of silence before an utterance ends while a decision is open,
/// its live transcript `partial` (None: no reading).
fn decision_silence_to_end(engine: &mut StreamingEngine, partial: Option<&str>) -> u64 {
    feed(engine, &[0.9, 0.9, 0.9, 0.9]);
    engine.ending = None;
    if let Some(partial) = partial {
        let ghost = engine.ghost.as_mut().unwrap();
        let u = ghost.utterance;
        ghost
            .partial_tx
            .send(Partial::streamed(u, partial.into(), 0))
            .unwrap();
        engine.decide_listen(false);
    }
    let mut frames = 0;
    loop {
        frames += 1;
        let outcome = engine.vad_detector.inject_probability(0.0);
        if engine.handle_vad_outcome(outcome).is_some() {
            break;
        }
        engine.aim_early_end();
        assert!(frames < 200, "never ended");
    }
    engine.ghost.as_mut().unwrap().next_utterance();
    frames * 32
}

/// An open decision never waits `max_silence_duration_ms`: an option said
/// whole ends it at the exact wait, anything else after `command_silence_ms`;
/// with room for an answer of your own, a whole option after
/// `command_silence_ms` ("yes, but later" may go on) and free text by the
/// dictation rule.
#[tokio::test]
async fn test_decision_answers_end_at_short_pauses() {
    let dir = tempfile::tempdir().unwrap();
    let mut engine = early_end_engine(dir.path());
    engine.set_mode(crate::vad_mode::Mode::Dictation);
    open_decision(&mut engine, dir.path(), false);
    let end = |e: &mut StreamingEngine, p| decision_silence_to_end(e, p);
    assert_eq!(end(&mut engine, Some("Yes.")), 160);
    assert_eq!(end(&mut engine, Some("Two.")), 160);
    assert_eq!(end(&mut engine, Some("Cancel.")), 160);
    assert_eq!(end(&mut engine, Some("I think yes but")), 416);
    assert_eq!(end(&mut engine, None), 416);

    open_decision(&mut engine, dir.path(), true);
    assert_eq!(end(&mut engine, Some("Yes.")), 416);
    assert_eq!(end(&mut engine, Some("Let's wait until tomorrow.")), 704);
    assert_eq!(end(&mut engine, Some("Let's wait until")), 704);
    assert_eq!(end(&mut engine, None), 704);
    with_early_finish(&mut engine, 350);
    assert_eq!(end(&mut engine, Some("Let's wait until tomorrow.")), 352);
    assert_eq!(end(&mut engine, Some("Let's wait until")), 704);
}

/// A chant is not cut at its first pause: no early end while chanting, so
/// "close window ... close window" stays one breath and fills the meters.
#[tokio::test]
async fn test_no_early_end_while_chanting() {
    let dir = tempfile::tempdir().unwrap();
    let mut engine = early_end_engine(dir.path());
    let paths = latency_paths(dir.path(), "http://127.0.0.1:9");
    engine.command_paths = Some(paths.clone());
    let mode = crate::command_mode::CommandMode::start_loading(paths).unwrap();
    engine.set_mode(crate::vad_mode::Mode::Command(Box::new(
        crate::vad_mode::CommandState::new(mode),
    )));
    assert_eq!(silence_to_end(&mut engine, "Close window."), 160);
    engine.set_chant(Some(true));
    assert!(engine.chanting());
    assert_eq!(silence_to_end(&mut engine, "Close window."), 1216);
    engine.set_chant(Some(false));
    assert_eq!(silence_to_end(&mut engine, "Close window."), 160);
}

#[tokio::test]
async fn test_a_dictated_voice_command_records_its_timing() {
    use wiremock::{matchers::path, Mock, MockServer};
    crate::desktop::AudioFeedback::set_volume(0);
    let whisper = MockServer::start().await;
    Mock::given(path("/v1/audio/transcriptions"))
        .respond_with(transcription("Enter.").set_delay(Duration::from_millis(50)))
        .mount(&whisper)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let (mut engine, _rx) = seq_engine_at(&whisper.uri(), dir.path().to_path_buf());
    engine.typing_mode = TypingMode::None;
    engine.command_paths = Some(latency_paths(dir.path(), "http://127.0.0.1:9"));
    engine.set_commands(crate::commands::VoiceCommands {
        enabled: true,
        ..crate::commands::VoiceCommands::default()
    });
    let segs = feed(&mut engine, &[0.9; 12]);
    assert!(segs.is_empty());
    let segs = feed(&mut engine, &[0.0, 0.0, 0.0, 0.0]);
    let mut seg = segs.into_iter().next().expect("a segment");
    seg.samples = (0..8000).map(|i| (i as f32 * 0.05).sin() * 0.3).collect();
    seg.mean_probability = 0.9;
    engine.process_segment(seg).await.unwrap();
    let last: serde_json::Value =
        serde_json::from_slice(&std::fs::read(dir.path().join(crate::command_mode::LAST)).unwrap())
            .unwrap();
    assert_eq!(last["mode"], "dictation");
    assert_eq!(last["command"], "enter");
    let (asr, decision, action) = (
        ms(&last, "asr_ms"),
        ms(&last, "decision_ms"),
        ms(&last, "action_ms"),
    );
    assert!(
        asr >= 50.0 && asr <= decision && decision <= action,
        "{last}"
    );
    assert!(last["timing"].get("embedding_ms").is_none(), "{last}");
    assert_eq!(last["timing"]["silence_ms"], 96);
}
/// Chanting is a sub-state of command mode: every way out of command mode
/// ends it and takes down its files (`vad.chant`, `chant.json`); "chant"
/// toggled off keeps command mode; outside command mode there is no chant.
#[tokio::test]
async fn test_leaving_command_mode_ends_a_chant() {
    use crate::chant::{FILE, MARKER};
    use crate::colour_mode::Colour;
    let chant_files = |d: &std::path::Path| (d.join(MARKER).exists(), d.join(FILE).exists());
    let (mut engine, _rx, dir) = mode_engine("http://127.0.0.1:9");
    let d = dir.path().to_path_buf();

    engine.set_chant(Some(true));
    assert!(!engine.chanting(), "no chant outside command mode");
    assert_eq!(chant_files(&d), (false, false));

    #[derive(Debug, Clone, Copy)]
    enum Out {
        Toggle,
        Leave,
        Standby,
        Vision,
    }
    for out in [Out::Toggle, Out::Leave, Out::Standby, Out::Vision] {
        engine.request_command_mode(Some(true)).await;
        assert!(engine.in_command_mode(), "{out:?}");
        engine.set_chant(Some(true));
        assert!(engine.chanting(), "{out:?}");
        assert_eq!(chant_files(&d), (true, true), "{out:?}");
        match out {
            Out::Toggle => engine.set_chant(None),
            Out::Leave => engine.request_command_mode(Some(false)).await,
            Out::Standby => engine.request_wake(crate::wake::Wake::Off),
            Out::Vision => engine.request_colour(Some(Colour::Pink)).await,
        }
        assert!(!engine.chanting(), "{out:?}");
        assert_eq!(chant_files(&d), (false, false), "{out:?}");
        assert_eq!(
            engine.in_command_mode(),
            matches!(out, Out::Toggle),
            "{out:?}"
        );
        engine.request_colour(Some(Colour::White)).await;
        engine.request_wake(crate::wake::Wake::On);
    }
}

#[test]
fn test_a_correction_reaches_back_as_far_as_it_says() {
    use crate::rewrite::{Op, Rewrite, Scope};
    let dir = tempfile::tempdir().unwrap();
    let (mut engine, _rx) = seq_engine_at("http://127.0.0.1:9", dir.path().to_path_buf());
    engine.focus_probe = window_a;
    let say = |engine: &mut StreamingEngine, piece: &str| {
        let before = engine.accumulated_text.len();
        engine.accumulated_text.push_str(piece);
        engine.note_typed(piece.chars().count(), before);
    };
    let region = |engine: &StreamingEngine, r: &Rewrite| {
        let cut = engine.rewrite_cut(r).unwrap();
        engine.accumulated_text[cut..].to_string()
    };
    let join = |scope| Rewrite {
        op: Op::Join(""),
        scope,
    };
    let upper = |scope| Rewrite {
        op: Op::Upper,
        scope,
    };

    // Words said one at a time: a join takes the word before too.
    say(&mut engine, "the fore");
    say(&mut engine, " grounder");
    assert_eq!(region(&engine, &join(Scope::Auto)), " fore grounder");
    // A case change is about what was just said.
    assert_eq!(region(&engine, &upper(Scope::Auto)), " grounder");
    // A short utterance joins whole; a long one, its last two words.
    say(&mut engine, " git hub app");
    assert_eq!(region(&engine, &join(Scope::Auto)), " git hub app");
    say(&mut engine, " this is a long sentence");
    assert_eq!(region(&engine, &join(Scope::Auto)), " long sentence");
    // Counted and "that".
    assert_eq!(region(&engine, &join(Scope::Words(3))), " a long sentence");
    assert_eq!(
        region(&engine, &upper(Scope::That)),
        " this is a long sentence"
    );
}

/// An engine whose default (word) server and raw IPA server are mocks, with
/// the language chosen in a state file under the returned dir, wired for
/// modes as `ears vad` wires it.
async fn ipa_engine(
    words: &str,
    phones: &str,
    chosen: &str,
) -> (
    StreamingEngine,
    mpsc::UnboundedReceiver<StreamingEvent>,
    (wiremock::MockServer, wiremock::MockServer),
    tempfile::TempDir,
) {
    use wiremock::{matchers::path, Mock, MockServer};
    let word_server = MockServer::start().await;
    Mock::given(path("/v1/audio/transcriptions"))
        .respond_with(transcription(words))
        .mount(&word_server)
        .await;
    let ipa_server = MockServer::start().await;
    Mock::given(path("/v1/audio/transcriptions"))
        .respond_with(transcription(phones))
        .mount(&ipa_server)
        .await;
    let mut config = crate::config::Config::new().unwrap();
    config.whisper_server = url::Url::parse(&word_server.uri()).unwrap();
    config.language_servers.insert(
        "ipa".into(),
        crate::config::LanguageServer {
            server: url::Url::parse(&ipa_server.uri()).unwrap(),
            model: None,
            raw_text: true,
            names: Vec::new(),
        },
    );
    let (mut engine, rx, dir) = mode_engine(&word_server.uri());
    let state = dir.path().join("language");
    std::fs::write(&state, chosen).unwrap();
    // Never drive the real keyboard from a test.
    engine.typing_mode = TypingMode::None;
    engine.set_commands(crate::commands::VoiceCommands {
        enabled: true,
        enter: vec!["over".into()],
        ..Default::default()
    });
    engine.set_wake(Box::new(crate::wake::PhraseWake::new(
        &[],
        &["ears on".into()],
        &["ears off".into()],
    )));
    engine.set_language_router(
        crate::language::Router::new(&config, Some("en".into())),
        Some(state),
        false,
    );
    (engine, rx, (word_server, ipa_server), dir)
}

async fn orange(
    words: &str,
    phones: &str,
) -> (
    StreamingEngine,
    mpsc::UnboundedReceiver<StreamingEvent>,
    (wiremock::MockServer, wiremock::MockServer),
    tempfile::TempDir,
) {
    let (mut engine, mut rx, servers, dir) = ipa_engine(words, phones, "auto").await;
    engine
        .request_colour(Some(crate::colour_mode::Colour::Orange))
        .await;
    assert_eq!(engine.mode(), crate::vad_mode::ModeKind::Ipa);
    assert!(engine.raw_client.is_some());
    assert_eq!(
        crate::vad_mode::read(dir.path()),
        Some(crate::vad_mode::ModeKind::Ipa),
        "the LED reads orange from mode.json"
    );
    drain(&mut rx);
    (engine, rx, servers, dir)
}

#[tokio::test]
async fn test_orange_types_the_raw_text_not_the_words() {
    let (mut engine, mut rx, _servers, _dir) = orange("Mister quill.", "m ɪ s t ə˞ k w ɪ l").await;
    let events = run_one(&mut engine, &mut rx).await;
    assert_eq!(engine.accumulated_text.trim(), "m ɪ s t ə˞ k w ɪ l");
    assert!(
        events
            .iter()
            .any(|e| e.contains("SegmentCompleted") && e.contains("m ɪ s t ə˞ k w ɪ l")),
        "{events:?}"
    );
}

#[tokio::test]
async fn test_orange_command_words_win_over_the_raw_text() {
    let (mut engine, mut rx, _servers, _dir) = orange("Over.", "oʊ v ə˞").await;
    let events = run_one(&mut engine, &mut rx).await;
    assert!(engine.accumulated_text.is_empty(), "a command is not typed");
    assert!(
        events.contains(&"VoiceCommand { name: \"enter\", text: \"Over.\" }".into()),
        "{events:?}"
    );
    assert!(
        !events.iter().any(|e| e.starts_with("SegmentCompleted")),
        "{events:?}"
    );
}

#[tokio::test]
async fn test_orange_hears_yellow_as_a_word_and_enters_command_mode() {
    let (mut engine, mut rx, _servers, _dir) = orange("Yellow.", "j ɛ l oʊ").await;
    run_one(&mut engine, &mut rx).await;
    assert!(engine.in_command_mode());
    assert!(engine.raw_client.is_none(), "IPA is orange's alone");
    assert!(engine.accumulated_text.is_empty());
}

#[tokio::test]
async fn test_orange_hears_white_and_idles() {
    let (mut engine, mut rx, _servers, dir) = orange("White.", "w aɪ t").await;
    run_one(&mut engine, &mut rx).await;
    assert!(engine.is_standby());
    assert_eq!(markers_in(dir.path()), vec!["vad.standby"]);
    assert!(engine.accumulated_text.is_empty());
}

#[tokio::test]
async fn test_set_language_english_in_orange_goes_back_to_blue() {
    let (mut engine, mut rx, _servers, dir) =
        orange("Set language English.", "s ɛ t l æ ŋ ɡ w ɪ dʒ").await;
    let events = run_one(&mut engine, &mut rx).await;
    assert!(engine.accumulated_text.is_empty(), "never typed");
    assert_eq!(engine.mode(), crate::vad_mode::ModeKind::Dictation);
    assert!(engine.raw_client.is_none(), "back to words");
    assert_eq!(engine.language.as_deref(), Some("en"));
    assert_eq!(
        std::fs::read_to_string(dir.path().join("language")).unwrap(),
        "en\n",
        "persisted for other processes and restarts"
    );
    assert!(
        events.contains(
            &"VoiceCommand { name: \"language:en\", text: \"Set language English.\" }".into()
        ),
        "{events:?}"
    );
}

#[tokio::test]
async fn test_set_language_ipa_in_blue_is_orange_not_a_language() {
    for said in ["Set language, I.P.A.", "IPA mode.", "Orange."] {
        let (mut engine, mut rx, _servers, dir) = ipa_engine(said, "s ɛ t", "auto").await;
        assert!(engine.raw_client.is_none());
        let events = run_one(&mut engine, &mut rx).await;
        assert!(engine.accumulated_text.is_empty(), "{said}");
        assert_eq!(engine.mode(), crate::vad_mode::ModeKind::Ipa, "{said}");
        assert_eq!(
            std::fs::read_to_string(dir.path().join("language")).unwrap(),
            "auto",
            "the word language stays: {said}"
        );
        assert!(
            events.contains(&format!(
                "VoiceCommand {{ name: \"colour-orange\", text: {said:?} }}"
            )),
            "{events:?}"
        );
    }
}

#[tokio::test]
async fn test_unknown_language_is_discarded_not_typed() {
    let (mut engine, mut rx, _servers, dir) = ipa_engine("Set language Klingon.", "", "auto").await;
    let events = run_one(&mut engine, &mut rx).await;
    assert!(engine.accumulated_text.is_empty());
    assert!(
        events.iter().any(|e| e.contains("unknown language")),
        "{events:?}"
    );
    assert_eq!(
        std::fs::read_to_string(dir.path().join("language")).unwrap(),
        "auto"
    );
}

#[tokio::test]
async fn test_language_chosen_elsewhere_applies_at_the_next_utterance() {
    let (mut engine, mut rx, _servers, dir) = ipa_engine("Hei på deg.", "h æɪ", "auto").await;
    assert_eq!(engine.language.as_deref(), Some("en"));
    // `ears language no` from another process.
    crate::language::save_to(&dir.path().join("language"), Some("no")).unwrap();
    run_one(&mut engine, &mut rx).await;
    assert_eq!(engine.language.as_deref(), Some("no"));
    assert_eq!(engine.accumulated_text.trim(), "Hei på deg.");
}

#[tokio::test]
async fn test_a_raw_language_left_in_the_file_is_not_a_word_language() {
    // Written by the version where IPA was a language.
    let (engine, _rx, _servers, _dir) = ipa_engine("x", "x", "ipa").await;
    assert_eq!(engine.language.as_deref(), Some("en"));
    assert_eq!(engine.mode(), crate::vad_mode::ModeKind::Dictation);
    assert!(engine.raw_client.is_none());
}

#[tokio::test]
async fn test_red_ignores_speech_but_honours_the_wake_phrase() {
    let (mut engine, mut rx, _servers, dir) = ipa_engine("Over.", "", "auto").await;
    let subtitles = dir.path().join(crate::subtitles::FILE);
    engine.set_subtitles_dir(dir.path(), true, &crate::subtitles::Mode::ALL);
    engine
        .request_colour(Some(crate::colour_mode::Colour::Red))
        .await;
    assert_eq!(engine.mode(), crate::vad_mode::ModeKind::Mute);
    assert_eq!(
        crate::vad_mode::read(dir.path()),
        Some(crate::vad_mode::ModeKind::Mute)
    );
    drain(&mut rx);
    let _ = std::fs::remove_file(&subtitles);

    // A command word: not acted on, published, captioned or announced.
    let events = run_one(&mut engine, &mut rx).await;
    assert!(events.is_empty(), "mute publishes nothing: {events:?}");
    assert!(engine.accumulated_text.is_empty());
    assert!(!subtitles.exists(), "mute captions nothing");
    assert_eq!(engine.mode(), crate::vad_mode::ModeKind::Mute);

    // Dictation: the same.
    let (mut engine2, mut rx2, _s2, _d2) = ipa_engine("Hello there.", "", "auto").await;
    engine2
        .request_colour(Some(crate::colour_mode::Colour::Red))
        .await;
    drain(&mut rx2);
    assert!(run_one(&mut engine2, &mut rx2).await.is_empty());
    assert!(engine2.accumulated_text.is_empty());

    // "ears off" keeps it muted; "ears on" unmutes into write mode.
    let (mut engine3, mut rx3, _s3, _d3) = ipa_engine("Ears off.", "", "auto").await;
    engine3
        .request_colour(Some(crate::colour_mode::Colour::Red))
        .await;
    run_one(&mut engine3, &mut rx3).await;
    assert_eq!(engine3.mode(), crate::vad_mode::ModeKind::Mute);
    let (mut engine4, mut rx4, _s4, _d4) = ipa_engine("Ears on.", "", "auto").await;
    engine4
        .request_colour(Some(crate::colour_mode::Colour::Red))
        .await;
    drain(&mut rx4);
    let events = run_one(&mut engine4, &mut rx4).await;
    assert_eq!(engine4.mode(), crate::vad_mode::ModeKind::Dictation);
    assert_eq!(switches(&events), vec!["resume"]);
}

#[tokio::test]
async fn test_red_is_left_by_a_colour_word() {
    let (mut engine, mut rx, _servers, _dir) = ipa_engine("White.", "", "auto").await;
    engine
        .request_colour(Some(crate::colour_mode::Colour::Red))
        .await;
    drain(&mut rx);
    run_one(&mut engine, &mut rx).await;
    assert!(engine.is_standby());
}

#[tokio::test]
async fn test_white_hears_mode_words_but_types_nothing() {
    let (mut engine, mut rx, _servers, _dir) = ipa_engine("Hello there.", "", "auto").await;
    engine
        .request_colour(Some(crate::colour_mode::Colour::White))
        .await;
    assert!(engine.is_standby());
    drain(&mut rx);
    run_one(&mut engine, &mut rx).await;
    assert!(engine.accumulated_text.is_empty());

    let (mut engine, mut rx, _servers, _dir) = ipa_engine("Yellow.", "", "auto").await;
    engine
        .request_colour(Some(crate::colour_mode::Colour::White))
        .await;
    drain(&mut rx);
    run_one(&mut engine, &mut rx).await;
    assert!(engine.in_command_mode(), "a colour word acts from white");
}

#[tokio::test]
async fn test_every_mode_but_red_and_a_decision_fades_to_white() {
    use crate::colour_mode::Colour;
    use crate::vad_mode::ModeKind;
    let long_ago = |engine: &mut StreamingEngine| {
        engine.last_activity = Instant::now() - std::time::Duration::from_secs(121);
    };
    for colour in [Colour::Orange, Colour::Yellow] {
        let (mut engine, mut rx, _servers, dir) = ipa_engine("x", "x", "auto").await;
        engine.set_idle_after(Some(std::time::Duration::from_secs(120)));
        engine.request_colour(Some(colour)).await;
        drain(&mut rx);
        // Not yet: activity was just now.
        engine.fade_when_idle();
        assert_ne!(engine.mode(), ModeKind::Standby, "{colour:?}");
        long_ago(&mut engine);
        engine.fade_when_idle();
        assert_eq!(engine.mode(), ModeKind::Standby, "{colour:?}");
        assert_eq!(markers_in(dir.path()), vec!["vad.standby"]);
        assert_eq!(
            switches(&drain(&mut rx)),
            vec!["dictation-mode", "idle"]
                .into_iter()
                .filter(|s| colour == Colour::Yellow || *s == "idle")
                .collect::<Vec<_>>()
        );
    }
    // Write mode fades too.
    let (mut engine, _rx, _servers, _dir) = ipa_engine("x", "x", "auto").await;
    engine.set_idle_after(Some(std::time::Duration::from_secs(120)));
    long_ago(&mut engine);
    engine.fade_when_idle();
    assert!(engine.is_standby());

    // Red stays red.
    let (mut engine, _rx, _servers, _dir) = ipa_engine("x", "x", "auto").await;
    engine.set_idle_after(Some(std::time::Duration::from_secs(120)));
    engine.request_colour(Some(Colour::Red)).await;
    long_ago(&mut engine);
    engine.fade_when_idle();
    assert_eq!(engine.mode(), ModeKind::Mute);

    // An open decision holds its mode.
    let (mut engine, _rx, _servers, dir) = ipa_engine("x", "x", "auto").await;
    engine.set_idle_after(Some(std::time::Duration::from_secs(120)));
    open_decision(&mut engine, dir.path(), false);
    long_ago(&mut engine);
    engine.fade_when_idle();
    assert_eq!(engine.mode(), ModeKind::Dictation);

    // 0 never fades.
    let (mut engine, _rx, _servers, _dir) = ipa_engine("x", "x", "auto").await;
    engine.set_idle_after(Some(std::time::Duration::ZERO));
    long_ago(&mut engine);
    engine.fade_when_idle();
    assert_eq!(engine.mode(), ModeKind::Dictation);
}

#[tokio::test]
async fn test_speech_keeps_a_mode_from_fading() {
    let (mut engine, _rx, _servers, _dir) = ipa_engine("x", "x", "auto").await;
    engine.set_idle_after(Some(std::time::Duration::from_secs(120)));
    engine.last_activity = Instant::now() - std::time::Duration::from_secs(500);
    feed(&mut engine, &[0.9, 0.9, 0.9]); // speaking now
    engine.fade_when_idle();
    assert_eq!(engine.mode(), crate::vad_mode::ModeKind::Dictation);
    assert!(engine.last_activity.elapsed() < std::time::Duration::from_secs(1));
}

#[test]
fn test_command_mode_language_phrases() {
    let mut config = crate::config::Config::new().unwrap();
    config.language_servers.insert(
        "ipa".into(),
        crate::config::LanguageServer {
            server: url::Url::parse("http://localhost:30193/").unwrap(),
            model: None,
            raw_text: true,
            names: Vec::new(),
        },
    );
    let (mut engine, _rx) = seq_engine();
    engine.set_language_router(crate::language::Router::new(&config, None), None, false);
    use crate::language::Request;
    let set = |c: &str| Some(Request::Set(Some(c.to_string())));
    assert_eq!(engine.language_request("Config IPA.", true), set("ipa"));
    assert_eq!(engine.language_request("English", true), set("en"));
    assert_eq!(
        engine.language_request("set language ipa", true),
        set("ipa")
    );
    // In dictation a bare name or "config" is text.
    assert_eq!(engine.language_request("English", false), None);
    assert_eq!(engine.language_request("config ipa", false), None);
}
