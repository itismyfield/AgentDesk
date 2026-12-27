import hashlib
from pathlib import Path


def load_endpoint(path):
    model = Path(path)
    if (not model.is_file() or model.stat().st_size > 9_000_000
            or hashlib.sha256(model.read_bytes()).hexdigest() != "2bb026316b14a660486a75b1733cd3fbab8c2fd0314dc9af7be49f8cca967e4f"):
        raise ValueError("Smart Turn model missing or invalid")
    import numpy as np
    import onnxruntime as ort
    from transformers import WhisperFeatureExtractor
    cfg = ort.SessionOptions(); cfg.intra_op_num_threads = 1
    session = ort.InferenceSession(str(model), sess_options=cfg, providers=["CPUExecutionProvider"])
    features = WhisperFeatureExtractor(chunk_length=8)

    def probability(pcm):
        if not pcm or len(pcm) % 2 or len(pcm) > 960000:
            raise ValueError("invalid PCM")
        samples = np.frombuffer(pcm[-256000:], dtype="<i2").astype(np.float32) / 32768
        samples = np.pad(samples, (128000 - len(samples), 0))
        inputs = features(samples, sampling_rate=16000, return_tensors="np", do_normalize=True)
        score = float(session.run(None, {"input_features": inputs.input_features.astype(np.float32)})[0].item())
        if not np.isfinite(score) or not 0 <= score <= 1:
            raise ValueError("invalid endpoint prediction")
        return score

    return probability
