//! Whisper.cpp client implementation
//!
//! This module provides a client for communicating with a whisper.cpp server.
//! It handles health checks, transcription requests, and includes retry logic
//! with exponential backoff.

use backon::{BackoffBuilder, ExponentialBuilder, Retryable};
use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
use reqwest::{multipart, Client};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::Arc;

/// Standard PCM WAV header size in bytes.
///
/// Files at or below this size contain zero audio samples. Sending such files
/// crashes some ASR backends (e.g. Qwen3-ASR ValueError).
pub const WAV_HEADER_SIZE: u64 = 44;
use std::time::Duration;
use thiserror::Error;
use tracing::{debug, info, warn};

/// Errors that can occur when using the WhisperClient
#[derive(Error, Debug)]
pub enum WhisperError {
    #[error("Failed to connect to whisper server: {0}")]
    ConnectionError(String),

    #[error("Transcription request failed: {0}")]
    TranscriptionError(String),

    #[error("Invalid audio file: {0}")]
    InvalidAudioFile(String),

    #[error("Invalid client configuration: {0}")]
    ConfigurationError(String),

    #[error("Server returned empty transcription")]
    EmptyTranscription,

    #[error("HTTP request failed: {0}")]
    HttpError(#[from] reqwest::Error),

    #[error("IO error: {0}")]
    IoError(#[from] std::io::Error),

    #[error("JSON parsing error: {0}")]
    JsonError(#[from] serde_json::Error),
}

/// Response from the whisper.cpp inference endpoint
#[derive(Debug, Deserialize, Serialize)]
struct TranscriptionResponse {
    /// The transcribed text
    text: String,
}

/// Minimal chat-completions response shape (used for the grammar path).
#[derive(Debug, Deserialize)]
struct ChatCompletionResponse {
    choices: Vec<ChatChoice>,
}

#[derive(Debug, Deserialize)]
struct ChatChoice {
    message: ChatMessage,
}

#[derive(Debug, Deserialize)]
struct ChatMessage {
    content: Option<String>,
}

/// Results with at most this many words are checked for actual speech
/// (see `WhisperClient::hears_speech`).
pub(crate) const NO_SPEECH_CHECK_MAX_WORDS: usize = 3;

/// Bytes per millisecond of the audio ears sends: mono PCM16 at
/// [`crate::pcm::SAMPLE_RATE`]. Only used to estimate a segment's length.
const PCM16_BYTES_PER_MS: u64 = crate::pcm::SAMPLE_RATE as u64 * 2 / 1000;

/// Client for interacting with whisper.cpp server
#[derive(Clone)]
pub struct WhisperClient {
    /// HTTP client
    client: Client,
    /// Base URL of the whisper.cpp server
    server_url: String,
    /// Language code for transcription (None = auto-detect)
    language: Option<String>,
    /// API key for authenticated services (None = no auth)
    api_key: Option<String>,
    /// Model name for transcription (None = server default)
    model: Option<String>,
    /// Prompt for context biasing (None = no prompt)
    prompt: Option<String>,
    filter_silence_artifacts: bool,
    /// Model for the no-speech check: resolved once from the config or the
    /// server's model list; `None` inside when the server cannot do it.
    check_model: Arc<tokio::sync::OnceCell<Option<String>>>,
    /// Maximum number of retry attempts
    max_retries: u32,
    /// Initial backoff delay in milliseconds
    initial_backoff_ms: u64,
    /// Maximum backoff delay in milliseconds
    max_backoff_ms: u64,
    /// Audio up to this long (ms) gets its no-speech check sent alongside
    /// the transcription instead of after it; 0 keeps the check serial.
    speech_check_overlap_ms: u64,
}

impl WhisperClient {
    /// Creates a new WhisperClient with default retry settings
    ///
    /// # Arguments
    /// * `server_url` - Base URL of the whisper.cpp server (e.g., "http://localhost:8178")
    ///
    /// # Example
    /// ```
    /// use ears::WhisperClient;
    ///
    /// let client = WhisperClient::new("http://localhost:8178");
    /// ```
    pub fn new(server_url: impl Into<String>) -> Self {
        Self {
            client: Client::builder()
                .connect_timeout(Duration::from_secs(2))
                .timeout(Duration::from_secs(30))
                // A pooled connection can die quietly (a wifi hop, a NAT,
                // a restarted pod); do not keep idle ones long, and probe.
                .pool_idle_timeout(Duration::from_secs(15))
                .tcp_keepalive(Duration::from_secs(10))
                .build()
                .expect("Failed to build HTTP client"),
            server_url: server_url.into(),
            language: None,
            api_key: None,
            model: None,
            prompt: None,
            filter_silence_artifacts: true,
            check_model: Arc::new(tokio::sync::OnceCell::new()),
            max_retries: 3,
            initial_backoff_ms: 100,
            max_backoff_ms: 5000,
            speech_check_overlap_ms: 0,
        }
    }

    /// Enable known silence-hallucination heuristics (default: true).
    /// Disable to retain legitimate utterances such as "Thank you".
    pub fn with_silence_filter(mut self, enabled: bool) -> Self {
        self.filter_silence_artifacts = enabled;
        self
    }

    /// Send the no-speech check (see [`Self::hears_speech`]) together with
    /// the transcription when the audio is at most `ms` long, rather than
    /// after the transcript comes back short. A short result then costs one
    /// round trip instead of two; a longer one discards the check. Unsure
    /// segments (`verify`) always need the check and overlap whenever this
    /// is non-zero. 0 (the default) keeps the check serial.
    pub fn with_speech_check_overlap_ms(mut self, ms: u64) -> Self {
        self.speech_check_overlap_ms = ms;
        self
    }

    /// Sets the language for transcription
    ///
    /// # Arguments
    /// * `language` - Language code (e.g., "en", "no") or None for auto-detect
    pub fn with_language(mut self, language: Option<String>) -> Self {
        self.language = language;
        self
    }

    /// Sets the API key for authenticated ASR services
    ///
    /// When set, adds an `Authorization: Bearer {key}` header to all requests.
    /// When None, no authorization header is sent (default).
    pub fn with_api_key(mut self, api_key: Option<String>) -> Self {
        self.api_key = api_key;
        self
    }

    /// Sets the model name for transcription
    ///
    /// When set, includes a `model` field in the multipart form.
    /// When None, no model field is sent (server uses its default).
    pub fn with_model(mut self, model: Option<String>) -> Self {
        self.model = model;
        self
    }

    /// Sets the prompt for context biasing
    ///
    /// When set, includes a `prompt` field in the multipart form.
    /// Use this to pass entity names, acronyms, or domain-specific terms
    /// that should be recognized correctly (e.g., "vLLM, PyTorch, Safetensors").
    pub fn with_prompt(mut self, prompt: Option<String>) -> Self {
        self.prompt = prompt;
        self
    }

    /// Creates a new WhisperClient with custom retry settings
    ///
    /// # Arguments
    /// * `server_url` - Base URL of the whisper.cpp server
    /// * `max_retries` - Retries after the initial attempt (zero sends once)
    /// * `initial_backoff_ms` - Initial backoff delay in milliseconds
    /// * `max_backoff_ms` - Maximum backoff delay in milliseconds
    pub fn with_retry_config(
        server_url: impl Into<String>,
        max_retries: u32,
        initial_backoff_ms: u64,
        max_backoff_ms: u64,
    ) -> Self {
        Self {
            client: Client::builder()
                .connect_timeout(Duration::from_secs(2))
                .timeout(Duration::from_secs(30))
                // A pooled connection can die quietly (a wifi hop, a NAT,
                // a restarted pod); do not keep idle ones long, and probe.
                .pool_idle_timeout(Duration::from_secs(15))
                .tcp_keepalive(Duration::from_secs(10))
                .build()
                .expect("Failed to build HTTP client"),
            server_url: server_url.into(),
            language: None,
            api_key: None,
            model: None,
            prompt: None,
            filter_silence_artifacts: true,
            check_model: Arc::new(tokio::sync::OnceCell::new()),
            max_retries,
            initial_backoff_ms,
            max_backoff_ms,
            speech_check_overlap_ms: 0,
        }
    }

    fn authenticated(&self, request: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        match &self.api_key {
            Some(key) => request.bearer_auth(key),
            None => request,
        }
    }

    /// The model's own tokens for `text`, as the byte length of each in
    /// order, from the server's `/tokenize` (vLLM; byte-level BPE token
    /// strings). `None` when the server cannot tokenize, or its tokens do
    /// not add up to `text` exactly.
    pub async fn token_byte_lengths(&self, text: &str) -> Option<Vec<usize>> {
        #[derive(Deserialize)]
        struct Tokenized {
            token_strs: Option<Vec<String>>,
        }
        let mut body = serde_json::json!({
            "prompt": text,
            "add_special_tokens": false,
            "return_token_strs": true,
        });
        if let Some(model) = &self.model {
            body["model"] = serde_json::Value::String(model.clone());
        }
        let url = format!("{}/tokenize", self.server_url.trim_end_matches('/'));
        let response = self
            .authenticated(self.client.post(&url))
            .json(&body)
            .send()
            .await
            .ok()?;
        if !response.status().is_success() {
            return None;
        }
        let strs = response.json::<Tokenized>().await.ok()?.token_strs?;
        let lens: Vec<usize> = strs.iter().map(|t| byte_level_len(t)).collect();
        (lens.iter().sum::<usize>() == text.len()).then_some(lens)
    }

    /// Checks if the whisper server is healthy and responding
    ///
    /// # Returns
    /// * `Ok(())` if the server is healthy
    /// * `Err(WhisperError)` if the server is not responding or unhealthy
    ///
    /// # Example
    /// ```no_run
    /// # use ears::WhisperClient;
    /// # async fn example() -> Result<(), Box<dyn std::error::Error>> {
    /// let client = WhisperClient::new("http://localhost:8178");
    /// client.health_check().await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn health_check(&self) -> Result<(), WhisperError> {
        let start = std::time::Instant::now();
        let base = self.server_url.trim_end_matches('/');

        // Try /health first (local whisper servers)
        let health_url = format!("{}/health", base);
        debug!("Performing health check on {}", health_url);

        let request = self.authenticated(self.client.get(&health_url));

        match request.send().await {
            Ok(response) if response.status().is_success() => {
                info!(
                    "Whisper server is healthy (via /health) in {:?}",
                    start.elapsed()
                );
                return Ok(());
            }
            _ => {}
        }

        // Fall back to /v1/models (cloud APIs like Groq)
        let models_url = format!("{}/v1/models", base);
        debug!("Health check fallback: trying {}", models_url);

        let request = self.authenticated(self.client.get(&models_url));

        let response = request
            .send()
            .await
            .map_err(|e| WhisperError::ConnectionError(e.to_string()))?;

        if response.status().is_success() {
            info!(
                "Whisper server is healthy (via /v1/models) in {:?}",
                start.elapsed()
            );
            Ok(())
        } else {
            Err(WhisperError::ConnectionError(format!(
                "Server returned status: {}",
                response.status()
            )))
        }
    }

    /// Transcribes an audio file using the whisper server
    ///
    /// This method includes automatic retry logic with exponential backoff.
    /// Silence artifacts like "Thank you." are filtered out.
    ///
    /// # Arguments
    /// * `audio_path` - Path to the audio file (WAV format, 16kHz, mono, 16-bit PCM)
    ///
    /// # Returns
    /// * `Ok(String)` - The transcribed text
    /// * `Err(WhisperError)` - If transcription fails
    ///
    /// # Example
    /// ```no_run
    /// # use ears::WhisperClient;
    /// # async fn example() -> Result<(), Box<dyn std::error::Error>> {
    /// let client = WhisperClient::new("http://localhost:8178");
    /// let text = client.transcribe("/path/to/recording.wav").await?;
    /// println!("Transcribed: {}", text);
    /// # Ok(())
    /// # }
    /// ```
    pub async fn transcribe(&self, audio_path: impl AsRef<Path>) -> Result<String, WhisperError> {
        self.transcribe_with_grammar(audio_path, None).await
    }

    /// Transcribes an audio file, optionally constraining output to a grammar.
    ///
    /// When `grammar` is `None` this is identical to [`WhisperClient::transcribe`]
    /// — a multipart POST to `/v1/audio/transcriptions`.
    ///
    /// When `grammar` is `Some(gbnf)` the request is routed to the
    /// chat-completions endpoint instead (audio as a base64 `input_audio` part
    /// plus `structured_outputs.grammar`), because vLLM's transcription endpoint
    /// does not support guided decoding — only chat-completions does. This is
    /// how "bash mode" biases spoken commands toward valid shell syntax.
    ///
    /// # Arguments
    /// * `audio_path` - Path to the audio file (WAV, 16kHz, mono, 16-bit PCM)
    /// * `grammar` - Optional GBNF grammar to constrain the transcription
    pub async fn transcribe_with_grammar(
        &self,
        audio_path: impl AsRef<Path>,
        grammar: Option<&str>,
    ) -> Result<String, WhisperError> {
        self.transcribe_checked(audio_path, grammar, false).await
    }

    /// Like [`Self::transcribe_with_grammar`]. With `verify`, the result is
    /// kept only if the model is asked and hears speech, whatever its
    /// length: for audio the VAD itself was unsure about.
    pub async fn transcribe_checked(
        &self,
        audio_path: impl AsRef<Path>,
        grammar: Option<&str>,
        verify: bool,
    ) -> Result<String, WhisperError> {
        self.checked(audio_path.as_ref(), grammar, verify, self.prompt.as_deref())
            .await
    }

    /// Transcribe with `context` (the phrases the caller listens for, see
    /// [`crate::cs::context`]) as the prompt in place of the configured one.
    /// With a context the model sometimes hears nothing in a short phrase it
    /// gets right without one, or writes the context out: then the audio is
    /// transcribed again as by [`Self::transcribe_checked`]. Without a
    /// context this is [`Self::transcribe_checked`].
    pub async fn transcribe_with_context(
        &self,
        audio_path: impl AsRef<Path>,
        verify: bool,
        context: Option<&str>,
    ) -> Result<String, WhisperError> {
        let path = audio_path.as_ref();
        let Some(context) = context else {
            return self.transcribe_checked(path, None, verify).await;
        };
        match self.checked(path, None, verify, Some(context)).await {
            Ok(text) if !crate::cs::context::is_echo(&text, context) => return Ok(text),
            Ok(text) => info!(
                "The ASR wrote out the context ({:?}); again without it",
                text
            ),
            Err(WhisperError::EmptyTranscription) => {
                debug!("Nothing heard with the context; again without it")
            }
            Err(e) => return Err(e),
        }
        self.transcribe_checked(path, None, verify).await
    }

    async fn checked(
        &self,
        path: &Path,
        grammar: Option<&str>,
        verify: bool,
        prompt: Option<&str>,
    ) -> Result<String, WhisperError> {
        // Validate audio file exists and has content
        let bytes = self.validate_audio_file(path).await?;
        let audio_ms = bytes.saturating_sub(crate::WAV_HEADER_SIZE) / PCM16_BYTES_PER_MS;

        debug!(
            "Transcribing audio file: {} (grammar: {})",
            path.display(),
            grammar.is_some()
        );

        // A result the check could drop: unsure audio, or audio short enough
        // to come back as a few words. Sending the check now saves a round
        // trip after the transcript.
        let overlap = self.speech_check_overlap_ms > 0
            && grammar.is_none()
            && (verify
                || (self.filter_silence_artifacts && audio_ms <= self.speech_check_overlap_ms));

        let transcription = self.transcribe_retrying(path, grammar, prompt);
        let (text, early) = if overlap {
            let check = self.hears_speech(path, true);
            tokio::pin!(transcription, check);
            tokio::select! {
                heard = &mut check => {
                    // Unsure audio the model does not hear as speech is
                    // dropped whatever its transcript: do not wait for it.
                    // A transcription stuck on a dead connection held the
                    // VAD loop until its audio backlog overflowed (2026-12-02).
                    if verify && heard != Some(true) {
                        info!("Dropping unsure audio: not confirmed as speech");
                        return Err(WhisperError::EmptyTranscription);
                    }
                    (transcription.await?, Some(heard))
                }
                text = &mut transcription => (text?, Some(check.await)),
            }
        } else {
            (transcription.await?, None)
        };

        // Filter silence artifacts
        let filtered = self.filter_silence_artifacts(&text);

        if filtered.is_empty() {
            return Err(WhisperError::EmptyTranscription);
        }

        let needs_check = grammar.is_none()
            && (verify
                || (self.filter_silence_artifacts
                    && filtered.split_whitespace().count() <= NO_SPEECH_CHECK_MAX_WORDS));
        let heard = match (needs_check, early) {
            (false, Some(_)) => {
                debug!("Overlapped no-speech check not needed: {:?}", filtered);
                None
            }
            (false, None) => None,
            (true, Some(heard)) => heard,
            (true, None) => self.hears_speech(path, false).await,
        };

        if verify {
            if grammar.is_some() || heard != Some(true) {
                info!("Dropping {:?}: not confirmed as speech", filtered);
                return Err(WhisperError::EmptyTranscription);
            }
        } else if needs_check && heard == Some(false) {
            info!("Dropping {:?}: the model hears no speech", filtered);
            return Err(WhisperError::EmptyTranscription);
        }

        Ok(filtered)
    }

    /// One transcription, retried with backoff.
    async fn transcribe_retrying(
        &self,
        path: &Path,
        grammar: Option<&str>,
        prompt: Option<&str>,
    ) -> Result<String, WhisperError> {
        (|| async {
            match grammar {
                Some(g) => self.transcribe_chat_internal(path, g).await,
                None => self.transcribe_internal(path, prompt).await,
            }
        })
        .retry(self.create_backoff())
        .when(|error| {
            warn!("Transcription attempt failed: {}", error);
            !matches!(error, WhisperError::ConfigurationError(_))
        })
        .await
    }

    /// Whether silence-artifact filtering and the short-result no-speech check
    /// are enabled on this client.
    pub(crate) fn filters_silence_artifacts(&self) -> bool {
        self.filter_silence_artifacts
    }

    /// Segment duration threshold below which the no-speech check is overlapped
    /// concurrently with transcription / stream final.
    pub(crate) fn speech_check_overlap_ms(&self) -> u64 {
        self.speech_check_overlap_ms
    }

    /// Filter silence artifacts using this client's configured rules.
    pub(crate) fn filter_silence(&self, text: &str) -> String {
        self.filter_silence_artifacts(text)
    }

    /// Ask the model, without a forced language, whether `wav_bytes` holds
    /// speech at all. Same semantics as [`Self::hears_speech`], without disk I/O.
    pub(crate) async fn hears_speech_wav(
        &self,
        wav_bytes: &[u8],
        overlapped: bool,
    ) -> Option<bool> {
        let start = std::time::Instant::now();
        let heard = self.hears_speech_wav_inner(wav_bytes).await;
        info!(
            "No-speech check took {:?} ({}): {}",
            start.elapsed(),
            if overlapped { "overlapped" } else { "serial" },
            match heard {
                Some(true) => "speech",
                Some(false) => "no speech",
                None => "unavailable",
            }
        );
        heard
    }

    /// Ask the model, without a forced language, whether the audio holds
    /// speech at all.
    ///
    /// With a language pinned, Qwen3-ASR must write a transcript, and on
    /// silence, breath or a click it writes "Okay." or "Oh.". Left to detect
    /// the language itself it answers `language None` for all of them, while
    /// short real words ("Yes.", "Stop.") still come back as English. Only
    /// short results are checked, since those are the only ones such noise
    /// produces. `None`: the server cannot answer (no chat endpoint, no
    /// model list, error), so the transcript stands.
    ///
    /// `overlapped`: sent alongside the transcription rather than after it;
    /// only reported in the timing log line.
    async fn hears_speech(&self, path: &Path, overlapped: bool) -> Option<bool> {
        let start = std::time::Instant::now();
        let heard = self.hears_speech_inner(path).await;
        info!(
            "No-speech check took {:?} ({}): {}",
            start.elapsed(),
            if overlapped { "overlapped" } else { "serial" },
            match heard {
                Some(true) => "speech",
                Some(false) => "no speech",
                None => "unavailable",
            }
        );
        heard
    }

    async fn hears_speech_inner(&self, path: &Path) -> Option<bool> {
        let audio = tokio::fs::read(path).await.ok()?;
        self.hears_speech_wav_inner(&audio).await
    }

    async fn hears_speech_wav_inner(&self, audio: &[u8]) -> Option<bool> {
        let model = self
            .check_model
            .get_or_init(|| async {
                match &self.model {
                    Some(model) => Some(model.clone()),
                    None => self.server_model().await,
                }
            })
            .await
            .clone()?;
        let body = serde_json::json!({
            "model": model,
            "messages": [{
                "role": "user",
                "content": [{"type": "input_audio",
                             "input_audio": {"data": BASE64.encode(audio), "format": "wav"}}]
            }],
            "max_tokens": 16,
            "temperature": 0.0,
        });
        let url = format!(
            "{}/v1/chat/completions",
            self.server_url.trim_end_matches('/')
        );
        let response = self
            .authenticated(self.client.post(&url).json(&body))
            .timeout(Duration::from_secs(5))
            .send()
            .await
            .ok()?;
        if !response.status().is_success() {
            debug!("No-speech check unavailable: {}", response.status());
            return None;
        }
        let completion: ChatCompletionResponse = response.json().await.ok()?;
        let raw = completion.choices.into_iter().next()?.message.content?;
        let (header, _) = raw.split_once("<asr_text>")?;
        Some(header.trim() != "language None")
    }

    /// First model the server lists, if it has an OpenAI model list.
    pub async fn server_model(&self) -> Option<String> {
        let url = format!("{}/v1/models", self.server_url.trim_end_matches('/'));
        let response = self
            .authenticated(self.client.get(&url))
            .timeout(Duration::from_secs(2))
            .send()
            .await
            .ok()?;
        if !response.status().is_success() {
            return None;
        }
        let models: serde_json::Value = response.json().await.ok()?;
        models["data"][0]["id"].as_str().map(str::to_string)
    }

    /// Single-attempt transcription for previews (ghost partials).
    ///
    /// No retries and a short deadline: a preview that is late is worthless,
    /// and a retrying preview would hold up the next, fresher one.
    pub async fn transcribe_preview(
        &self,
        audio_path: impl AsRef<Path>,
        grammar: Option<&str>,
        deadline: Duration,
    ) -> Result<String, WhisperError> {
        let path = audio_path.as_ref();
        self.validate_audio_file(path).await?;
        let attempt = async {
            match grammar {
                Some(g) => self.transcribe_chat_internal(path, g).await,
                None => self.transcribe_internal(path, self.prompt.as_deref()).await,
            }
        };
        let text = tokio::time::timeout(deadline, attempt)
            .await
            .map_err(|_| WhisperError::TranscriptionError("preview timed out".to_string()))??;
        let filtered = self.filter_silence_artifacts(&text);
        if filtered.is_empty() {
            return Err(WhisperError::EmptyTranscription);
        }
        Ok(filtered)
    }

    /// Validates that an audio file exists and contains audio data; returns
    /// its size in bytes.
    async fn validate_audio_file(&self, path: &Path) -> Result<u64, WhisperError> {
        if !path.exists() {
            return Err(WhisperError::InvalidAudioFile(format!(
                "File does not exist: {}",
                path.display()
            )));
        }

        let metadata = tokio::fs::metadata(path).await?;

        if metadata.len() <= crate::WAV_HEADER_SIZE {
            return Err(WhisperError::InvalidAudioFile(format!(
                "File contains no audio data ({} bytes): {}",
                metadata.len(),
                path.display()
            )));
        }

        debug!(
            "Audio file validated: {} ({} bytes)",
            path.display(),
            metadata.len()
        );
        Ok(metadata.len())
    }

    /// Internal transcription logic without retry
    async fn transcribe_internal(
        &self,
        path: &Path,
        prompt: Option<&str>,
    ) -> Result<String, WhisperError> {
        let start = std::time::Instant::now();
        let base = self.server_url.trim_end_matches('/');
        let url = format!("{}/v1/audio/transcriptions", base);
        debug!("Sending transcription request to {}", url);

        // Read audio file
        let audio_data = tokio::fs::read(path).await?;

        // Create multipart form
        let file_part = multipart::Part::bytes(audio_data)
            .file_name("recording.wav")
            .mime_str("audio/wav")
            .map_err(|e| WhisperError::TranscriptionError(e.to_string()))?;

        let mut form = multipart::Form::new()
            .part("file", file_part)
            .text("response_format", "json");

        // Add language parameter only if explicitly set (otherwise auto-detect)
        if let Some(ref lang) = self.language {
            debug!("Using language: {}", lang);
            form = form.text("language", lang.clone());
        }

        // Add model parameter only if explicitly set (otherwise server default)
        if let Some(ref model) = self.model {
            debug!("Using model: {}", model);
            form = form.text("model", model.clone());
        }

        // Add prompt for context biasing (entity names, acronyms, etc.)
        if let Some(prompt) = prompt.filter(|p| !p.trim().is_empty()) {
            debug!("Using prompt: {}", prompt);
            form = form.text("prompt", prompt.to_string());
        }

        // Send request
        let request = self.authenticated(self.client.post(&url).multipart(form));

        let response = request
            .send()
            .await
            .map_err(|e| WhisperError::TranscriptionError(e.to_string()))?;

        if !response.status().is_success() {
            return Err(WhisperError::TranscriptionError(format!(
                "Server returned status: {}",
                response.status()
            )));
        }

        // Parse response
        let transcription: TranscriptionResponse = response.json().await?;
        info!(
            "Whisper API call completed in {:?}: \"{}\"",
            start.elapsed(),
            transcription.text
        );

        Ok(transcription.text)
    }

    /// Grammar-constrained transcription via the chat-completions endpoint.
    ///
    /// vLLM's `/v1/audio/transcriptions` endpoint does not wire guided decoding
    /// into sampling params (`vllm_xargs` is passed opaquely as `extra_args`),
    /// so constrained decoding must go through `/v1/chat/completions`, which
    /// supports `structured_outputs.grammar`. The audio is sent as a base64
    /// `input_audio` content part.
    ///
    /// The model prefixes its output with a `language <Lang><asr_text>` scaffold
    /// (which the grammar must allow — see `grammars/bash.gbnf`); we strip
    /// everything up to and including `<asr_text>` from the response.
    async fn transcribe_chat_internal(
        &self,
        path: &Path,
        grammar: &str,
    ) -> Result<String, WhisperError> {
        let start = std::time::Instant::now();
        let base = self.server_url.trim_end_matches('/');
        let url = format!("{}/v1/chat/completions", base);
        debug!("Sending grammar-constrained request to {}", url);

        // Chat completions requires a model name; bash mode can't work without one.
        let model = self.model.as_deref().ok_or_else(|| {
            WhisperError::ConfigurationError(
                "grammar-constrained (bash) mode requires a configured model".to_string(),
            )
        })?;

        let audio_data = tokio::fs::read(path).await?;
        let audio_b64 = BASE64.encode(&audio_data);

        // `max_tokens` is a hard backstop against runaway token loops the grammar
        // can otherwise produce on unintelligible audio.
        let body = serde_json::json!({
            "model": model,
            "messages": [{
                "role": "user",
                "content": [
                    {"type": "input_audio", "input_audio": {"data": audio_b64, "format": "wav"}},
                    {"type": "text", "text": "Transcribe the audio."}
                ]
            }],
            "max_tokens": 64,
            "temperature": 0.0,
            "structured_outputs": {"grammar": grammar}
        });

        let request = self.authenticated(self.client.post(&url).json(&body));

        let response = request
            .send()
            .await
            .map_err(|e| WhisperError::TranscriptionError(e.to_string()))?;

        if !response.status().is_success() {
            return Err(WhisperError::TranscriptionError(format!(
                "Server returned status: {}",
                response.status()
            )));
        }

        let completion: ChatCompletionResponse = response.json().await?;
        let raw = completion
            .choices
            .into_iter()
            .next()
            .and_then(|c| c.message.content)
            .ok_or_else(|| {
                WhisperError::TranscriptionError(
                    "ASR response is missing string message.content".into(),
                )
            })?;

        let text = Self::strip_asr_scaffold(&raw);

        // Reject degenerate runaway output (e.g. "lndirdirdir...") rather than
        // typing garbage into the user's terminal.
        if Self::looks_degenerate(text) {
            warn!("Discarding degenerate grammar output: {:?}", text);
            return Ok(String::new());
        }

        info!(
            "Grammar-constrained call completed in {:?}: \"{}\"",
            start.elapsed(),
            text
        );

        Ok(text.to_string())
    }

    /// Strip the Qwen3-ASR `language <Lang><asr_text>` scaffold and any trailing
    /// sentence punctuation, leaving just the command text.
    fn strip_asr_scaffold(raw: &str) -> &str {
        let body = match raw.split_once("<asr_text>") {
            Some((_, rest)) => rest,
            None => raw,
        };
        body.trim().trim_end_matches(['.', '。'])
    }

    /// Heuristic: detect runaway repetition that the grammar can emit on
    /// unintelligible audio (a single long token with a short substring repeated
    /// many times). Such output is never a real command.
    fn looks_degenerate(text: &str) -> bool {
        // A single "word" longer than this is almost certainly a runaway loop;
        // real commands break into space-separated tokens well before this.
        const MAX_TOKEN_LEN: usize = 40;
        text.split_whitespace().any(|tok| tok.len() > MAX_TOKEN_LEN)
    }

    /// Filters out common silence artifacts from whisper.cpp and Qwen3-ASR
    fn filter_silence_artifacts(&self, text: &str) -> String {
        let trimmed = text.trim();
        if !self.filter_silence_artifacts {
            return trimmed.to_string();
        }

        // Common silence artifacts from whisper.cpp and Qwen3-ASR
        let silence_patterns = [
            "Thank you.",
            "Thank you",
            "Thanks for watching.",
            "Thanks for watching",
            "啊！",
            "嗯。",
        ];

        // Check if the entire text is just a silence artifact
        if silence_patterns.contains(&trimmed) {
            debug!("Filtered silence artifact: {}", trimmed);
            return String::new();
        }

        // Filter Chinese-only text when language is not Chinese.
        // Qwen3-ASR hallucinates Chinese characters on silence when the
        // configured language is non-Chinese.
        if self.is_chinese_artifact(trimmed) {
            debug!("Filtered Chinese silence artifact: {}", trimmed);
            return String::new();
        }

        trimmed.to_string()
    }

    /// Returns true if the text is entirely CJK characters/punctuation and the
    /// configured language is not Chinese.
    fn is_chinese_artifact(&self, text: &str) -> bool {
        if text.is_empty() {
            return false;
        }

        // If language is explicitly Chinese, don't filter
        if let Some(ref lang) = self.language {
            let lang_lower = lang.to_lowercase();
            if lang_lower == "zh" || lang_lower.starts_with("zh-") || lang_lower == "chinese" {
                return false;
            }
        }

        // Common hallucination filler characters from ASR models
        let filler_chars = ['啊', '嗯', '呃', '哦', '噢', '哎', '哇', '呀', '吧', '呢'];

        // It's considered a Chinese artifact if all characters are whitespace,
        // non-alphanumeric symbols/punctuation, or specific CJK filler characters,
        // AND it contains at least one CJK filler character.
        let mut has_filler = false;
        let all_allowed = text.chars().all(|c| {
            if filler_chars.contains(&c) {
                has_filler = true;
                true
            } else if c.is_alphanumeric() {
                // If it's a letter/number (including non-filler Chinese characters like '下'), reject
                false
            } else {
                // Allow all punctuation/whitespace (including CJK punctuation like 。)
                true
            }
        });

        has_filler && all_allowed
    }

    /// Preserve the retry policy: initial attempt plus max_retries, 1.5x
    /// nominal growth capped at max_interval, +/-50% jitter, and no retry
    /// scheduled beyond 30 seconds including time spent in failed requests.
    fn create_backoff(&self) -> impl backon::Backoff {
        let started = tokio::time::Instant::now();
        ExponentialBuilder::default()
            .with_min_delay(Duration::from_millis(self.initial_backoff_ms))
            .with_max_delay(Duration::from_millis(self.max_backoff_ms))
            .with_factor(1.5)
            .with_max_times(self.max_retries as usize)
            .build()
            .map(|delay| delay.mul_f64(0.5 + fastrand::f64()))
            .take_while(move |delay| {
                started.elapsed().saturating_add(*delay) <= Duration::from_secs(30)
            })
    }
}

/// How many bytes of text a byte-level BPE token string stands for (GPT-2 /
/// Qwen style: each byte is drawn as one printable char, e.g. "Ġ" for a
/// space; printable ASCII and Latin-1 bytes as themselves, the other bytes
/// shifted up to U+0100..). Every char is one byte.
fn byte_level_len(token: &str) -> usize {
    token.chars().count()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn retry_budget_includes_failed_request_time() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let attempts = AtomicUsize::new(0);
        let client = WhisperClient::with_retry_config("http://localhost", 10, 10_000, 10_000);
        let started = tokio::time::Instant::now();
        let result: Result<(), ()> = (|| async {
            attempts.fetch_add(1, Ordering::SeqCst);
            tokio::time::sleep(Duration::from_secs(29)).await;
            Err(())
        })
        .retry(client.create_backoff())
        .await;
        assert!(result.is_err());
        assert_eq!(attempts.load(Ordering::SeqCst), 1);
        assert_eq!(started.elapsed(), Duration::from_secs(29));
    }

    #[tokio::test(start_paused = true)]
    async fn cancelling_retry_sleep_prevents_later_attempts() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let attempts = AtomicUsize::new(0);
        let client = WhisperClient::with_retry_config("http://localhost", 10, 10_000, 10_000);
        let operation = (|| async {
            attempts.fetch_add(1, Ordering::SeqCst);
            Err::<(), ()>(())
        })
        .retry(client.create_backoff());
        assert!(tokio::time::timeout(Duration::from_secs(1), operation)
            .await
            .is_err());
        tokio::time::advance(Duration::from_secs(60)).await;
        assert_eq!(attempts.load(Ordering::SeqCst), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn retry_intervals_preserve_growth_cap_jitter_and_count() {
        let client = WhisperClient::with_retry_config("http://localhost", 4, 100, 200);
        let delays: Vec<_> = client.create_backoff().collect();
        assert_eq!(delays.len(), 4);
        for (delay, nominal) in delays.into_iter().zip([100, 150, 200, 200]) {
            assert!(delay >= Duration::from_millis(nominal / 2));
            assert!(delay <= Duration::from_millis(nominal * 3 / 2));
        }
    }

    #[test]
    fn test_client_creation() {
        let client = WhisperClient::new("http://localhost:8178");
        assert_eq!(client.server_url, "http://localhost:8178");
        assert_eq!(client.max_retries, 3);
    }

    #[test]
    fn test_client_with_custom_retry() {
        let client = WhisperClient::with_retry_config("http://localhost:8178", 5, 200, 10000);
        assert_eq!(client.max_retries, 5);
        assert_eq!(client.initial_backoff_ms, 200);
        assert_eq!(client.max_backoff_ms, 10000);
    }

    #[test]
    fn test_filter_silence_artifacts() {
        let client = WhisperClient::new("http://localhost:8178");

        // Should filter exact matches
        assert_eq!(client.filter_silence_artifacts("Thank you."), "");
        assert_eq!(client.filter_silence_artifacts("Thank you"), "");
        assert_eq!(client.filter_silence_artifacts("Thanks for watching."), "");

        // Should filter Qwen3-ASR Chinese artifacts
        assert_eq!(client.filter_silence_artifacts("啊！"), "");
        assert_eq!(client.filter_silence_artifacts("嗯。"), "");

        // Should filter Qwen3-ASR Chinese artifacts with standard punctuation
        assert_eq!(client.filter_silence_artifacts("啊!"), "");
        assert_eq!(client.filter_silence_artifacts("嗯."), "");
        assert_eq!(client.filter_silence_artifacts("嗯..."), "");
        assert_eq!(client.filter_silence_artifacts("  啊 !  "), "");

        // Should keep real transcriptions
        assert_eq!(
            client.filter_silence_artifacts("Hello world"),
            "Hello world"
        );
        assert_eq!(
            client.filter_silence_artifacts("  Test message  "),
            "Test message"
        );

        // Should keep valid Chinese dictations even if short
        assert_eq!(client.filter_silence_artifacts("你好世界"), "你好世界");
        assert_eq!(client.filter_silence_artifacts("下车搵架。"), "下车搵架。");
        assert_eq!(
            client.filter_silence_artifacts("这是一个测试"),
            "这是一个测试"
        );

        // Should not filter partial matches
        assert_eq!(
            client.filter_silence_artifacts("Thank you for your help"),
            "Thank you for your help"
        );

        // Should not filter mixed Chinese+Latin text (likely real transcription)
        assert_eq!(client.filter_silence_artifacts("Hello 你好"), "Hello 你好");
    }

    #[test]
    fn test_filter_silence_artifacts_chinese_language() {
        // When language is Chinese, Chinese text should NOT be filtered
        let client =
            WhisperClient::new("http://localhost:8178").with_language(Some("zh".to_string()));

        assert_eq!(client.filter_silence_artifacts("你好世界"), "你好世界");
        assert_eq!(
            client.filter_silence_artifacts("这是一个测试"),
            "这是一个测试"
        );

        // But exact silence patterns are still filtered
        assert_eq!(client.filter_silence_artifacts("Thank you."), "");
        // Qwen3 artifacts are exact-match filtered regardless of language
        assert_eq!(client.filter_silence_artifacts("啊！"), "");
        assert_eq!(client.filter_silence_artifacts("嗯。"), "");
    }

    #[test]
    fn test_strip_asr_scaffold() {
        // Strips the Qwen3-ASR scaffold and trailing sentence punctuation.
        assert_eq!(
            WhisperClient::strip_asr_scaffold("language English<asr_text>git status."),
            "git status"
        );
        assert_eq!(
            WhisperClient::strip_asr_scaffold("language Norwegian<asr_text>ls"),
            "ls"
        );
        // No scaffold → returned as-is (trimmed).
        assert_eq!(WhisperClient::strip_asr_scaffold("  pwd  "), "pwd");
        // CJK full stop is also stripped.
        assert_eq!(
            WhisperClient::strip_asr_scaffold("<asr_text>cargo build。"),
            "cargo build"
        );
    }

    #[test]
    fn test_looks_degenerate() {
        // Real commands are not degenerate.
        assert!(!WhisperClient::looks_degenerate("ls -la"));
        assert!(!WhisperClient::looks_degenerate("git commit -m fix"));
        assert!(!WhisperClient::looks_degenerate(""));
        // A single very long token is a runaway loop.
        assert!(WhisperClient::looks_degenerate(&"dir".repeat(30)));
    }

    #[tokio::test]
    async fn test_validate_audio_file_not_exists() {
        let client = WhisperClient::new("http://localhost:8178");
        let result = client
            .validate_audio_file(Path::new("/nonexistent/file.wav"))
            .await;

        assert!(result.is_err());
        match result {
            Err(WhisperError::InvalidAudioFile(msg)) => {
                assert!(msg.contains("does not exist"));
            }
            _ => panic!("Expected InvalidAudioFile error"),
        }
    }

    #[tokio::test]
    async fn test_missing_grammar_model_fails_without_retrying() {
        let audio = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(audio.path(), vec![0; (WAV_HEADER_SIZE + 1) as usize]).unwrap();
        let client = WhisperClient::with_retry_config("http://localhost:8178", 3, 1_000, 1_000);

        let result = tokio::time::timeout(
            Duration::from_millis(100),
            client.transcribe_with_grammar(audio.path(), Some("root ::= \"ls\"")),
        )
        .await
        .expect("configuration errors should bypass retry backoff");

        match result {
            Err(WhisperError::ConfigurationError(message)) => {
                assert!(message.contains("requires a configured model"));
            }
            other => panic!("expected ConfigurationError, got {:?}", other),
        }
    }

    async fn no_speech_server(transcript: &str, check: &str) -> wiremock::MockServer {
        use wiremock::{matchers::path, Mock, MockServer, ResponseTemplate};
        let server = MockServer::start().await;
        Mock::given(path("/v1/audio/transcriptions"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({"text": transcript})),
            )
            .mount(&server)
            .await;
        Mock::given(path("/v1/models"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({"data": [{"id": "Qwen/Qwen3-ASR-1.7B"}]})),
            )
            .mount(&server)
            .await;
        Mock::given(path("/v1/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "choices": [{"message": {"content": check}}]
            })))
            .mount(&server)
            .await;
        server
    }

    fn wav_file() -> tempfile::NamedTempFile {
        let file = tempfile::Builder::new().suffix(".wav").tempfile().unwrap();
        let mut bytes = b"RIFF\0\0\0\0WAVEfmt ".to_vec();
        bytes.resize(4000, 0);
        std::fs::write(file.path(), bytes).unwrap();
        file
    }

    #[tokio::test]
    async fn short_result_without_speech_is_dropped() {
        let server = no_speech_server("Okay.", "language None<asr_text>").await;
        let client = WhisperClient::new(server.uri()).with_language(Some("en".into()));
        let wav = wav_file();
        assert!(matches!(
            client.transcribe(wav.path()).await,
            Err(WhisperError::EmptyTranscription)
        ));
    }

    #[tokio::test]
    async fn short_real_word_is_kept() {
        let server = no_speech_server("Stop.", "language English<asr_text>Stop.").await;
        let client = WhisperClient::new(server.uri()).with_language(Some("en".into()));
        let wav = wav_file();
        assert_eq!(client.transcribe(wav.path()).await.unwrap(), "Stop.");
    }

    /// A server that answers `with` when the request carries a prompt and
    /// `without` otherwise.
    async fn context_server(with: &str, without: &str) -> wiremock::MockServer {
        use wiremock::matchers::{body_string_contains, path};
        use wiremock::{Mock, ResponseTemplate};
        let server = no_speech_server(without, "language English<asr_text>Enter.").await;
        Mock::given(path("/v1/audio/transcriptions"))
            .and(body_string_contains("name=\"prompt\""))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({"text": with})),
            )
            .with_priority(1)
            .mount(&server)
            .await;
        server
    }

    fn prompts(requests: &[wiremock::Request]) -> Vec<bool> {
        requests
            .iter()
            .filter(|r| r.url.path() == "/v1/audio/transcriptions")
            .map(|r| String::from_utf8_lossy(&r.body).contains("name=\"prompt\""))
            .collect()
    }

    #[tokio::test]
    async fn context_result_is_kept() {
        let server = context_server("Close window.", "Clothes window.").await;
        let client = WhisperClient::new(server.uri());
        let wav = wav_file();
        let text = client
            .transcribe_with_context(wav.path(), false, Some("enter, close window"))
            .await
            .unwrap();
        assert_eq!(text, "Close window.");
        let requests = server.received_requests().await.unwrap();
        assert_eq!(prompts(&requests), [true]);
        let body = String::from_utf8_lossy(&requests[0].body).to_string();
        assert!(body.contains("enter, close window"));
    }

    #[tokio::test]
    async fn empty_with_context_falls_back_to_without() {
        let server = context_server("", "Enter.").await;
        let client = WhisperClient::new(server.uri());
        let wav = wav_file();
        let text = client
            .transcribe_with_context(wav.path(), false, Some("enter, close window"))
            .await
            .unwrap();
        assert_eq!(text, "Enter.");
        let requests = server.received_requests().await.unwrap();
        assert_eq!(prompts(&requests), [true, false]);
    }

    #[tokio::test]
    async fn echoed_context_falls_back_to_without() {
        let server = context_server("Enter, close window, ears on.", "Enter.").await;
        let client = WhisperClient::new(server.uri());
        let wav = wav_file();
        let text = client
            .transcribe_with_context(wav.path(), false, Some("enter, close window, ears on"))
            .await
            .unwrap();
        assert_eq!(text, "Enter.");
    }

    #[tokio::test]
    async fn no_context_sends_the_configured_prompt() {
        let server = context_server("Hyprland.", "Hyper land.").await;
        let wav = wav_file();
        let plain = WhisperClient::new(server.uri());
        let text = plain
            .transcribe_with_context(wav.path(), false, None)
            .await
            .unwrap();
        assert_eq!(text, "Hyper land.");
        let prompted = WhisperClient::new(server.uri()).with_prompt(Some("Hyprland".into()));
        let text = prompted
            .transcribe_with_context(wav.path(), false, None)
            .await
            .unwrap();
        assert_eq!(text, "Hyprland.");
    }

    /// Like [`no_speech_server`], with every reply held for `delay`.
    async fn slow_server(transcript: &str, check: &str, delay: Duration) -> wiremock::MockServer {
        use wiremock::{matchers::path, Mock, MockServer, ResponseTemplate};
        let server = MockServer::start().await;
        Mock::given(path("/v1/audio/transcriptions"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({"text": transcript}))
                    .set_delay(delay),
            )
            .mount(&server)
            .await;
        Mock::given(path("/v1/chat/completions"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({
                        "choices": [{"message": {"content": check}}]
                    }))
                    .set_delay(delay),
            )
            .mount(&server)
            .await;
        server
    }

    fn requests_to(requests: &[wiremock::Request], to: &str) -> usize {
        requests.iter().filter(|r| r.url.path() == to).count()
    }

    #[tokio::test]
    async fn overlapped_check_costs_one_round_trip() {
        let delay = Duration::from_millis(300);
        let wav = wav_file();
        for (overlap, expect_fast) in [(3000, true), (0, false)] {
            let server = slow_server("Okay.", "language None<asr_text>", delay).await;
            let client = WhisperClient::new(server.uri())
                .with_model(Some("m".into()))
                .with_speech_check_overlap_ms(overlap);
            let start = std::time::Instant::now();
            assert!(matches!(
                client.transcribe(wav.path()).await,
                Err(WhisperError::EmptyTranscription)
            ));
            let took = start.elapsed();
            assert!(took >= delay);
            assert_eq!(took < delay * 2, expect_fast, "overlap {overlap}: {took:?}");
        }
    }

    #[tokio::test]
    async fn unsure_audio_heard_as_no_speech_does_not_wait_for_its_transcript() {
        use wiremock::{matchers::path, Mock, MockServer, ResponseTemplate};
        let server = MockServer::start().await;
        Mock::given(path("/v1/audio/transcriptions"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({"text": "Drop it."}))
                    .set_delay(Duration::from_secs(20)),
            )
            .mount(&server)
            .await;
        Mock::given(path("/v1/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "choices": [{"message": {"content": "language None<asr_text>"}}]
            })))
            .mount(&server)
            .await;
        let wav = wav_file();
        let client = WhisperClient::new(server.uri())
            .with_model(Some("m".into()))
            .with_speech_check_overlap_ms(3000);
        let start = std::time::Instant::now();
        let result = client.transcribe_checked(wav.path(), None, true).await;
        assert!(matches!(result, Err(WhisperError::EmptyTranscription)));
        assert!(
            start.elapsed() < Duration::from_secs(2),
            "{:?}",
            start.elapsed()
        );
    }

    #[tokio::test]
    async fn overlapped_check_keeps_verdicts() {
        let wav = wav_file();
        let quick = Duration::ZERO;
        let server = slow_server("Stop.", "language English<asr_text>Stop.", quick).await;
        let client = WhisperClient::new(server.uri())
            .with_model(Some("m".into()))
            .with_speech_check_overlap_ms(3000);
        assert_eq!(client.transcribe(wav.path()).await.unwrap(), "Stop.");

        // A long result discards the check it sent.
        let server = slow_server(
            "This is a longer sentence.",
            "language None<asr_text>",
            quick,
        )
        .await;
        let client = WhisperClient::new(server.uri())
            .with_model(Some("m".into()))
            .with_speech_check_overlap_ms(3000);
        assert_eq!(
            client.transcribe(wav.path()).await.unwrap(),
            "This is a longer sentence."
        );

        // Unsure audio needs a confirmed "speech".
        let server = slow_server("Yes.", "language None<asr_text>", quick).await;
        let client = WhisperClient::new(server.uri())
            .with_model(Some("m".into()))
            .with_speech_check_overlap_ms(3000);
        assert!(matches!(
            client.transcribe_checked(wav.path(), None, true).await,
            Err(WhisperError::EmptyTranscription)
        ));
    }

    #[tokio::test]
    async fn long_audio_sends_no_early_check() {
        let wav = wav_file(); // ~123 ms of audio
        let server = slow_server(
            "This is a longer sentence.",
            "language None<asr_text>",
            Duration::ZERO,
        )
        .await;
        let client = WhisperClient::new(server.uri())
            .with_model(Some("m".into()))
            .with_speech_check_overlap_ms(100);
        client.transcribe(wav.path()).await.unwrap();
        let requests = server.received_requests().await.unwrap();
        assert_eq!(requests_to(&requests, "/v1/chat/completions"), 0);
    }

    #[tokio::test]
    async fn long_results_and_servers_without_chat_are_not_checked() {
        use wiremock::{matchers::path, Mock, MockServer, ResponseTemplate};
        let server =
            no_speech_server("This is a longer sentence.", "language None<asr_text>").await;
        let client = WhisperClient::new(server.uri());
        let wav = wav_file();
        assert_eq!(
            client.transcribe(wav.path()).await.unwrap(),
            "This is a longer sentence."
        );

        // whisper.cpp: no model list, so the short result stands.
        let plain = MockServer::start().await;
        Mock::given(path("/v1/audio/transcriptions"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({"text": "Okay."})),
            )
            .mount(&plain)
            .await;
        let client = WhisperClient::new(plain.uri());
        assert_eq!(client.transcribe(wav.path()).await.unwrap(), "Okay.");
    }
}
