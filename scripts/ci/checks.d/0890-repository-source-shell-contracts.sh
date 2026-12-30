if run_check contracts "Repository source shell contracts"; then
# serial-group: generated-docs
bash tests/test_prompt_api_routes.sh
"$PYTHON" - "${TEST_LANE_BASELINE_REF:-HEAD^1}" <<'PY'
import io
import posixpath
import re
import subprocess
import sys
import tarfile
from pathlib import PurePosixPath
from urllib.parse import unquote


def git(*args):
    return subprocess.check_output(["git", *args])


deleted = git("diff", "--no-renames", "--diff-filter=D", "--name-only", "-z",
              sys.argv[1], "HEAD", "--").decode().split("\0")[:-1]
if not deleted:
    sys.exit(0)

present = set(git("ls-tree", "-rtz", "--name-only", "HEAD").decode().split("\0"))
removed = set(deleted)
for name in deleted:
    removed.update(str(parent) for parent in PurePosixPath(name).parents if parent.name)
removed -= present

link = re.compile(r'(?:\[[^]]*\]\(|^\s*\[[^]]+\]:)\s*(?:<([^>]+)>|([^\s)]+))')
path = re.compile(r'`([^`]+)`|(?<![\w./~$@%*-])(?:[\w.-]+/)+[\w.-]*(?![\w/*{])')
example = re.compile(r'(?i)\b(?:for example|e\.g\.|examples?\s*:|example path|예시?\s*:|예시 경로|예를 들어)')
past = re.compile(r'(?i)\s*\((?:removed|deleted|삭제됨)\b')


def references(doc, lines):
    directory = posixpath.dirname(doc)
    fence = None
    skipped_level = None
    for number, line in enumerate(lines, 1):
        if fence:
            if fence.fullmatch(line.strip()):
                fence = None
            continue
        if match := re.match(r"^ {0,3}(`{3,}|~{3,})", line):
            fence = re.compile(match[1] + match[1][0] + "*")
            continue
        if heading := re.match(r"^(#+)\s+(.+)", line):
            if skipped_level and len(heading[1]) <= skipped_level:
                skipped_level = None
            if re.match(r"(?i)(change\s*log|변경\s*(기록|이력))\b", heading[2]):
                skipped_level = skipped_level or len(heading[1])
        if skipped_level:
            continue
        for match in link.finditer(line):
            target = unquote(re.split(r"[?#]", match[1] or match[2])[0])
            if target and not re.match(r"^(?:[a-zA-Z][\w+.-]*:|//)", target):
                yield number, posixpath.normpath(posixpath.join(directory, target)).lstrip("/")
        prose = example.split(link.sub("", line), maxsplit=1)[0]
        for match in path.finditer(prose):
            if past.match(prose, match.end()):
                continue
            raw = re.split(r"[:#]", match[1] or match[0])[0]
            target = raw.rstrip("./")
            local = posixpath.normpath(posixpath.join(directory, target))
            if "/" not in raw or raw.startswith(("./", "../")) or local in present or local in removed:
                yield number, local
            else:
                yield number, target


failed = False
if any(name.endswith(".md") for name in present):
    with tarfile.open(fileobj=io.BytesIO(git("archive", "HEAD", "--", "*.md"))) as docs:
        for doc in docs:
            if not doc.isfile() or re.search(r"(?i)(^|/)changelog[.-]", doc.name):
                continue
            lines = docs.extractfile(doc).read().decode().splitlines()
            for number, target in sorted(set(references(doc.name, lines))):
                if target in removed:
                    print(f"{doc.name}:{number}: references removed path {target}", file=sys.stderr)
                    failed = True
sys.exit(failed)
PY
fi
