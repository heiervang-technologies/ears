//! The microphone level for displays (`ears feed`, foregrounder: ears RFC
//! 0005), computed from the audio the desktop VAD already captures, so no
//! display opens the mic itself.
//!
//! The level is 0..1 above the room's noise floor, which follows quiet
//! quickly and loud slowly, so the wave is speech and not the fan. Same
//! rule as `ears-overlay feed` used with its own recorder.
//!
//! [`LevelServer`] streams it as `{"level":x}` lines on
//! `$state_dir/level.sock`, 20 times a second, to whoever connects. Nothing
//! is read from clients, and a client that does not keep up is dropped:
//! the VAD never waits for a display.

use std::io::{self, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

pub const LEVEL_SOCKET: &str = "level.sock";
/// Below the noise floor plus this, the level is 0.
const ABOVE_NOISE_DB: f32 = 4.0;
/// From there to a full wave.
const SPAN_DB: f32 = 30.0;
/// dBFS of digital silence (rms 0).
const SILENT_DB: f32 = -70.0;
const TICK: Duration = Duration::from_millis(50);

/// Tracks the room's noise floor and turns each chunk's rms into a level.
#[derive(Clone, Debug, Default)]
pub struct LevelMeter {
    noise_db: Option<f32>,
}

impl LevelMeter {
    pub fn observe(&mut self, rms: f32) -> f32 {
        let db = if rms > 0.0 {
            20.0 * rms.log10()
        } else {
            SILENT_DB
        };
        let noise = match self.noise_db {
            None => db,
            Some(n) if db < n => n + (db - n) * 0.3,
            Some(n) => n + 0.03,
        };
        self.noise_db = Some(noise);
        ((db - noise - ABOVE_NOISE_DB) / SPAN_DB).clamp(0.0, 1.0)
    }
}

/// The level socket; stops and removes the socket when dropped.
pub struct LevelServer {
    path: PathBuf,
    stop: Arc<AtomicBool>,
    worker: Option<thread::JoinHandle<()>>,
}

impl LevelServer {
    /// `read` gives the current level; it is called once per tick while a
    /// client is connected.
    pub fn start(state_dir: &Path, read: impl Fn() -> f32 + Send + 'static) -> io::Result<Self> {
        let path = state_dir.join(LEVEL_SOCKET);
        // The caller holds the VAD's single-instance lock, so a socket file
        // here is a leftover of a process that died.
        let _ = std::fs::remove_file(&path);
        let listener = UnixListener::bind(&path)?;
        listener.set_nonblocking(true)?;
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        let worker = thread::Builder::new()
            .name("ears-level".into())
            .spawn(move || serve(listener, read, &stopped))?;
        Ok(Self {
            path,
            stop,
            worker: Some(worker),
        })
    }
}

impl Drop for LevelServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
        let _ = std::fs::remove_file(&self.path);
    }
}

fn serve(listener: UnixListener, read: impl Fn() -> f32, stop: &AtomicBool) {
    let mut clients: Vec<UnixStream> = Vec::new();
    let mut last: Option<f32> = None;
    while !stop.load(Ordering::SeqCst) {
        while let Ok((client, _)) = listener.accept() {
            if client.set_nonblocking(true).is_ok() {
                clients.push(client);
                last = None; // a newcomer gets the current level at once
            }
        }
        if !clients.is_empty() {
            let level = (read() * 1000.0).round() / 1000.0;
            if last != Some(level) {
                last = Some(level);
                let line = format!("{{\"level\":{level}}}\n");
                // A full buffer means the client is not reading: drop it
                // rather than queue (it reconnects when it wants more).
                clients.retain_mut(|c| c.write_all(line.as_bytes()).is_ok());
            }
        }
        thread::sleep(TICK);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};

    #[test]
    fn the_level_is_speech_above_the_noise_floor() {
        let mut m = LevelMeter::default();
        // A steady fan settles as the floor: no level.
        for _ in 0..50 {
            assert_eq!(m.observe(0.003), 0.0);
        }
        // Speech well above it fills the wave partly, a shout fully.
        let speech = m.observe(0.05);
        assert!(speech > 0.5 && speech < 1.0, "{speech}");
        assert_eq!(m.observe(0.9), 1.0);
        // Digital silence is never a negative level.
        assert_eq!(m.observe(0.0), 0.0);
    }

    #[test]
    fn the_floor_follows_quiet_quickly_and_loud_slowly() {
        // Sustained speech is not taken for the room: after a second of it
        // (31 chunks) the floor has crept up about 1 dB, so it is still loud.
        let mut m = LevelMeter::default();
        for _ in 0..20 {
            m.observe(0.002);
        }
        let first = m.observe(0.05);
        for _ in 0..30 {
            m.observe(0.05);
        }
        let later = m.observe(0.05);
        assert!(later > first - 0.05, "{first} -> {later}");
        // A room that goes quiet is followed within a few chunks.
        let mut quiet = LevelMeter::default();
        quiet.observe(0.05);
        for _ in 0..20 {
            quiet.observe(0.001);
        }
        assert!(
            quiet.observe(0.02) > 0.0,
            "the floor dropped to the quiet room"
        );
    }

    #[test]
    fn clients_get_level_lines_and_the_socket_goes_with_the_server() {
        let dir = tempfile::tempdir().unwrap();
        let server = LevelServer::start(dir.path(), || 0.25).unwrap();
        let path = dir.path().join(LEVEL_SOCKET);
        let client = UnixStream::connect(&path).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let mut line = String::new();
        BufReader::new(client).read_line(&mut line).unwrap();
        assert_eq!(line, "{\"level\":0.25}\n");
        drop(server);
        assert!(!path.exists());
    }

    #[test]
    fn a_leftover_socket_is_replaced() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(LEVEL_SOCKET), b"").unwrap();
        let _server = LevelServer::start(dir.path(), || 0.0).unwrap();
    }
}
