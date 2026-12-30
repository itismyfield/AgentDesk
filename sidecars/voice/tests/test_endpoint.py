import base64
import contextlib
import ctypes
import json
import os
import runpy
import selectors
import struct
import subprocess
import sys
import tempfile
import threading
import unittest
from pathlib import Path
from types import SimpleNamespace

VOICE = Path(__file__).resolve().parents[1]
MODEL = "CohereLabs/cohere-transcribe-2.0"
PCM = struct.pack("<4h", -32768, -1, 0, 32767)
PRIVATE = "private-fixture-result"


def request(pcm):
    return base64.b64encode(pcm) + b"\n"


def fake_worker():
    mode = os.environ["FAKE_MODE"]
    device = "mps" if os.environ["FAKE_MPS"] == "1" else "cpu"
    dtype = "float16" if device == "mps" else "float32"
    attempts = []
    denied = []

    def check(name, options):
        assert name == os.environ["VOICE_TRANSCRIBE_MODEL"]
        assert options == {"local_files_only": True, "trust_remote_code": False}
        assert os.environ["HF_HUB_OFFLINE"] == "1"

    class Array(list):
        def astype(self, value):
            assert value == "float32"
            return self

        def __truediv__(self, value):
            assert value == 32768
            return Array(x / value for x in self)

        @property
        def ctypes(self):
            return SimpleNamespace(data=self)

    def frombuffer(data, dtype):
        assert dtype == "<i2"
        return Array(struct.unpack("<" + "h" * (len(data) // 2), data))

    class Config:
        @staticmethod
        def from_pretrained(name, **options):
            check(name, options)
            if mode == "missing":
                raise RuntimeError(PRIVATE)
            return SimpleNamespace(model_type="qwen3_asr" if mode == "unsupported" else "cohere_asr_v2")

    class Batch(dict):
        def to(self, target, dtype):
            assert target == device and dtype == model.dtype
            return self

    class Processor:
        @staticmethod
        def from_pretrained(name, **options):
            check(name, options)
            attempts.append("processor")
            print(PRIVATE)
            return Processor()

        def apply_transcription_request(self, audio, language):
            assert language == "ko"
            print(PRIVATE, file=sys.stderr)
            if audio == [42 / 32768]:
                raise RuntimeError(PRIVATE)
            assert audio == [-1, -1 / 32768, 0, 32767 / 32768]
            return Batch(audio_chunk_index=[(0, None)], input_features=audio)

        def decode(self, output, skip_special_tokens, audio_chunk_index):
            assert output == "generated" and skip_special_tokens and audio_chunk_index == [(0, None)]
            return [" 요청 42 "]

    class Model:
        @staticmethod
        def from_pretrained(name, dtype, use_safetensors, **options):
            check(name, options)
            assert use_safetensors and dtype == model.dtype
            attempts.append("model")
            return model

        def to(self, target):
            assert target == device
            return self

        def eval(self):
            return self

        def generate(self, max_new_tokens, **inputs):
            assert max_new_tokens == 512 and inputs["audio_chunk_index"] == [(0, None)]
            assert inputs["input_features"] == [-1, -1 / 32768, 0, 32767 / 32768]
            if mode == "blocked":
                os.write(2, b"ready\n")
                threading.Event().wait()
            return "generated"

    class TinyLibrary:
        def __init__(self, path):
            assert path == os.path.join(os.environ["VOICE_TINYASR"], "libtinyasr.dylib")

        def tinyasr_version():
            return 10

        def tinyasr_load_file(weights, vad, reason, size):
            assert [weights.decode(), vad.decode()] == [
                os.path.join(os.environ["VOICE_TINYASR"], "ko.tzf"), os.environ["VOICE_SILERO"]]
            if mode == "corrupt":
                reason.value = b"bad header"
                return None
            attempts.append("tiny")
            return 1

        def tinyasr_set_threads(models, count):
            pass

        def tinyasr_file_new(models, language, beam, reason, size):
            assert language == b"ko"
            return 2

        def tinyasr_file_push(file, audio, count):
            assert len(audio) == count
            TinyLibrary.parts = [b'[{"text":"\xec\x9a\x94"},{"text":"\xec\xb2\xad","join":true}]', b'[{"text":"42"}]'] if any(audio) else []

        def tinyasr_file_finish(file):
            pass

        def tinyasr_file_next(file):
            return TinyLibrary.parts.pop(0) if TinyLibrary.parts else None

        def tinyasr_file_free(file):
            pass

        def __getattribute__(self, name):
            return getattr(TinyLibrary, name)

    def refused(*args):
        raise AssertionError("model that was not selected")

    tiny = os.environ.get("VOICE_TRANSCRIBE_MODEL") == "TinyASR"
    ctypes.CDLL = TinyLibrary if tiny else refused
    model = Model()
    model.dtype = dtype
    sys.modules["numpy"] = SimpleNamespace(float32="float32", frombuffer=frombuffer)
    sys.modules["torch"] = SimpleNamespace(
        float32="float32", float16="float16",
        backends=SimpleNamespace(mps=SimpleNamespace(is_available=lambda: device == "mps")),
        inference_mode=contextlib.nullcontext,
    )
    sys.modules["transformers"] = SimpleNamespace(
        AutoConfig=Config, AutoProcessor=Processor, AutoModelForSpeechSeq2Seq=Model,
    )

    def audit(event, args):
        if (event == "open" and isinstance(args[2], int) and args[2] & (
            os.O_WRONLY | os.O_RDWR | os.O_CREAT | os.O_TRUNC | os.O_APPEND
        )) or event.startswith("socket.") or event == "os.mkdir":
            denied.append(event)
            raise RuntimeError("fixture I/O denied")

    sys.addaudithook(audit)
    sys.argv = ["models.worker", "transcribe"]
    try:
        runpy.run_module("models.worker", run_name="__main__")
        assert attempts == (["tiny"] if tiny else ["processor", "model"])
    finally:
        assert not denied
        if mode in {"unsupported", "missing", "bad_name", "corrupt"}:
            assert attempts == []


class VoiceTranscription(unittest.TestCase):
    def env(self, root, model=MODEL, mode="normal", mps=False, home=None):
        env = {
            "PATH": os.environ.get("PATH", ""),
            "HOME": str(root), "TMPDIR": str(root), "PYTHONPATH": str(VOICE),
            "FAKE_MODE": mode, "FAKE_MPS": str(int(mps)),
            "HF_HUB_OFFLINE": "0",
        }
        if model is not None:
            env["VOICE_TRANSCRIBE_MODEL"] = model
        if model == "TinyASR":
            env.update(VOICE_TINYASR=str(root) if home is None else home, VOICE_SILERO=os.path.join(root, "silero.onnx"))
        return env

    def run_worker(self, root, data, **kwargs):
        return subprocess.run(
            [sys.executable, "-B", str(Path(__file__).resolve())],
            cwd=root, env=self.env(root, **kwargs), input=data, capture_output=True, timeout=5,
        )

    def test_voice_local_transcription_contract(self):
        for mps in (False, True):
            with self.subTest(mps=mps), tempfile.TemporaryDirectory() as root:
                result = self.run_worker(root, request(PCM) * 2, mps=mps, model=root if mps else MODEL)
                self.assertEqual(result.returncode, 0)
                self.assertEqual(result.stderr, b"")
                self.assertEqual(list(map(json.loads, result.stdout.splitlines())),
                                 [{"text": "요청 42", "confidence": None}] * 2)

    def test_voice_unsupported_local_model_fails_closed(self):
        with tempfile.TemporaryDirectory() as root:
            for model, mode in ((root, "unsupported"), (MODEL, "missing"),
                                ("Qwen/Qwen3-ASR-0.6B", "bad_name"), (None, "bad_name")):
                with self.subTest(mode=mode, model=model):
                    result = self.run_worker(root, request(PCM), model=model, mode=mode)
                    self.assertNotEqual(result.returncode, 0)
                    self.assertIn(b"local transcription model unavailable or unsupported", result.stderr)
                    self.assertNotIn(PRIVATE.encode(), result.stderr)
                    self.assertEqual(result.stdout, b"")
                    self.assertEqual(os.listdir(root), [])

    def test_voice_selected_tinyasr_loads_alone_or_says_why(self):
        names = ["ko.tzf", "libtinyasr.dylib", "silero.onnx"]
        for absent, mode in ((None, "normal"), (None, "corrupt"), *((name, "missing") for name in names)):
            with self.subTest(absent=absent, mode=mode), tempfile.TemporaryDirectory() as root:
                for name in names:
                    if name != absent:
                        Path(root, name).touch()
                result = self.run_worker(root, request(PCM) * 2, model="TinyASR", mode=mode)
                if mode == "normal":
                    self.assertEqual((result.returncode, result.stderr), (0, b""))
                    self.assertEqual(list(map(json.loads, result.stdout.splitlines())),
                                     [{"text": "요청 42", "confidence": None}] * 2)
                    continue
                self.assertNotEqual(result.returncode, 0)
                self.assertEqual(result.stdout, b"")
                reason = result.stderr.decode().splitlines()[-1]
                self.assertIn(os.path.join(root, absent) if absent else "bad header", reason)

        for home in ("", "models"):
            with self.subTest(home=home), tempfile.TemporaryDirectory() as root:
                result = self.run_worker(root, request(PCM), model="TinyASR", home=home)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("VOICE_TINYASR", result.stderr.decode().splitlines()[-1])

    def test_voice_audio_never_persisted(self):
        with tempfile.TemporaryDirectory() as root:
            result = self.run_worker(root, request(PCM) + request(struct.pack("<h", 42)) + request(b"\x00") + request(PCM))
            self.assertEqual(result.returncode, 0)
            self.assertEqual(result.stderr, b"")
            self.assertEqual(list(map(json.loads, result.stdout.splitlines())),
                             [{"text": "요청 42", "confidence": None}, None, None, {"text": "요청 42", "confidence": None}])
            self.assertNotIn(PRIVATE.encode(), result.stdout)
            self.assertEqual(os.listdir(root), [])
            with subprocess.Popen(
                [sys.executable, "-B", str(Path(__file__).resolve())], cwd=root, env=self.env(root, mode="blocked"),
                stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
            ) as child:
                try:
                    child.stdin.write(request(PCM))
                    child.stdin.flush()
                    with selectors.DefaultSelector() as selector:
                        selector.register(child.stderr, selectors.EVENT_READ)
                        self.assertTrue(selector.select(5))
                        self.assertEqual(child.stderr.readline(), b"ready\n")
                    self.assertEqual(os.listdir(root), [])
                finally:
                    child.kill()
                    child.communicate(timeout=5)
                self.assertNotEqual(child.returncode, 0)
            self.assertEqual(os.listdir(root), [])


if __name__ == "__main__":
    fake_worker()
