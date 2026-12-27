import io, json, os, re, statistics, sys, tarfile, time, unicodedata, wave
from pathlib import Path
sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "models"))
from endpoint import load_endpoint
from transcribe import local_transcriber


def normalized(text):
    return "".join(c for c in unicodedata.normalize("NFKC", text).lower() if c.isalnum())


def distance(a, b):
    row = list(range(len(b) + 1))
    for i, char in enumerate(a, 1):
        next_row = [i]
        for j, other in enumerate(b, 1): next_row.append(min(next_row[-1]+1, row[j]+1, row[j-1]+(char != other)))
        row = next_row
    return row[-1]


def main(turn_path, adapter, qwen_path, archive, tsv, *terms):
    os.environ.update(HF_HUB_OFFLINE="1", TRANSFORMERS_OFFLINE="1")
    if Path(qwen_path).name != "Qwen3-ASR-0.6B": raise ValueError("approved local Qwen model required")
    import numpy as np
    import torch
    from qwen_asr import Qwen3ASRModel
    endpoint, transcribe = load_endpoint(turn_path), local_transcriber(adapter)
    qwen = Qwen3ASRModel.from_pretrained(str(Path(qwen_path).resolve(strict=True)), dtype=torch.float32, device_map="cpu", max_new_tokens=256)
    rows = {row[1]: row[2] for row in (line.split("\t") for line in Path(tsv).read_text().splitlines())}
    metrics = {name: {"seconds": [], "edits": 0, "chars": 0, "number_errors": 0, "numbers": 0, "term_errors": 0, "terms": 0} for name in ("existing", "qwen")}
    premature = missed = count = matched = 0
    with tarfile.open(archive) as audio:
        for member in audio:
            if not member.isfile() or Path(member.name).name not in rows: continue
            with wave.open(io.BytesIO(audio.extractfile(member).read())) as wav:
                if (wav.getframerate(), wav.getsampwidth(), wav.getnchannels()) != (16000, 2, 1): raise ValueError("unexpected FLEURS format")
                matched += 1; pcm = wav.readframes(wav.getnframes())
            if not 32000 <= len(pcm) <= 953600: continue
            count += 1
            reference = rows[Path(member.name).name]
            missed += endpoint(pcm + bytes(6400)) <= 0.5
            premature += sum(endpoint(pcm[:int(len(pcm)*f)//2*2] + bytes(6400)) > 0.5 for f in (0.25, 0.5, 0.75))
            for name, infer in (("existing", lambda: transcribe(pcm)["text"]), ("qwen", lambda: qwen.transcribe(audio=(np.frombuffer(pcm, dtype="<i2").astype(np.float32)/32768, 16000), language="Korean")[0].text)):
                started = time.monotonic(); result = infer(); m = metrics[name]; m["seconds"].append(time.monotonic()-started)
                ref, hyp = normalized(reference), normalized(result); m["edits"] += distance(ref, hyp); m["chars"] += len(ref)
                expected = re.findall(r"\d+", reference); m["numbers"] += bool(expected); m["number_errors"] += bool(expected and expected != re.findall(r"\d+", result))
                for term in filter(normalized, terms):
                    m["terms"] += normalized(term) in ref; m["term_errors"] += normalized(term) in ref and normalized(term) not in hyp
    for m in metrics.values():
        m["cer"] = m["edits"]/m["chars"]; m["first_s"] = m["seconds"][0]; timings = sorted(m.pop("seconds")); m["median_s"] = statistics.median(timings); m["p95_s"] = timings[min(len(timings)-1, int(0.95*len(timings)))]
    print(json.dumps({"clips": count, "metadata": len(rows), "archive_entries": len(audio.members), "matched": matched, "length_excluded": matched-count, "prefixes": count * 3, "premature": premature, "missed": missed, "stt": metrics}))


if __name__ == "__main__": main(*sys.argv[1:])
