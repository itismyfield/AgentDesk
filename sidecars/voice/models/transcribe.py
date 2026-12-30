import io
import os
from contextlib import redirect_stderr, redirect_stdout

os.environ["HF_HUB_OFFLINE"] = "1"

import numpy as np


def load_transcriber():
    import torch
    from transformers import AutoConfig, AutoModelForSpeechSeq2Seq, AutoProcessor

    name = os.environ.get("VOICE_TRANSCRIBE_MODEL", "")
    options = dict(local_files_only=True, trust_remote_code=False)
    device = "mps" if torch.backends.mps.is_available() else "cpu"
    dtype = torch.float16 if device == "mps" else torch.float32
    try:
        with redirect_stdout(io.StringIO()), redirect_stderr(io.StringIO()):
            if name != "CohereLabs/cohere-transcribe-2.0" and not os.path.isdir(name):
                raise ValueError()
            if AutoConfig.from_pretrained(name, **options).model_type != "cohere_asr_v2":
                raise ValueError()
            proc = AutoProcessor.from_pretrained(name, **options)
            model = AutoModelForSpeechSeq2Seq.from_pretrained(
                name, dtype=dtype, use_safetensors=True, **options
            ).to(device).eval()
    except Exception:
        raise RuntimeError("local transcription model unavailable or unsupported") from None

    def recognize(pcm):
        try:
            with redirect_stdout(io.StringIO()), redirect_stderr(io.StringIO()), torch.inference_mode():
                audio = np.frombuffer(pcm, dtype="<i2").astype(np.float32) / 32768
                inputs = proc.apply_transcription_request(audio, language="ko").to(device, dtype=model.dtype)
                out = model.generate(**inputs, max_new_tokens=512)
                text = proc.decode(out, skip_special_tokens=True, audio_chunk_index=inputs["audio_chunk_index"])[0].strip()
            return {"text": text, "confidence": None}
        except Exception:
            raise RuntimeError("transcription unavailable") from None

    return recognize


if os.environ.get("VOICE_TRANSCRIBE_MODEL") == "TinyASR":
    from .tinyasr import load_tinyasr
    transcribe = load_tinyasr()
else:
    transcribe = load_transcriber()
