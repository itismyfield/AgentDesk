import os

import numpy as np
import onnxruntime as ort


def load_vad():
    session = ort.InferenceSession(os.environ["VOICE_SILERO"], providers=["CPUExecutionProvider"])
    streams = {}

    def detect(pcm, speaker):
        data, context, state = streams.pop(speaker, (b"", bytes(128), None))
        data += pcm
        frames = []
        while len(data) >= 1024 or (data and not pcm):
            chunk, data = data[:1024], data[1024:]
            audio = np.frombuffer(context + chunk.ljust(1024, b"\0"), "<i2").astype(np.float32) / 32768
            if state is None:
                state = np.zeros((2, 1, 128), dtype=np.float32)
            score, state = session.run(None, {"input": audio[None], "state": state, "sr": np.array(16000, dtype=np.int64)})
            frames.append((score.item(), chunk))
            context = chunk[-128:]
        if pcm:
            streams[speaker] = data, context, state
        return frames

    return detect
