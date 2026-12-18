"""ZIPA phone recognition (CR-CTC Zipformer, ONNX) for live use.

ZIPA (Zhu et al., ACL 2025, https://github.com/lingjzhu/zipa) emits one IPA
symbol per CTC spike: base letters, and diacritics or length marks as their
own tokens. Joining the symbols in order gives IPA text. Token `▁` is a word
boundary.

The model is non-causal, so live decoding re-encodes a sliding window:
from `context_s` before the settled point to the end of the audio. A phone
settles once its CTC spike is at least `settle_s` behind the live edge; it
is never changed afterwards. Phones are only taken from the window after the
last settled spike, so the cost of an update is bounded by the window size,
not by the utterance length.
"""

import os
import unicodedata

import numpy as np
import onnxruntime as ort
import torch
from lhotse.features.kaldi.extractors import Fbank, FbankConfig

SAMPLE_RATE = 16000
BLANK = 0
WORD = "▁"


def is_modifier(tok):
    """Length marks, aspiration, rhoticity, combining diacritics: they attach to the phone before."""
    return bool(tok) and unicodedata.category(tok[0]) in ("Lm", "Mn", "Sk")


def join_phones(toks, sep=" "):
    """IPA tokens -> phones separated by `sep` (a modifier stays on its phone).

    ZIPA emits its word token only at the very start of an utterance, so word
    boundaries are not available; phones are the unit. With sep="" the result
    is plain contiguous IPA."""
    out = []
    for t in toks:
        if not t or t == WORD:
            continue
        if out and is_modifier(t):
            out[-1] += t
        else:
            out.append(t)
    return sep.join(out)


def load_tokens(path):
    vocab = {}
    with open(path, encoding="utf-8") as f:
        for line in f:
            parts = line.rstrip("\n").split()
            if parts:
                vocab[int(parts[1]) if len(parts) > 1 else len(vocab)] = parts[0]
    return vocab


def providers(device):
    if device == "cpu":
        return ["CPUExecutionProvider"]
    avail = ort.get_available_providers()
    if "CUDAExecutionProvider" in avail:
        return [("CUDAExecutionProvider", {"device_id": int(device or 0)}), "CPUExecutionProvider"]
    return ["CPUExecutionProvider"]


class Model:
    def __init__(self, model_dir, device="cpu", threads=None, fp16=False, sep=" "):
        self.sep = sep
        if hasattr(ort, "preload_dlls"):
            try:
                ort.preload_dlls()  # CUDA/cuDNN from the nvidia-* wheels, if installed
            except Exception:  # noqa: BLE001
                pass
        opts = ort.SessionOptions()
        if threads:
            opts.intra_op_num_threads = threads
        name = "model.fp16.onnx" if fp16 else "model.onnx"
        self.session = ort.InferenceSession(os.path.join(model_dir, name), opts,
                                            providers=providers(device))
        self.vocab = load_tokens(os.path.join(model_dir, "tokens.txt"))
        self.special = {i for i, t in self.vocab.items() if t.startswith("<")}
        self.fbank = Fbank(FbankConfig(num_filters=80, dither=0.0, snip_edges=False))

    @property
    def provider(self):
        return self.session.get_providers()[0]

    def spikes(self, audio):
        """[(time_s, token_id)] for each CTC emission (greedy), and the frame length in s."""
        if len(audio) < SAMPLE_RATE // 20:
            return [], 0.04
        feats = self.fbank.extract(audio.astype(np.float32), SAMPLE_RATE)
        x = feats[np.newaxis].astype(np.float32)
        log_probs, lens = self.session.run(None, {"x": x, "x_lens": np.array([x.shape[1]], np.int64)})
        n = int(lens[0])
        frame_s = len(audio) / SAMPLE_RATE / max(n, 1)
        best = log_probs[0, :n].argmax(-1)
        out, prev = [], -1
        for t, k in enumerate(best):
            k = int(k)
            if k != BLANK and k != prev and k not in self.special:
                out.append(((t + 0.5) * frame_s, k))
            prev = k
        return out, frame_s

    def text(self, ids):
        return join_phones([self.vocab.get(k, "") for k in ids], self.sep)

    def transcribe(self, audio):
        spikes, _ = self.spikes(audio)
        return self.text([k for _, k in spikes])


class Live:
    """One utterance, decoded incrementally. Same surface as moonshine-stream's."""

    def __init__(self, model, rollback_words, settle_s, context_s=3.0):
        self.model = model
        self.settle_s = settle_s
        self.context_s = context_s
        self.audio = np.zeros(0, np.float32)
        self.settled = []        # token ids, frozen
        self.settled_t = -1.0    # time of the last settled spike, s
        self.tail = []           # [(time_s, id)] after settled_t, still mutable

    def update(self, samples, final=False):
        self.audio = np.concatenate([self.audio, samples])
        end_s = len(self.audio) / SAMPLE_RATE
        start_s = max(0.0, self.settled_t - self.context_s)
        i0 = int(start_s * SAMPLE_RATE)
        spikes, frame_s = self.model.spikes(self.audio[i0:])
        # Only spikes clearly after the last settled one: a spike can move by a
        # frame between windows, and must not be counted twice.
        guard = self.settled_t + 1.5 * frame_s
        tail = [(start_s + t, k) for t, k in spikes if start_s + t > guard]
        if final:
            self.settled += [k for _, k in tail]
            self.tail = []
            return
        cut = end_s - self.settle_s
        keep = [(t, k) for t, k in tail if t <= cut]
        if keep:
            self.settled += [k for _, k in keep]
            self.settled_t = keep[-1][0]
        self.tail = [(t, k) for t, k in tail if t > cut]

    def stable_text(self):
        # Joined like text(), so it is a byte prefix of it: a later modifier
        # appends to the last settled phone, a later phone adds `sep` first.
        return self.model.text(self.settled)

    def text(self):
        return self.model.text(self.settled + [k for _, k in self.tail])
