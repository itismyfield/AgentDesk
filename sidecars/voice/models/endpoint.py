import os

import numpy as np
import onnxruntime as ort
from transformers import WhisperFeatureExtractor


def load_endpoint(threshold=0.5):
    session = ort.InferenceSession(os.environ["VOICE_SMART_TURN"], providers=["CPUExecutionProvider"])
    extract = WhisperFeatureExtractor(chunk_length=8)

    def complete(pcm):
        audio = np.frombuffer(pcm[-256000:], dtype="<i2").astype(np.float32) / 32768
        padded = np.pad(audio, (128000 - len(audio), 0))
        features = extract(padded, sampling_rate=16000, do_normalize=True, return_tensors="np")
        probability = session.run(None, {"input_features": features.input_features})[0].item()
        return probability if threshold is None else probability > threshold

    return complete
