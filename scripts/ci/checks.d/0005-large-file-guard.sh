if run_check guards "Large file guard"; then
git ls-tree -rlz HEAD | "$PYTHON" -c '
import sys
failed = False
for row in sys.stdin.buffer.read().split(b"\0"):
    if row:
        meta, path = row.split(b"\t", 1)
        _, kind, _, size = meta.split()
        if kind == b"blob" and int(size) > 10 * 1024 * 1024:
            print(f"ERROR: tracked file exceeds 10 MiB: {path!r} ({int(size)} bytes)")
            failed = True
sys.exit(failed)'
fi
