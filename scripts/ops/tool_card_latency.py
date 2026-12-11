import argparse
import json
from collections import defaultdict
from dataclasses import dataclass, field
from datetime import datetime, timezone
from math import ceil
from pathlib import Path
from statistics import median


CARD_SUFFIX = "#card"
ToolKey = tuple[int, str, str]


@dataclass
class Samples:
    calls: int = 0
    ambiguous: int = 0
    seconds: list[float] = field(default_factory=list)

    def report(self, label: str) -> str:
        ordered = sorted(self.seconds)
        n = len(ordered)
        prefix = f"{label} n={n}"
        suffix = f"unposted={self.calls - n} ambiguous={self.ambiguous}"
        if not n:
            return f"{prefix} p50=- p95=- max=- {suffix}"
        p95 = ordered[ceil(0.95 * n) - 1]
        return (
            f"{prefix} p50={median(ordered):.6f}s p95={p95:.6f}s "
            f"max={ordered[-1]:.6f}s {suffix}"
        )


def timestamp(value: str) -> datetime:
    at = datetime.fromisoformat(value)
    return at if at.tzinfo is not None else at.replace(tzinfo=timezone.utc)


def measure(
    path: Path,
    since: datetime | None,
    until: datetime | None,
    channels: defaultdict[int, Samples],
) -> None:
    calls: dict[ToolKey, tuple[int, datetime]] = {}
    boundaries: set[ToolKey] = set()
    attempts: dict[int, ToolKey] = {}
    receipts: dict[ToolKey, datetime] = {}
    last_legacy_receipt: dict[tuple[int, str], int] = {}
    if path.parent.name.isdecimal():
        channels[int(path.parent.name)]

    with path.open("rb") as ledger:
        for line_number, raw in enumerate(ledger, 1):
            if not raw.endswith(b"\n"):
                break
            try:
                row = json.loads(raw)
                entry = row["entry"]
                kind = entry["type"]
                if kind == "posted":
                    card = attempts.pop(entry["serial"], None)
                    if card is not None:
                        members = entry.get("tool_card_members")
                        if members is None:
                            members = [card[2]]
                            last_legacy_receipt[card[:2]] = line_number
                        elif (
                            not isinstance(members, list)
                            or not members
                            or not all(isinstance(member, str) and member for member in members)
                            or members[-1] != card[2]
                        ):
                            raise ValueError("invalid card members")
                        posted_at = timestamp(row["at"])
                        for member in members:
                            receipts.setdefault((*card[:2], member), posted_at)
                    continue
                if kind not in ("excluded", "prepared"):
                    continue

                key = entry["unit_key"]
                channel = key["channel_id"]
                samples = channels[channel]
                if key["kind"] != "tool":
                    continue
                provider, native_key = key["provider"], key["native_key"]
                reason = entry["reason"] if kind == "excluded" else None
                if reason in ("tool_call_card", "tool_call_panel"):
                    at = timestamp(row["at"])
                    selected = (since is None or since <= at) and (until is None or at < until)
                    if selected:
                        samples.calls += 1
                        if reason == "tool_call_card":
                            calls[channel, provider, native_key] = line_number, at
                elif native_key.endswith(CARD_SUFFIX) and (
                    kind == "prepared" or reason == "tool_card_empty"
                ):
                    card = (channel, provider, native_key.removesuffix(CARD_SUFFIX))
                    boundaries.add(card)
                    if kind == "prepared":
                        attempts[entry["serial"]] = card
            except (AttributeError, KeyError, TypeError, ValueError):
                raise ValueError(f"{path}:{line_number}: invalid ledger record") from None

    for key, (line_number, called_at) in calls.items():
        samples = channels[key[0]]
        posted_at = receipts.get(key)
        if posted_at is not None:
            delay = (posted_at - called_at).total_seconds()
            if delay < 0:
                raise ValueError(f"{path}:{line_number}: posted receipt predates its tool record")
            samples.seconds.append(delay)
        elif key not in boundaries and line_number < last_legacy_receipt.get(key[:2], 0):
            samples.ambiguous += 1


def main() -> int:
    parser = argparse.ArgumentParser(
        description="Measure seconds from tui_o tool-call records to the first card receipt. "
        "n counts calls with confirmed receipts. p50 is the median and p95 uses nearest rank.",
        epilog="ISO timestamps without an offset use UTC. The window selects tool records. "
        "Receipts after --until still count. Unposted counts calls without confirmed receipts. "
        "Latency statistics use confirmed calls. Ambiguous membership exits with status 2.",
    )
    parser.add_argument("ledgers", metavar="ledger.jsonl", type=Path, nargs="+")
    parser.add_argument("--since", metavar="ISO", type=timestamp, help="inclusive tool-record start")
    parser.add_argument("--until", metavar="ISO", type=timestamp, help="exclusive tool-record end")
    args = parser.parse_args()
    if args.since is not None and args.until is not None and args.since >= args.until:
        parser.error("--since must be earlier than --until")

    channels = defaultdict(Samples)
    try:
        for path in dict.fromkeys(args.ledgers):
            measure(path, args.since, args.until, channels)
    except (OSError, ValueError) as error:
        parser.exit(1, f"{parser.prog}: {error}\n")

    total = Samples()
    for channel, samples in sorted(channels.items()):
        print(samples.report(f"channel={channel}"))
        total.calls += samples.calls
        total.ambiguous += samples.ambiguous
        total.seconds.extend(samples.seconds)
    print(total.report("total"))
    return 2 if total.ambiguous else 0


if __name__ == "__main__":
    raise SystemExit(main())
