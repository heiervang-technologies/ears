# zipa-stream

Live IPA transcription for ears. It serves
[ZIPA](https://github.com/lingjzhu/zipa) (Zhu et al., ACL 2025), a
multilingual phone recognizer, behind the API ears already speaks:
`/v1/audio/transcriptions`, the `/v1/chat/completions` speech check, and the
ears stream protocol (`docs/STREAM_PROTOCOL.md`) at `/v1/ears/stream`. So an
ears profile pointed at it streams IPA with no changes to ears.

## Output

IPA phones separated by spaces, a diacritic or length mark kept on its phone:
`m ɪ s t ə˞ k w ɪ l t ə˞ ɪ z ð ə`. ZIPA has no usable word boundaries (it
emits its word token only at the start), so phones are the unit ears settles
and rolls back. `--sep ''` gives contiguous IPA instead.

## Live decoding

ZIPA is a CR-CTC Zipformer and non-causal, so each update re-encodes a
sliding window, from 3 s before the settled point to the live edge. A phone
settles once its CTC spike is `--settle-s` (1 s) behind the edge and never
changes afterwards; only spikes after the last settled one are taken from a
new window. The cost per update is bounded by the window, not the utterance.

Measured on an RTX 3090 (`zipa-large-crctc-ns-800k`, fp32, CUDA EP) with
`stream_test.py` on the upstream `sample.wav`: 20 to 40 ms per decode,
partials keep pace with the audio, final 48 ms after `end`, no settled-text
violations. On CPU the large model takes about 0.7 s per 6 s clip and the
small one about 0.26 s.

## Run

```bash
pip install torch --index-url https://download.pytorch.org/whl/cpu   # lhotse needs it, for fbank only
pip install lhotse "onnxruntime-gpu[cuda,cudnn]" soundfile numpy aiohttp websockets
# model.onnx + tokens.txt from https://huggingface.co/anyspeech/zipa-large-crctc-500k (CC BY 4.0)
python server.py ~/Models/zipa/zipa-large-crctc-500k --device 0 --port 30193
python stream_test.py ws://127.0.0.1:30193/v1/ears/stream clip.wav
```

ears profile (`~/.config/ears/config.ipa.toml`): `server =
"http://localhost:30193/"`, `live_decoding = "continuous"`, and every text fix
off (`auto_correction`, `filter_silence_artifacts`, and `lowercase`,
`remove_punctuation`, `strict_alphabet` under `[text_filters]`). They are built
for words and would mangle IPA.

## IPA mode (orange) by voice

Rather than a separate profile, add it as the `ipa` language server of the
main config; VAD's IPA mode (orange) types with it. Say "orange", "IPA
mode", "config ipa" or "set language IPA" (or `ears colour orange`);
"blue" or "set language english" goes back:

```toml
[language_servers.ipa]
server = "http://localhost:30193/"
raw_text = true
```

`raw_text` skips every word fix for its output, and VAD keeps hearing mode
words and commands on the default server meanwhile. See "Language switching
and IPA mode" in the main README.

## Caveats

- The default is `zipa-large-crctc-500k`, CC BY 4.0 (credit the ZIPA
  authors). The `ns` checkpoints score somewhat better but are CC BY-NC-SA 4.0
  (non-commercial, from their MMS-ulab v2 pseudo-labels); the server takes
  either, the files and phone set are the same.
- Norwegian: ZIPA's training data has only about 8 h of Bokmål. No tonemes.
- The training labels are phonemic, so output leans towards dictionary
  pronunciation.
