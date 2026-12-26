"""On-device speech-to-text: catalog and install, offline."""

import ast
import asyncio
import hashlib
import os
import re
import subprocess
import tomllib
from pathlib import Path

import httpx
import pytest

from skynet.audio import local_speech
from skynet.audio.stt import make_stt
from skynet.cli import main
from skynet.config import Config

SPEC = "whisper:small"


@pytest.fixture
def files(monkeypatch, tmp_path):
    data = {"a.onnx": b"a" * 5000, "vocab.txt": b"b" * 10}
    remote = {"a.onnx": "onnx/a.onnx", "vocab.txt": "vocab.txt"}
    files = {n: (remote[n], len(d), hashlib.sha256(d).hexdigest()) for n, d in data.items()}
    monkeypatch.setitem(
        local_speech.MODELS, SPEC, local_speech.LocalModel("tiny", "org/tiny", "abc123", files, "whisper", "int8")
    )
    monkeypatch.setattr(local_speech, "other_copies", lambda: [])
    monkeypatch.setenv("SKYNET_MODELS_DIR", str(tmp_path / "models"))
    return data


def web(data, seen=None):
    def handler(request):
        name = request.url.path.rsplit("/", 1)[-1]
        if seen is not None:
            seen.append(str(request.url))
        return httpx.Response(200, content=data[name]) if name in data else httpx.Response(404)

    return httpx.Client(transport=httpx.MockTransport(handler))


def test_install_downloads_a_pinned_revision_and_reports_progress(files):
    seen, steps = [], []
    assert not local_speech.installed(SPEC)
    folder = local_speech.install(SPEC, steps.append, http=web(files, seen))
    assert local_speech.installed(SPEC) and (folder / "a.onnx").read_bytes() == files["a.onnx"]
    assert all(u.startswith("https://huggingface.co/org/tiny/resolve/abc123/") for u in seen)
    assert steps == sorted(steps) and steps[-1] == 1.0
    local_speech.remove(SPEC)
    assert not local_speech.installed(SPEC)


def test_overlapping_speech_installs_keep_each_download_intact(files):
    second_folder = None

    def progress(_):
        nonlocal second_folder
        if second_folder is None:
            # Pause the first write while the other installer completes.
            with web(files) as other_client:
                second_folder = local_speech.install(SPEC, http=other_client)

    with web(files) as client:
        folder = local_speech.install(SPEC, progress, http=client)

    assert folder == second_folder
    assert all((folder / name).read_bytes() == data for name, data in files.items())
    assert not list(folder.glob("*.part"))


def test_a_wrong_or_failed_download_never_looks_installed(files):
    with pytest.raises(local_speech.LocalSpeechError, match="not the expected"):
        local_speech.install(SPEC, http=web({**files, "a.onnx": b"x" * 5000}))
    with pytest.raises(local_speech.LocalSpeechError, match="Download failed"):
        local_speech.install(SPEC, http=web({"a.onnx": files["a.onnx"]}))
    assert not local_speech.installed(SPEC) and not list(local_speech.model_dir(SPEC).glob("*.part"))


def test_install_reuses_a_verified_copy(files, tmp_path):
    other = tmp_path / "other"
    (other / "tiny/onnx").mkdir(parents=True)
    (other / "tiny/onnx/a.onnx").write_bytes(files["a.onnx"])
    (other / "tiny/vocab.txt").write_bytes(b"z" * 10)  # right size, wrong content
    seen = []
    local_speech.install(SPEC, copies=[other], http=web(files, seen))
    assert local_speech.installed(SPEC) and [u.rsplit("/", 1)[-1] for u in seen] == ["vocab.txt"]


def test_speech_model_command(files, monkeypatch, capsys):
    monkeypatch.setattr(local_speech, "python_supported", lambda: True)
    monkeypatch.setattr(local_speech, "runtime_available", lambda: True)
    assert main(["speech-model", "status"]) == 0
    out = capsys.readouterr().out
    assert f"{SPEC} missing\n" in out and "needs-runtime" not in out
    monkeypatch.setattr(local_speech, "installed", lambda spec: True)
    monkeypatch.setattr(local_speech, "runtime_available", lambda: False)
    assert main(["speech-model", "status"]) == 0
    out = capsys.readouterr().out  # a model without the extra cannot run, so it is offered again
    assert out.startswith("needs-runtime\n") and f"{SPEC} missing\n" in out
    monkeypatch.setattr(local_speech, "python_supported", lambda: False)
    assert main(["speech-model", "status"]) == 0 and capsys.readouterr().out == "unavailable\n"
    assert (
        main(["speech-model", "install", SPEC]) == 1
        and "error On-device speech needs Python 3.12" in capsys.readouterr().out
    )


@pytest.fixture
def no_extra(monkeypatch):
    """A brain without the local-stt extra. Any attempt to install Python
    packages at runtime fails the test: the extra ships with the brain."""
    monkeypatch.setattr(local_speech, "python_supported", lambda: True)
    monkeypatch.setattr(local_speech, "runtime_available", lambda: False)
    for module, name in (
        (subprocess, "run"),
        (subprocess, "Popen"),
        (subprocess, "call"),
        (subprocess, "check_call"),
        (subprocess, "check_output"),
        (os, "system"),
        (asyncio, "create_subprocess_exec"),
        (asyncio, "create_subprocess_shell"),
    ):
        monkeypatch.setattr(module, name, lambda *a, _n=name, **k: pytest.fail(f"{_n} ran {a[:1]!r} at runtime"))


def test_without_the_extra_install_says_so_and_installs_nothing(files, no_extra, monkeypatch, capsys):
    monkeypatch.setattr(local_speech, "install", lambda *a: pytest.fail("downloaded a model that cannot run"))
    assert main(["speech-model", "install", SPEC]) == 1
    out = capsys.readouterr().out
    assert out.startswith("error On-device speech is not part of this brain") and "make app" in out


def test_nothing_installs_python_packages_at_runtime():
    for name in ("install_runtime", "runtime_pins", "_installer"):
        assert not hasattr(local_speech, name), name


# An installer in an argv list ("pip", "-m", "ensurepip", "uv") or a shell
# command line that starts with one. Hints such as "... needs pip install ..."
# in an error message are words in a sentence and do not match.
INSTALLER_ARG = {"pip", "pip3", "uv", "ensurepip", "get-pip.py"}
INSTALLER_SHELL = re.compile(r"^\s*(\S*/)?(pip3?|uv|python3?\s+-m\s+(pip|ensurepip))(\s|$)")


def installer_uses(source: str) -> list[str]:
    found = []
    for node in ast.walk(ast.parse(source)):
        if isinstance(node, ast.Import | ast.ImportFrom):
            names = [a.name for a in node.names] + [getattr(node, "module", None) or ""]
            found += [f"import {n}" for n in names if n.split(".")[0] in {"pip", "ensurepip"}]
        elif isinstance(node, ast.Constant) and isinstance(node.value, str):
            if node.value in INSTALLER_ARG or INSTALLER_SHELL.match(node.value):
                found.append(repr(node.value))
    return found


def test_the_guard_catches_an_installer_in_code_and_skips_hints():
    assert installer_uses('subprocess.run([sys.executable, "-m", "pip", "install", "x"])') == ["'pip'"]
    assert installer_uses('os.system("uv pip install x")') == ["'uv pip install x'"]
    assert installer_uses("import ensurepip") == ["import ensurepip"]
    assert installer_uses('raise RuntimeError("needs the extra: pip install x")') == []


def test_no_brain_code_runs_an_installer():
    # The brain ships its extras; no code path may install packages at
    # runtime, whatever it would call (subprocess, os.system, asyncio).
    src = Path(__file__).parents[1] / "src"
    hits = [
        f"{p.relative_to(src)}: {u}"
        for p in sorted(src.rglob("*.py"))
        for u in installer_uses(p.read_text(encoding="utf-8"))
    ]
    assert hits == []


def test_a_missing_extra_is_explained(files, no_extra, capsys):
    with pytest.raises(local_speech.LocalSpeechError, match="not part of this brain .the local-stt extra."):
        local_speech._run(SPEC, b"")
    assert main(["run", "--voice-file", "x.wav", "--stt", SPEC, "--provider", "fake:demo"]) == 2


def test_the_extra_stays_out_of_the_default_install():
    project = tomllib.loads((Path(__file__).parents[1] / "pyproject.toml").read_text(encoding="utf-8"))["project"]
    extra = {p.split("==")[0] for p in project["optional-dependencies"]["local-stt"]}
    assert {"onnx-asr", "onnxruntime", "numpy"} <= extra
    assert not extra & {p.split("==")[0] for p in project["dependencies"]}


def test_local_speech_needs_no_key():
    from skynet.cli import serve_notes

    cfg = Config(provider="fake:demo", decider="local", stt="parakeet:v3")
    assert serve_notes(cfg) == [] and cfg.stt == "parakeet:v3"


def test_the_catalog_is_pinned_and_each_spec_makes_a_recognizer():
    for spec, m in local_speech.MODELS.items():
        assert len(m.revision) == 40 and all(len(sha) == 64 and size > 0 for _, size, sha in m.files.values())
        assert make_stt(spec, Config()).name == spec
    assert len({m.folder for m in local_speech.MODELS.values()}) == len(local_speech.MODELS)


def test_language_follows_the_user(monkeypatch):
    monkeypatch.setenv("SKYNET_SPEECH_LANGUAGE", "fr-FR")
    assert local_speech.language(("en", "de", "es", "fr")) == "fr"


def _speech(*parts, rate=1000):
    """(seconds, level) parts as samples, each a square wave: its RMS is its level."""
    return [level if i % 2 else -level for seconds, level in parts for i in range(round(seconds * rate))]


def _db(level):
    return 10 ** (level / 20)


def _words(seconds, level=-20, room=-60):
    """Words of 0.7 s with pauses of 0.4 s between them."""
    return [(0.7, _db(level)), (0.4, _db(room))] * round(seconds / 1.1)


def _checked(parts, room=-60):
    """The split of `parts` at 1 kHz, after checking what always holds: each
    sample above the room is inside exactly one part, no part is too long for
    Whisper, and no cut touches a sample above the room."""
    wave = _speech(*parts)
    cuts = local_speech.split_at_quiet(wave, 1000, 30_000)
    if cuts is None:
        return None
    voice = [abs(x) > _db(room) * 1.1 for x in wave]
    held = [0] * len(wave)
    for a, b in cuts:
        assert 0 <= a < b <= len(wave) and b - a <= 30_000, cuts
        held[a:b] = [n + 1 for n in held[a:b]]
        assert not any(voice[max(0, a - 100) : a + 100]) or a == 0, f"a cut in a word: {cuts}"
    assert all(n == 1 or (n == 0 and not v) for n, v in zip(held, voice)), f"speech lost or twice: {cuts}"
    return cuts


def test_long_audio_is_split_inside_its_pauses_and_nothing_is_lost():
    # 110 s of words, in rooms from silent to loud.
    for room in (-90, -60, -50, -40):
        assert 4 <= len(_checked(_words(110, room=room), room)) <= 8
    # The only pause is early: that is where it is cut.
    ((_, cut), _) = _checked([(5, 0.3), (0.5, 0.0), (29, 0.3)])
    assert 5000 < cut < 5500
    # What comes after the last word is no part of its own.
    assert _checked([(27, 0.3), (8, 0.002)], -53) == [(0, 30_000)]
    # Short enough: whole.
    assert _checked([(30, 0.3)]) == [(0, 30_000)]
    # One short request in a long hold, in a room at -50 dBFS.
    assert len(_checked([(2, 0.003), (1, 0.3), (33, 0.003)], -50)) == 1
    # A minute of thinking: the room between is no part.
    first, second = _checked([(5, 0.3), (60, 0.003), (5, 0.3)], -50)
    assert first[1] < second[0]


def test_a_loud_noise_or_a_soft_voice_loses_no_speech():
    cough = (0.4, _db(-2))
    for room in (-60, -50, -40):
        talk = [cough, *_words(13, room=room), (18, _db(-20)), (0.4, _db(room)), *_words(13, room=room)]
        assert _checked(talk, room), f"a cough, then speech over {room} dBFS"
    # Four soft words at the end, over a room at -40 dBFS: split or refused.
    for soft in (-32, -30):
        _checked([(28, _db(-10)), (0.5, _db(-40)), *_words(4.4, soft, -40)], -40)
    # A soft stretch in the middle.
    for soft in (-32, -36, -40):
        assert _checked([*_words(20), *_words(22, soft), *_words(20)])


def test_the_end_of_a_long_hold_costs_no_request():
    # The click of the key that is let go is no part of its own: Whisper would
    # find no words in it, or make some up.
    click = [*_words(29), (2, _db(-60)), (0.06, _db(-15)), (0.3, _db(-60))]
    *_, last = _checked(click)
    assert last[0] < 28_000
    # Nor when the key is held on for long after a click.
    *_, last = _checked([*click, (29, _db(-60))])
    assert last[0] < 28_000
    # The words end just before Whisper's 30 s.
    assert _checked([(29.9, _db(-20)), (0.3, _db(-60)), (2, _db(-60))]) == [(0, 30_000)]
    # A microphone that starts with zeros says nothing about the room.
    # nor when they end, or the recording does, inside a frame.
    for zeros in (0.9, 0.08, 0.11):
        assert _checked([(zeros, 0.0), *_words(39, room=-50)], -50), zeros
    assert _checked([*_words(39, room=-50), (0.02, _db(-50)), (0.005, _db(-65))], -50)


def test_a_voice_near_the_level_of_the_room_is_not_dropped():
    # Turned away from the microphone: 30 s at -42 dBFS. Split or refused.
    _checked([(10, _db(-20)), (1.2, _db(-46)), *[(0.7, _db(-42)), (0.3, _db(-44))] * 30], -46)
    # Soft stretches at -40 dBFS look like a loud room; the 0.5 s at -65 show
    # that they are not.
    for room in (-65, -48.5, -45.5):
        soft = [*[(4.3, _db(-20)), (0.3, _db(-40))] * 6, (0.5, _db(room)), (1.5, _db(-20)), (4, _db(-40))]
        # At -65 the half second is a real pause to cut in.
        assert (_checked(soft, room) is None) == (room != -65)
    # The same with a soft voice that rises and falls.
    ending = [(0.39, _db(-43)), (0.39, _db(-38))] * 5
    soft = [*[(4.3, _db(-20)), (0.3, _db(-43))] * 6, (0.5, _db(-48.5)), (1.5, _db(-20)), *ending]
    assert _checked(soft, -48.5) is None


def test_speech_without_a_clear_pause_is_refused():
    loud = _db(-20)
    for why, parts in {
        "no pause": [(31, loud)],
        "a dip as short as a t or a k": [(0.7, loud), (0.12, 0.0)] * 50,
        "softer words": [(0.7, loud), (0.5, loud / 3)] * 50,
        "one word 16 dB softer": [(20, loud), (0.5, _db(-36)), (20, loud)],
        "three words 16 dB softer": [*[(10, loud), (0.5, _db(-36))] * 3, (10, loud)],
        "six words at -44 dBFS": [*[(5, loud), (0.35, _db(-44))] * 6, (5, loud)],
        "six words at -47 dBFS": [*[(5, loud), (0.35, _db(-47))] * 6, (5, loud)],
        "two soft stretches after zeros": [(0.9, 0.0), *[(13.5, loud), (1.8, _db(-42))] * 2, (13.5, loud)],
        "a cough, then no pause": [(0.4, _db(-2)), (40, loud)],
        "a quiet voice without a pause": [(0.4, _db(-2)), (40, _db(-38))],
        "steady noise and no voice": [(40, _db(-48))],
        "one pause, then more than Whisper takes": [(5, loud), (0.5, 0.0), (31, loud)],
    }.items():
        assert _checked(parts, -90) is None, why


def test_whatever_is_said_every_sample_of_speech_is_in_one_part():
    import random

    rnd, split = random.Random(16), 0
    for _ in range(150):
        room = rnd.choice([-90, -60, -50, -42, -38])
        parts = [(rnd.uniform(0.05, 0.6), _db(-1))] if rnd.random() < 0.5 else []
        while sum(s for s, _ in parts) < 70:
            level = rnd.uniform(max(-50, room + 8), -8)
            parts.append((rnd.choice([0.3, 0.7, 2, 9]) * rnd.uniform(0.7, 1.3), _db(level)))
            if rnd.random() < 0.8:
                parts.append((rnd.choice([0.1, 0.4, 0.8, 12]) * rnd.uniform(0.8, 1.2), _db(room)))
        split += _checked(parts, room) is not None
    assert split > 75, "most are split, not refused"


class _Wave(list):
    """As much of a numpy array as `Model.transcribe` uses, so that this runs
    without numpy too."""

    def astype(self, _kind):
        return self

    def __truediv__(self, by):
        return _Wave(x / by for x in self)

    def tolist(self):
        return list(self)


class _Numpy:
    int16, float32 = "h", "f"

    @staticmethod
    def frombuffer(data, kind):
        import array

        return _Wave(array.array(kind, data))


class _Asr:
    """Stands in for onnx-asr: says `texts` in turn, and holds how long each
    piece it got was and the language it was told."""

    def __init__(self, texts):
        self.texts, self.got, self.told = list(texts), [], []

    def recognize(self, wave, sample_rate, **options):
        self.got.append(len(wave) / sample_rate)
        self.told.append(options.get("language"))
        if options.get("language") == "xx":
            raise ValueError("Unsupported language code(s): 'xx'.")
        text = self.texts.pop(0) if self.texts else f"part {len(self.got)} "
        if isinstance(text, Exception):
            raise text
        return text


def _model(spec, *texts):
    m = object.__new__(local_speech.Model)
    m.np, m.spec, m.options, m.asr, m.detected = _Numpy, spec, {}, _Asr(texts), ""
    return m


def _pcm(*parts):
    import array

    return array.array("h", [round(x * 32767) for x in _speech(*parts, rate=16_000)]).tobytes()


TWO = ((20, 0.3), (0.5, 0.0), (25, 0.3))
THREE = (*TWO, (0.5, 0.0), (20, 0.3))


def test_whisper_gets_long_speech_in_parts():
    m = _model("whisper:small")
    assert m.transcribe(_pcm(*TWO), 16_000) == "part 1 part 2"
    assert m.asr.got == pytest.approx([20.25, 25.25], abs=0.1)
    with pytest.raises(local_speech.LocalSpeechError, match="no clear pause"):
        m.transcribe(_pcm((31, 0.3)), 16_000)
    # A part that holds only silence is not transcribed: Whisper would invent words.
    m = _model("whisper:small")
    m.transcribe(_pcm((5, 0.3), (60, 0.0), (5, 0.3)), 16_000)
    assert sum(m.asr.got) < 50
    m = _model("parakeet:v3")
    assert m.transcribe(_pcm(*TWO), 16_000) == "part 1"


@pytest.mark.parametrize("nothing", ["", " ", "[BLANK_AUDIO]"])
def test_a_part_without_words_makes_the_whole_transcript_an_error(nothing):
    for texts in ([nothing, "do not", "send it"], ["send it", nothing, "to Ann"], ["send it", "to Ann", nothing]):
        with pytest.raises(local_speech.LocalSpeechError, match="Only part of your speech was understood"):
            _model("whisper:small", *texts).transcribe(_pcm(*THREE), 16_000)
    # No words anywhere is no speech, as for a short recording.
    assert _model("whisper:small", nothing, nothing, nothing).transcribe(_pcm(*THREE), 16_000) == ""


def test_a_part_that_fails_fails_the_whole():
    with pytest.raises(RuntimeError, match="broken on purpose"):
        _model("whisper:small", "send it", RuntimeError("broken on purpose")).transcribe(_pcm(*THREE), 16_000)


def test_every_part_is_transcribed_in_one_language():
    # The person's own setting, for each part (and for a short recording).
    m = _model("whisper:small")
    m.transcribe(_pcm(*THREE), 16_000, "bn")
    m.transcribe(_pcm((2, 0.3)), 16_000, "bn")
    assert m.asr.told == ["bn"] * 4
    # Else the one Whisper heard in the first part.
    m = _model("whisper:small")
    hear = m.asr.recognize

    def recognize(wave, sample_rate, **options):
        if not options:
            m.detected = "fr"
        return hear(wave, sample_rate, **options)

    m.asr.recognize = recognize
    m.transcribe(_pcm(*THREE), 16_000)
    assert m.asr.told == [None, "fr", "fr"]
    # And each recording begins anew.
    m.transcribe(_pcm((2, 0.3)), 16_000)
    assert m.asr.told[3:] == [None]
    # A language this Whisper does not know is left to it: still one for all.
    m = _model("whisper:small")
    hear = m.asr.recognize
    m.asr.recognize = recognize
    m.transcribe(_pcm(*THREE), 16_000, "xx")
    assert m.asr.told == ["xx", None, "fr", "fr"]


def test_the_language_whisper_detects_and_its_token_limit_are_seen():
    """onnx-asr 0.13 detects the language with a decode of 3 tokens, and gives
    out neither it nor that a transcript was cut short."""

    class Tokens:
        """One row, as much of a numpy array as the hook uses."""

        def __init__(self, *row):
            self.row, self.shape = row, (1, len(row))

        def __getitem__(self, at):
            return self.row[at[1]]

    class Inner:
        _vocab = {1: "<|startoftranscript|>", 2: "<|fr|>", 3: "hello", 9: "<|endoftext|>"}
        _eos_token_id = 9
        token = 2
        said = Tokens(1, 2, 3, 9)

        def _decoding(self, features, tokens, max_length=448):
            return self.said if max_length != 3 else Tokens(1, self.token, 3)

    class Asr:
        asr = Inner()

    m = _model("whisper:small")
    m.asr = Asr()
    m._watch_language()
    assert m.asr.asr._decoding(None, None) is Inner.said and m.detected == ""
    # All of the room for tokens used: whole only when the end came just then.
    m.asr.asr.said = Tokens(1, 2, *[3] * 445, 9)
    assert m.asr.asr._decoding(None, None) is m.asr.asr.said
    m.asr.asr.said = Tokens(1, 2, *[3] * 446)
    with pytest.raises(local_speech.LocalSpeechError, match="Only part of your speech was understood"):
        m.asr.asr._decoding(None, None)
    m.asr.asr._decoding(None, None, 3)
    assert m.detected == "fr"
    Inner.token = 3  # not a language
    m.asr.asr._decoding(None, None, 3)
    assert m.detected == ""
    m.asr = object()  # another onnx-asr: each part is then detected on its own
    m._watch_language()
