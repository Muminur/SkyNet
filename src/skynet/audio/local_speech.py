"""Speech-to-text on this computer: a small catalog of open models, run by
ONNX Runtime on the CPU through onnx-asr.

Specs: `parakeet:v3`, `canary:180m-flash`, `whisper:small`, `whisper:turbo`.
A model is fetched once with `skynet speech-model install <spec>`, pinned to
one revision and checked against the hashes below. After that nothing leaves
the machine to transcribe.

Needs the `local-stt` extra (onnx-asr, onnxruntime, numpy). SkyNet.dmg's
brain ships with it (hashed in scripts/brain-lock.txt) and install.sh adds it
on Python 3.12 or 3.13. Nothing installs Python packages at runtime: only
the model files are downloaded, each checked against its SHA-256.
"""

from __future__ import annotations

import asyncio
import hashlib
import importlib.metadata
import math
import os
import re
import shutil
import sys
import tempfile
import threading
import time
from dataclasses import dataclass
from pathlib import Path
from typing import Callable, Iterable, Sequence

import httpx

from .utterance import SILENCE_DBFS, clean_transcript

RATE = 16_000
THREADS = 4  # more is slower for Parakeet on the machines measured
CHUNK = 1 << 20


UNSUPPORTED = (
    "On-device speech needs Python 3.12 or 3.13; SkyNet runs on "
    f"{sys.version_info[0]}.{sys.version_info[1]} here. Install Python 3.13, delete the .venv folder in the SkyNet folder, then run: make app"
)


NO_RUNTIME = (
    "On-device speech is not part of this brain (the local-stt extra). SkyNet.dmg includes it; "
    "for a source install with Python 3.12 or 3.13, run in the SkyNet folder: make app"
)


class LocalSpeechError(RuntimeError):
    """The local model cannot run. The message is for the user."""


@dataclass(frozen=True)
class LocalModel:
    folder: str
    repo: str
    revision: str
    files: dict[str, tuple[str, int, str]]  # saved name: (name in the repo, bytes, sha256)
    kind: str  # onnx-asr's model type
    variant: str  # the file name suffix onnx-asr looks for
    languages: tuple[str, ...] = ()  # must be told the language, one of these; () detects it


MODELS = {
    "parakeet:v3": LocalModel(
        "parakeet-tdt-0.6b-v3-int8",
        "istupakov/parakeet-tdt-0.6b-v3-onnx",
        "676e7dfc730a954fba4463b3c03611ab513fa273",
        {
            "config.json": ("config.json", 131, "7bca5613d27a6afbd685bc7fed04a216e75370c5e62db1d14dbd97bbdc8b29cd"),
            "vocab.txt": ("vocab.txt", 93939, "d58544679ea4bc6ac563d1f545eb7d474bd6cfa467f0a6e2c1dc1c7d37e3c35d"),
            "decoder_joint-model.int8.onnx": (
                "decoder_joint-model.int8.onnx",
                18202004,
                "eea7483ee3d1a30375daedc8ed83e3960c91b098812127a0d99d1c8977667a70",
            ),
            "encoder-model.int8.onnx": (
                "encoder-model.int8.onnx",
                652183999,
                "6139d2fa7e1b086097b277c7149725edbab89cc7c7ae64b23c741be4055aff09",
            ),
        },
        "nemo-conformer-tdt",
        "int8",
    ),
    # The int8 encoder invents text on CPUs without VNNI (Intel Macs), so this
    # pairs the full-precision encoder with the int8 decoder.
    "canary:180m-flash": LocalModel(
        "canary-180m-flash-mix",
        "istupakov/canary-180m-flash-onnx",
        "a9b578f6113a23995e1e75224ead44db1582e74b",
        {
            "config.json": ("config.json", 193, "9aaa81c1b2c812b338e9ad4fbe008ce5e8f0dea54adcf7730b5409af0e494734"),
            "vocab.txt": ("vocab.txt", 53555, "2dae6fc7815f9640645e0c765522b278ee0cef49b482d91f6913e334628d3e77"),
            "decoder-model.mix.onnx": (
                "decoder-model.int8.onnx",
                85218444,
                "e606b2a5560c1d6f2438c81bca47788ba2a23fa084d2175bb3671d164dc80a2a",
            ),
            "encoder-model.mix.onnx": (
                "encoder-model.onnx",
                497039619,
                "412ba7a5e2c8c4b925ac3a3d7c2447e631c4d19c7908311a0709c3db36eb051f",
            ),
        },
        "nemo-conformer-aed",
        "mix",
        ("en", "de", "es", "fr"),
    ),
    "whisper:small": LocalModel(
        "whisper-small-quantized",
        "onnx-community/whisper-small",
        "36050c46d777d46dc4b5f43f6d90574fc38f8732",
        {
            "config.json": ("config.json", 2227, "457854d452f17661e197d74aee12b8e74fb75ba30ebfaa7426d0d61ea1e08a18"),
            "vocab.json": ("vocab.json", 1036584, "50d6a919f0a0601d56a04eb583c780d18553aa388254ba3158eb6a00f13e2c1a"),
            "added_tokens.json": (
                "added_tokens.json",
                34604,
                "9715fd2243b6f06a5858b5e32950d2853f73dd5bc201aafcf76f5082a2d8acd1",
            ),
            "encoder_model_quantized.onnx": (
                "onnx/encoder_model_quantized.onnx",
                92326160,
                "a43a83f3c5361cd591cfa7c36f14b43cf7cb22f47a415cc14a8d557be800fa92",
            ),
            "decoder_model_merged_quantized.onnx": (
                "onnx/decoder_model_merged_quantized.onnx",
                156750845,
                "ec07c3cbb64172c39791e26ee870a65ac22b458c36722bfe2776b3dbf741e0c9",
            ),
        },
        "whisper",
        "quantized",
    ),
    "whisper:turbo": LocalModel(
        "whisper-large-v3-turbo-quantized",
        "onnx-community/whisper-large-v3-turbo",
        "360ebcde2559d60bb474678be3c1de9ef347d01a",
        {
            "config.json": ("config.json", 1332, "35cd83669f75bc2867f3b3a4461850392d5e308cd6ea951c3700539883c28df1"),
            "vocab.json": ("vocab.json", 1036558, "e2aa043ef015641d363d8288e7c241c85e36a5c761fb303598e0710233344387"),
            "added_tokens.json": (
                "added_tokens.json",
                34648,
                "3c51f66c4c21f9e126970078f11ae77a78c74aee8df606ee9daba86e467108e0",
            ),
            "encoder_model_quantized.onnx": (
                "onnx/encoder_model_quantized.onnx",
                644822195,
                "d2f853dc3254fdc0079f55dd4433ea716ac98ec5574d3b475f288f2a77cebba9",
            ),
            "decoder_model_merged_quantized.onnx": (
                "onnx/decoder_model_merged_quantized.onnx",
                439936716,
                "61481bd3be3a445d5a4b9070e8f8b2c6cc4fbbbbdc9f0e7ed048a132b8b84e0d",
            ),
        },
        "whisper",
        "quantized",
    ),
}
DEFAULT = "parakeet:v3"


def is_local(spec: str) -> bool:
    return spec in MODELS


def models_root() -> Path:
    root = os.environ.get("SKYNET_MODELS_DIR")
    if root:
        return Path(root).expanduser()
    if sys.platform == "darwin":
        return Path.home() / "Library/Application Support/SkyNet/models"
    return Path.home() / ".skynet/models"


def model_dir(spec: str) -> Path:
    return models_root() / MODELS[spec].folder


def other_copies() -> list[Path]:
    """Model folders of another app that may hold the same files (Handy)."""
    return [Path.home() / "Library/Application Support/com.pais.handy/models"] if sys.platform == "darwin" else []


def python_supported() -> bool:
    """The versions the extra's pins have wheels for (pyproject.toml)."""
    return (3, 12) <= sys.version_info[:2] < (3, 14)


def runtime_available() -> bool:
    """Whether the `local-stt` extra is installed. pip and uv write INSTALLER
    after a package's files, so an interrupted install does not count."""
    try:
        return all(
            importlib.metadata.distribution(d).read_text("INSTALLER") for d in ("onnx-asr", "onnxruntime", "numpy")
        )
    except importlib.metadata.PackageNotFoundError:
        return False


def problem(spec: str) -> str | None:
    """Why this model cannot run now and what to do about it, or None."""
    fix = f"Download it in Settings > Voice, or run: skynet speech-model install {spec}"
    if not python_supported():
        return UNSUPPORTED
    if not runtime_available():
        return NO_RUNTIME
    if not installed(spec):
        return f"The speech model {spec} is not downloaded. {fix}"
    return None


def installed(spec: str) -> bool:
    """Sizes only: the hashes were checked when the files were written."""
    folder = model_dir(spec)
    return all(
        (folder / n).is_file() and (folder / n).stat().st_size == size for n, (_, size, _) in MODELS[spec].files.items()
    )


def install(
    spec: str,
    progress: Callable[[float], None] = lambda _: None,
    *,
    copies: Iterable[Path] | None = None,
    http: httpx.Client | None = None,
) -> Path:
    """Copy or download the model. A file appears under its name only after
    its hash matched, so a stopped download never looks installed."""
    model = MODELS[spec]
    folder = model_dir(spec)
    try:
        folder.mkdir(parents=True, exist_ok=True)
    except OSError as exc:
        raise LocalSpeechError(f"Cannot create the speech model folder: {exc.strerror or exc}") from exc
    total = sum(size for _, size, _ in model.files.values())
    done = 0
    client = http or httpx.Client(follow_redirects=True, timeout=httpx.Timeout(30.0))
    try:
        for name, (remote, size, sha) in model.files.items():
            target = folder / name

            # The helper runs within this iteration with these file values.
            def save(chunks: Iterable[bytes], target=target, size=size, sha=sha, done=done) -> bool:
                digest, got = hashlib.sha256(), 0
                fd, temp_path = tempfile.mkstemp(prefix=f"{target.name}.", suffix=".part", dir=folder)
                part = Path(temp_path)
                try:
                    with os.fdopen(fd, "wb") as f:
                        for chunk in chunks:
                            got += len(chunk)
                            if got > size:
                                return False
                            f.write(chunk)
                            digest.update(chunk)
                            progress(min(1.0, (done + got) / total))
                    if digest.hexdigest() != sha:
                        return False
                    part.replace(target)
                    return True
                finally:
                    part.unlink(missing_ok=True)

            def read(path: Path) -> Iterable[bytes]:
                with path.open("rb") as f:
                    while chunk := f.read(CHUNK):
                        yield chunk

            sources = [target, *(d / model.folder / remote for d in (other_copies() if copies is None else copies))]
            try:
                ok = any(p.is_file() and p.stat().st_size == size and save(read(p)) for p in sources)
                if not ok:
                    with client.stream(
                        "GET", f"https://huggingface.co/{model.repo}/resolve/{model.revision}/{remote}"
                    ) as resp:
                        resp.raise_for_status()
                        ok = save(resp.iter_bytes(CHUNK))
            except httpx.HTTPError as exc:
                raise LocalSpeechError(
                    f"Download failed ({type(exc).__name__}). Check your connection and try again."
                ) from exc
            if not ok:
                raise LocalSpeechError(f"The downloaded file {name} is not the expected one. Try again.")
            done += size
    except OSError as exc:
        raise LocalSpeechError(f"Cannot save the speech model: {exc.strerror or exc}") from exc
    finally:
        if http is None:
            client.close()
    return folder


def remove(spec: str) -> None:
    folder = model_dir(spec)
    try:
        shutil.rmtree(folder)
    except OSError as exc:
        if isinstance(exc, FileNotFoundError) and not folder.exists():
            return
        raise LocalSpeechError(f"Cannot remove the speech model: {exc.strerror or exc}") from exc


def language(supported: tuple[str, ...]) -> str:
    """The user's first preferred language the model knows, else its first."""
    wanted = [os.environ.get("SKYNET_SPEECH_LANGUAGE", "")]
    if sys.platform == "darwin":
        try:
            from Foundation import NSLocale

            wanted += list(NSLocale.preferredLanguages())
        except ImportError:
            pass
    wanted.append(os.environ.get("LANG", ""))
    for tag in wanted:
        code = tag.replace("_", "-").split("-")[0].lower()
        if code in supported:
            return code
    return supported[0]


NO_PAUSE = (
    "SkyNet found no clear pause in more than 30 s of speech (steady noise can hide one), and Whisper takes 30 s at a "
    "time, so nothing was started. Say it in shorter parts, or type it."
)
CUT_SHORT = "Only part of your speech was understood, so nothing was started. Say it in shorter parts, or type it."
WHISPER_SECONDS = 30  # what Whisper hears at a time; onnx-asr drops the rest without a word
FRAME_MS = 30
PAUSE_FRAMES = 8  # 240 ms: longer than the stop in a "t" or a "k"
SECOND = 1000 // FRAME_MS  # in frames
DIGITAL_SILENCE_DBFS = -90.0
ROOM_MARGIN_DB = 6.0  # how far the noise of a room rises above its quietest frame
ROOM_SPREAD_DB = 3.0  # how far the quietest 2 % of a room lie apart
PROOF_DBFS = -45.0  # above this a quiet level needs proof: a soft voice may be no louder
LOUD_ROOM_DBFS = -38.0  # a floor above this may as well be a soft voice


def _frame_level(frame: Sequence[float]) -> float:
    power = sum(x * x for x in frame) / len(frame)
    return max(-100.0, 10 * math.log10(power)) if power > 0 else -100.0


def _quiet_level(levels: list[float]) -> float:
    """At or below this level a frame holds the room and no voice. It is
    measured from the quietest frame, so that no cough, click or shout moves
    it. The quietest frames of speech without a pause are speech: where they
    may be a voice, only silence is quiet."""
    # Digital silence (a microphone that starts) says nothing about the room,
    # nor does a frame beside it, which may be half of each.
    digital = [level <= DIGITAL_SILENCE_DBFS for level in levels]
    begun = next((i for i, zero in enumerate(digital) if not zero), len(levels))
    levels = levels[begun:]
    heard = [level for i, level in enumerate(levels, begun) if not any(digital[max(0, i - 1) : i + 2])]
    if not heard:
        return SILENCE_DBFS
    floor = sorted(levels)[len(levels) * 2 // 100]
    lowest = min(heard)
    quiet = lowest + ROOM_MARGIN_DB
    if floor <= DIGITAL_SILENCE_DBFS or quiet <= SILENCE_DBFS:
        return SILENCE_DBFS
    if floor > lowest + ROOM_SPREAD_DB:
        return SILENCE_DBFS  # the room is heard so seldom that the floor may be a soft voice
    if quiet > PROOF_DBFS:
        # A loud room shows in several pauses, a tenth of the time at least.
        runs, run = 0, 0
        for level in levels:
            run = run + 1 if level <= quiet else 0
            runs += run == PAUSE_FRAMES
        below = sum(level <= quiet for level in levels)
        if below * 10 < len(levels):
            return SILENCE_DBFS
        # Most of the time: a long hold, or a soft voice.
        if lowest >= LOUD_ROOM_DBFS or runs < 3 or below * 2 > len(levels):
            return PROOF_DBFS if lowest < PROOF_DBFS else SILENCE_DBFS
    return quiet


def cut_at_quiet(levels: list[float], span: int) -> list[tuple[int, int]] | None:
    """`split_at_quiet` in frames: the level of each, and at most `span` in a
    part. `cut_at_quiet` in the Rust brain (speech.rs) is the same, checked on
    the cases that gen_fixtures.py writes."""
    level = _quiet_level(levels)
    quiet = [x <= level for x in levels]
    if all(quiet):
        return None  # steady noise, or a voice as steady: not known which

    def pause(low: int, high: int) -> tuple[int, int] | None:
        """The last pause in these frames, to its real end."""
        for start in range(high - PAUSE_FRAMES, low - 1, -1):
            if all(quiet[start : start + PAUSE_FRAMES]):
                end = start + PAUSE_FRAMES
                while start > low and quiet[start - 1]:
                    start -= 1
                while end < len(quiet) and quiet[end]:
                    end += 1
                return start, end
        return None

    start = 0
    last = max(i for i, q in enumerate(quiet) if not q) + 1  # what follows may be left out
    out: list[tuple[int, int]] = []
    while len(levels) - start > span:
        low, end = start + SECOND, start + span
        if all(quiet[end:]):  # nothing but the room follows
            out.append((start, end))
            start = len(levels)
            break
        found = pause(low, end)
        if found is None:
            return None
        cut = (found[0] + min(found[1], end)) // 2
        # What is left may be a click (the key let go) and no words: then cut
        # at a pause before, so that it comes with some speech.
        while found is not None and quiet[cut:].count(False) < SECOND:
            found = pause(low, found[0])
            earlier = (found[0] + found[1]) // 2 if found else 0
            if last - earlier > span:
                break
            cut = earlier
        out.append((start, cut))
        start = cut
    if start < len(levels):
        out.append((start, len(levels)))
    return [(a, b) for a, b in out if not all(quiet[a:b])]


def split_at_quiet(wave: Sequence[float], rate: int, longest: int) -> list[tuple[int, int]] | None:
    """(start, end) of parts of at most `longest` samples, each cut in the
    middle of a pause. Only the room is left out: a part that holds nothing
    else (Whisper makes up words for it) and what follows the last word. None
    when there is no clear pause to cut in: a cut could go through a word."""
    if len(wave) <= longest:
        return [(0, len(wave))]
    step = max(1, rate * FRAME_MS // 1000)
    levels = [_frame_level(wave[i : i + step]) for i in range(0, len(wave), step)]
    # A few samples at the end may lie near zero by chance: with those before.
    levels[-1] = max(levels[-1], _frame_level(wave[-step:]))
    cuts = cut_at_quiet(levels, longest // step)
    return cuts and [(a * step, min(b * step, len(wave))) for a, b in cuts]


class Model:
    def __init__(self, spec: str):
        import numpy as np
        import onnx_asr
        import onnxruntime as ort

        m = MODELS[spec]
        opts = ort.SessionOptions()
        opts.intra_op_num_threads = min(THREADS, os.cpu_count() or 1)
        opts.log_severity_level = 3
        self.np, self.spec = np, spec
        self.options = {"language": language(m.languages)} if m.languages else {}
        self.asr = onnx_asr.load_model(
            m.kind, str(model_dir(spec)), quantization=m.variant, sess_options=opts, providers=["CPUExecutionProvider"]
        )
        self.detected = ""  # the language Whisper heard in the last recording it was not told one for
        if m.kind == "whisper":
            self._watch_language()

    def _watch_language(self) -> None:
        """Keep the language Whisper detects, and refuse a transcript that
        fills the token limit without an end: only the start of what was said.
        onnx-asr (pinned) detects with a decode of 3 tokens and gives out
        neither. Where that changes, neither is known."""
        inner = getattr(self.asr, "asr", None)
        decode, names = getattr(inner, "_decoding", None), getattr(inner, "_vocab", None)
        if inner is None or decode is None or names is None:
            return

        def watched(features, tokens, max_length=448):
            out = decode(features, tokens, max_length)
            if max_length == 3:
                found = re.fullmatch(r"<\|([a-z]{2,3})\|>", names.get(int(out[0, 1]), ""))
                self.detected = found[1] if found else ""
            elif out.shape[1] >= max_length and out[0, -1] != inner._eos_token_id:
                raise LocalSpeechError(CUT_SHORT)
            return out

        inner._decoding = watched

    def _hear(self, wave, options: dict) -> str:
        try:
            return str(self.asr.recognize(wave, sample_rate=RATE, **options))
        except ValueError:
            # onnx-asr: a language this Whisper does not know. It then detects one.
            if MODELS[self.spec].kind != "whisper" or not options:
                raise
            return str(self.asr.recognize(wave, sample_rate=RATE))

    def transcribe(self, pcm: bytes, rate: int, language_hint: str = "") -> str:
        np = self.np
        wave = np.frombuffer(pcm[: len(pcm) // 2 * 2], np.int16).astype(np.float32) / 32768
        if rate != RATE and len(wave):
            at = np.arange(int(len(wave) * RATE / rate)) * rate / RATE
            wave = np.interp(at, np.arange(len(wave)), wave).astype(np.float32)
        if len(wave) < RATE // 10:
            return ""
        # The loaded model is shared. Override its default only for this utterance.
        options = {"language": language_hint} if language_hint in MODELS[self.spec].languages else self.options
        if MODELS[self.spec].kind != "whisper":
            return self._hear(wave, options).strip()
        options = {"language": language_hint} if language_hint else {}
        cuts: list[tuple[int, int]] | None = [(0, len(wave))]
        if len(wave) > WHISPER_SECONDS * RATE:
            cuts = split_at_quiet(wave.tolist(), RATE, WHISPER_SECONDS * RATE)
        if cuts is None:
            raise LocalSpeechError(NO_PAUSE)
        self.detected = ""
        texts = []
        for a, b in cuts:
            texts.append(self._hear(wave[a:b], options).strip())
            if self.detected:
                options = {"language": self.detected}  # one recording, one language
        # A part holds a voice: no words for it means that they are missing.
        said = [bool(clean_transcript(t)) for t in texts]
        if any(said) and not all(said):
            raise LocalSpeechError(CUT_SHORT)
        return " ".join(texts) if any(said) else ""


_model: Model | None = None
_lock = threading.Lock()  # one load, and one utterance at a time


def _run(spec: str, pcm: bytes | None, rate: int = RATE, language_hint: str = "") -> str:
    global _model
    with _lock:
        if _model is None or _model.spec != spec:
            if why := problem(spec):
                raise LocalSpeechError(why)
            _model = None  # free the other one first
            _model = Model(spec)
        return _model.transcribe(pcm, rate, language_hint) if pcm is not None else ""


def preload(spec: str) -> None:
    """Load the model in the background, so the first request does not wait."""
    if problem(spec) is None:
        threading.Thread(target=_run, args=(spec, None), name="speech-model", daemon=True).start()


class LocalTranscription:
    def __init__(self, spec: str, language_hint: str = ""):
        self.name = spec
        self.language_hint = language_hint
        self.last_ms = 0.0

    async def warm(self) -> None:
        """Load the model now (seconds), so the first request does not wait."""
        await asyncio.to_thread(_run, self.name, None)

    async def transcribe(self, pcm: bytes, rate: int) -> str:
        t0 = time.perf_counter()
        text = await asyncio.to_thread(_run, self.name, pcm, rate, self.language_hint)
        self.last_ms = (time.perf_counter() - t0) * 1000
        return text
