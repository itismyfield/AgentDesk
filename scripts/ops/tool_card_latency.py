import argparse
import json
from collections import defaultdict
from dataclasses import dataclass, field
from datetime import datetime, timezone
from math import ceil
from pathlib import Path
from statistics import median


CARD_SUFFIX = "#card"


@dataclass
class Samples:
    calls: int = 0
    seconds: list[float] = field(default_factory=list)

    def report(self, label: str) -> str:
        ordered = sorted(self.seconds)
        n = len(ordered)
        prefix = f"{label} n={n}"
        if not n:
            return f"{prefix} p50=- p95=- max=- unposted={self.calls}"
        p95 = ordered[ceil(0.95 * n) - 1]
        return (
            f"{prefix} p50={median(ordered):.6f}s p95={p95:.6f}s "
            f"max={ordered[-1]:.6f}s unposted={self.calls - n}"
        )


def timestamp(value: str) -> datetime:
    at = datetime.fromisoformat(value)
    return at if at.tzinfo is not None else at.replace(tzinfo=timezone.utc)


def close_run(pending: dict[str, datetime | None], closing_key: str) -> list[datetime]:
    if closing_key not in pending:
        return []
    members = []
    for key in list(pending):
        called_at = pending.pop(key)
        if called_at is not None:
            members.append(called_at)
        if key == closing_key:
            break
    return members


def measure(
    path: Path,
    since: datetime | None,
    until: datetime | None,
    channels: defaultdict[int, Samples],
) -> None:
    pending: defaultdict[tuple[int, str], dict[str, datetime | None]] = defaultdict(dict)
    cards: dict[tuple[int, str, str], list[datetime]] = {}
    attempts: dict[int, tuple[int, str, str]] = {}
    if path.parent.name.isdecimal():
        channels[int(path.parent.name)]

    with path.open("rb") as ledger:
        for line_number, raw in enumerate(ledger, 1):
            if not raw.endswith(b"\n"):
                break
            error_detail = "invalid ledger record"
            try:
                row = json.loads(raw)
                entry = row["entry"]
                kind = entry["type"]
                if kind == "posted":
                    card = attempts.pop(entry["serial"], None)
                    if card is not None and card in cards:
                        posted_at = timestamp(row["at"])
                        delays = [(posted_at - at).total_seconds() for at in cards.pop(card)]
                        if any(delay < 0 for delay in delays):
                            error_detail = "posted receipt predates its tool record"
                            raise ValueError(error_detail)
                        channels[card[0]].seconds.extend(delays)
                    continue
                if kind not in ("excluded", "prepared"):
                    continue

                key = entry["unit_key"]
                channel = key["channel_id"]
                samples = channels[channel]
                if key["kind"] != "tool":
                    continue
                provider, native_key = key["provider"], key["native_key"]
                run = pending[channel, provider]
                reason = entry["reason"] if kind == "excluded" else None
                if reason in ("tool_call_card", "tool_call_panel"):
                    at = timestamp(row["at"])
                    selected = (since is None or since <= at) and (until is None or at < until)
                    if selected:
                        samples.calls += 1
                    if reason == "tool_call_card":
                        run[native_key] = at if selected else None
                elif native_key.endswith(CARD_SUFFIX) and (
                    kind == "prepared" or reason == "tool_card_empty"
                ):
                    card = (channel, provider, native_key)
                    if card not in cards:
                        members = close_run(run, native_key.removesuffix(CARD_SUFFIX))
                        if kind == "prepared" and members:
                            cards[card] = members
                    if kind == "prepared" and card in cards:
                        attempts[entry["serial"]] = card
            except (AttributeError, KeyError, TypeError, ValueError):
                raise ValueError(f"{path}:{line_number}: {error_detail}") from None


def main() -> None:
    parser = argparse.ArgumentParser(
        description="Measure seconds from tui_o tool-call records to the first card receipt. "
        "n counts posted calls. p50 is the median and p95 uses nearest rank.",
        epilog="ISO timestamps without an offset use UTC. The window selects tool records. "
        "Receipts after --until still count. Tool calls routed to the panel count as unposted.",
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
        total.seconds.extend(samples.seconds)
    print(total.report("total"))


if __name__ == "__main__":
    main()
