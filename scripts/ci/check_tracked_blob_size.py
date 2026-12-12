import os
import subprocess
import sys

if __name__ == "__main__":
    tree = subprocess.check_output(["git", "ls-tree", "-rlz", "HEAD"])
    failed = False
    for entry in tree.split(b"\0")[:-1]:
        metadata, path = entry.split(b"\t", 1)
        _, kind, _, size = metadata.split()
        if kind == b"blob" and int(size) > 10 * 1024 * 1024 and os.path.isfile(path):
            sys.stdout.buffer.write(b"ERROR: tracked file exceeds 10 MiB: %s (%s bytes)\n" % (path, size))
            failed = True
    sys.exit(failed)
