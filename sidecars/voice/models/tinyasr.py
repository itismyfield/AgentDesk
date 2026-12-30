import ctypes
import json
import os

import numpy as np


def load_tinyasr():
    home, vad = os.environ.get("VOICE_TINYASR", ""), os.environ.get("VOICE_SILERO", "")
    if not os.path.isabs(home):
        raise RuntimeError("VOICE_TINYASR에 TinyASR 폴더의 절대 경로를 적어 주세요")
    library, weights = os.path.join(home, "libtinyasr.dylib"), os.path.join(home, "ko.tzf")
    for path in (library, weights, vad):
        if not os.path.isfile(path):
            raise RuntimeError(f"TinyASR 파일이 없습니다: {path or 'VOICE_SILERO'}")
    try:
        lib = ctypes.CDLL(library)
        version = lib.tinyasr_version()
    except (OSError, AttributeError) as error:
        raise RuntimeError(f"TinyASR 라이브러리를 읽지 못했습니다: {error}") from None
    if version != 10:
        raise RuntimeError(f"TinyASR 라이브러리 버전 {version}은 지원하지 않습니다")
    pointer, text, size = ctypes.c_void_p, ctypes.c_char_p, ctypes.c_size_t
    for name, result, arguments in (
        ("load_file", pointer, [text, text, text, size]),
        ("set_threads", None, [pointer, ctypes.c_uint32]),
        ("file_new", pointer, [pointer, text, ctypes.c_uint32, text, size]),
        ("file_push", None, [pointer, pointer, size]),
        ("file_finish", None, [pointer]),
        ("file_next", text, [pointer]),
        ("file_free", None, [pointer]),
    ):
        function = getattr(lib, "tinyasr_" + name)
        function.restype, function.argtypes = result, arguments
    reason = ctypes.create_string_buffer(512)

    def checked(handle):
        if not handle:
            raise RuntimeError("TinyASR 모델을 읽지 못했습니다: " + reason.value.decode(errors="replace"))
        return handle

    models = checked(lib.tinyasr_load_file(weights.encode(), vad.encode(), reason, len(reason)))
    lib.tinyasr_set_threads(models, 4)

    def recognize(pcm):
        audio = np.frombuffer(pcm, dtype="<i2").astype(np.float32) / 32768
        file = checked(lib.tinyasr_file_new(models, b"ko", 0, reason, len(reason)))
        try:
            lib.tinyasr_file_push(file, audio.ctypes.data, len(audio))
            lib.tinyasr_file_finish(file)
            words = [word for part in iter(lambda: lib.tinyasr_file_next(file), None) for word in json.loads(part)]
        finally:
            lib.tinyasr_file_free(file)
        return {"text": "".join(word["text"] if word.get("join") else " " + word["text"] for word in words).strip(), "confidence": None}

    recognize(bytes(3200))
    return recognize
