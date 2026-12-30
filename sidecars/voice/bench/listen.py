import argparse
import io
import json
import re
import tarfile
import unicodedata
from concurrent.futures import ThreadPoolExecutor
from itertools import islice
from pathlib import Path
from time import perf_counter

import numpy as np
import soundfile as sf


def clean(text):
    return "".join(c for c in unicodedata.normalize("NFKC", text).lower() if c.isalnum())


def edits(a, b):
    row = list(range(len(b) + 1))
    for i, x in enumerate(a):
        nxt = [i + 1]
        for j, y in enumerate(b):
            nxt.append(min(nxt[j] + 1, row[j + 1] + 1, row[j] + (x != y)))
        row = nxt
    return row[-1]


def samples(root):
    rows = (root / "test.tsv").read_text(encoding="utf-8").splitlines()
    labels = {name: raw for _, name, raw, *_ in (line.split("\t") for line in rows)}
    with tarfile.open(root / "audio/test.tar.gz", "r|gz") as archive:
        for entry in archive:
            name = Path(entry.name).name
            if entry.isfile() and name in labels:
                audio, rate = sf.read(io.BytesIO(archive.extractfile(entry).read()), dtype="float32")
                if audio.ndim != 1 or rate != 16000:
                    raise ValueError("expected mono 16 kHz")
                yield (audio * 32768).clip(-32768, 32767).astype("<i2"), labels[name]


def speech_scores(detect, audio):
    pcm = audio.tobytes()
    frames = (detect(pcm[i:i + 640], 0) for i in range(0, len(pcm), 640))
    return np.array([p for frame in frames for p, _ in frame] + [p for p, _ in detect(b"", 0)])


def segment(audio, scores, cutoff=0.5):
    voiced = np.flatnonzero(scores >= cutoff)
    if len(voiced) < 2:
        return None
    start, end = voiced[0] * 512, (voiced[-1] + 1) * 512
    pcm = audio[start:end].tobytes()
    ends = (voiced + 1 - voiced[0]) * 1024
    return (pcm, ends[len(voiced) // 2 - 1], zip(ends, (np.diff(voiced) - 1) * 32),
            audio[max(0, start - 3200):start].tobytes(), audio[end:end + 3200].tobytes())


def measure(recognize):
    from models.endpoint import load_endpoint
    from models.vad import load_vad

    parser = argparse.ArgumentParser()
    parser.add_argument("root", type=Path)
    parser.add_argument("--limit", type=int, default=100)
    parser.add_argument("--task", action="append", default=[])
    parser.add_argument("--queue", action="store_true")
    args = parser.parse_args()
    complete, detect = load_endpoint(), load_vad()
    complete(bytes(32000))
    recognize(bytes(32000))
    asr, turn, pauses = [], [], []
    undetected = early = missed = errors = chars = numbers = wrong_numbers = tasks = wrong_tasks = 0
    for audio, reference in islice(samples(args.root), None if args.queue else args.limit):
        parts = segment(audio, speech_scores(detect, audio))
        if parts is None:
            undetected += 1
            continue
        pcm, mid, gaps, lead, tail = parts
        if args.queue and len(pcm) > 160000:
            continue
        pauses.extend(complete(pcm[:end]) for end, gap in gaps if gap >= 1000)
        early += complete(pcm[:mid])
        start = perf_counter()
        incomplete = not complete(pcm)
        missed += incomplete
        turn.append(1000 + (perf_counter() - start) * 1000 + 1000 * incomplete)
        pcm = lead + pcm + tail
        start = perf_counter()
        text = recognize(pcm)["text"]
        asr.append((perf_counter() - start) * 1000)
        if args.queue:
            long_clip = (pcm * (9600000 // len(pcm) + 1))[:9600000]
            with ThreadPoolExecutor(1) as pool:
                long_job = pool.submit(recognize, long_clip)
                start = perf_counter()
                pool.submit(recognize, pcm).result()
                busy = (perf_counter() - start) * 1000
                long_job.result()
            print(json.dumps(dict(idle_ms=asr[-1], busy_ms=busy, extra_ms=busy - asr[-1])))
            return
        a, b = clean(reference), clean(text)
        chars += len(a)
        errors += edits(a, b)
        digits = [re.findall(r"\d+", s) for s in (reference, text)]
        numbers += any(digits)
        wrong_numbers += digits[0] != digits[1]
        for name in map(clean, args.task):
            tasks += name in a or name in b
            wrong_tasks += a.count(name) != b.count(name)
    n = len(asr)
    if not n or not chars:
        raise ValueError("no labeled speech")
    print(json.dumps(dict(samples=n + undetected, undetected=undetected, cer=errors / chars, early=early / n, missed=missed / n,
                          pauses=len(pauses), pause_ends=sum(pauses),
                          number_errors=wrong_numbers, numbers=numbers, task_errors=wrong_tasks, tasks=tasks,
                          asr_ms=np.percentile(asr, [50, 95]).tolist(), end_ms=np.percentile(turn, [50, 95]).tolist())))


if __name__ == "__main__":
    from models.transcribe import transcribe
    measure(transcribe)
