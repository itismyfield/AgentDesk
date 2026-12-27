import argparse
import io
import json
import re
import tarfile
import unicodedata
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from threading import Event
from time import perf_counter

import numpy as np
import soundfile as sf

from models.endpoint import load_endpoint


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


def measure(recognize):
    parser = argparse.ArgumentParser()
    parser.add_argument("root", type=Path)
    parser.add_argument("--limit", type=int, default=100)
    parser.add_argument("--task", action="append", default=[])
    parser.add_argument("--queue", action="store_true")
    args = parser.parse_args()
    complete = load_endpoint()
    complete(bytes(32000))
    recognize(bytes(32000))
    asr, turn, pauses = [], [], []
    early = missed = errors = chars = numbers = wrong_numbers = tasks = wrong_tasks = 0
    for audio, reference in samples(args.root):
        frames = audio[:len(audio) // 320 * 320].reshape(-1, 320)
        voiced = np.flatnonzero(np.mean(frames.astype(float) ** 2, axis=1) > 300 ** 2)
        if len(voiced) < 2:
            continue
        pcm = audio[voiced[0] * 320:(voiced[-1] + 1) * 320].tobytes()
        if args.queue and len(pcm) > 160000:
            continue
        for index in np.flatnonzero(np.diff(voiced) > 15):
            pauses.append(complete(pcm[:(voiced[index] + 1 - voiced[0]) * 640]))
        mid = (voiced[len(voiced) // 2 - 1] + 1 - voiced[0]) * 640
        early += complete(pcm[:mid])
        start = perf_counter()
        missed += not complete(pcm)
        turn.append(300 + (perf_counter() - start) * 1000)
        start = perf_counter()
        text = recognize(pcm)["text"]
        asr.append((perf_counter() - start) * 1000)
        if args.queue:
            submitted = Event()
            long_clip = (pcm * (9600000 // len(pcm) + 1))[:9600000]
            with ThreadPoolExecutor(1) as pool:
                long_job = pool.submit(recognize, long_clip, submitted)
                if not submitted.wait(15):
                    raise TimeoutError("long recording not submitted")
                start = perf_counter()
                recognize(pcm)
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
        if len(asr) == args.limit:
            break
    n = len(asr)
    if not n or not chars:
        raise ValueError("no labeled speech")
    print(json.dumps(dict(samples=n, cer=errors / chars, early=early / n, missed=missed / n,
                          pauses=len(pauses), pause_ends=sum(pauses),
                          number_errors=wrong_numbers, numbers=numbers, task_errors=wrong_tasks, tasks=tasks,
                          asr_ms=np.percentile(asr, [50, 95]).tolist(), end_ms=np.percentile(turn, [50, 95]).tolist())))


if __name__ == "__main__":
    from models.transcribe import transcribe
    measure(transcribe)
