import ctypes
import os
from pathlib import Path
import signal
import sys

PR_SET_CHILD_SUBREAPER = 36
if ctypes.CDLL(None, use_errno=True).prctl(PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0):
    raise OSError(ctypes.get_errno(), "cannot supervise hc descendants")

children = Path("/proc/thread-self/children")
children.read_text()
os.posix_spawn(sys.argv[1], [sys.argv[1], "serve"], os.environ,
               file_actions=[(os.POSIX_SPAWN_OPEN, 0, os.devnull, os.O_RDONLY, 0)])
try:
    sys.stdin.buffer.read()
finally:
    while pids := children.read_text().split():
        for pid in pids:
            os.kill(int(pid), signal.SIGKILL)
        os.wait()
