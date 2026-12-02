import concurrent.futures
import csv
import json
import os
from pathlib import Path
import re
import signal
import subprocess
import sys
import tempfile
import time

SCOPE = 'services::discord::router::'
SUMMARY = re.compile(r'test result: (ok|FAILED)\. (\d+) passed; (\d+) failed; (\d+) ignored;')
STAGE, BUILD_LOG, MANIFEST = sys.argv[1:]
LIMIT = 90
JOBS = 4

def binary_path():
    direct = Path(BUILD_LOG)
    if direct.is_file() and os.access(direct, os.X_OK):
        return direct.resolve()
    found = set()
    for line in Path(BUILD_LOG).read_text().splitlines():
        try:
            entry = json.loads(line)
        except json.JSONDecodeError:
            continue
        target = entry.get('target', {})
        if (entry.get('reason') == 'compiler-artifact' and target.get('name') == 'agentdesk'
                and 'lib' in target['kind'] and entry.get('profile', {}).get('test')
                and entry.get('executable')):
            found.add(Path(entry['executable']).resolve())
    assert len(found) == 1, found
    return found.pop()

def execute(exe, args, mutant=0, coverage=False, timeout=LIMIT):
    with tempfile.TemporaryDirectory(prefix='rfx-', dir='/tmp') as dirname:
        scratch = Path(dirname)
        for part in ('h', 't', 'r'):
            (scratch / part).mkdir()
        hits = scratch / 'hits'
        env = {
            'HOME': str(scratch / 'h'),
            'TMPDIR': str(scratch / 't'),
            'AGENTDESK_ROOT_DIR': str(scratch / 'r'),
            'AGENTDESK_TEST_RUNTIME': '1',
            'CARGO_MANIFEST_DIR': str(Path.cwd()),
            'PATH': os.environ['PATH'],
            'LANG': 'C.UTF-8',
            'RUST_MIN_STACK': str(64 * 1024 * 1024),
            'HTTP_PROXY': 'http://127.0.0.1:9',
            'HTTPS_PROXY': 'http://127.0.0.1:9',
            'ALL_PROXY': 'http://127.0.0.1:9',
            'NO_PROXY': 'localhost,127.0.0.1,::1',
            'POSTGRES_TEST_DATABASE_URL_BASE': os.environ['POSTGRES_TEST_DATABASE_URL_BASE'],
            'AGENTDESK_REQUIRE_PG': '1',
        }
        if mutant:
            env['MUT_ID'] = str(mutant)
        if coverage:
            env['ROUTER_SAMPLE_HITS'] = str(hits)
        proc = subprocess.Popen(
            [str(exe), *args], env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
            start_new_session=True,
        )
        timeout_hit = False
        try:
            raw, _ = proc.communicate(timeout=timeout)
        except subprocess.TimeoutExpired:
            timeout_hit = True
            os.killpg(proc.pid, signal.SIGKILL)
            raw, _ = proc.communicate()
        seen = {int(line) for line in hits.read_text().splitlines()} if hits.exists() else set()
        return proc.returncode, raw.decode(errors='replace'), timeout_hit, seen

def exact(exe, name, mutant=0, coverage=False, limit=LIMIT):
    rc, output, timed_out, seen = execute(
        exe, [name, '--exact', '--test-threads=1', '--format=terse'], mutant, coverage, limit
    )
    summaries = list(SUMMARY.finditer(output))
    result = summaries[-1] if summaries else None
    if timed_out:
        status = 'timeout'
    elif rc == 0 and result and result.groups() == ('ok', '1', '0', '0'):
        status = 'green'
    elif rc == 101 and result and result.groups() == ('FAILED', '0', '1', '0') and name in output:
        status = 'caught'
    else:
        status = 'runner_error'
    return name, status, seen, output

def list_tests(exe, ignored=False):
    args = [SCOPE, '--list', '--format=terse']
    if ignored:
        args.append('--ignored')
    rc, output, timed_out, _ = execute(exe, args, timeout=30)
    assert rc == 0 and not timed_out, output
    return {line.removesuffix(': test') for line in output.splitlines()
            if line.startswith(SCOPE) and line.endswith(': test')}

def inspect_coverage(exe, names):
    coverage = {}
    with concurrent.futures.ThreadPoolExecutor(max_workers=JOBS) as pool:
        jobs = [pool.submit(exact, exe, name, coverage=True) for name in names]
        for number, job in enumerate(concurrent.futures.as_completed(jobs), 1):
            name, status, seen, output = job.result()
            if status != 'green':
                print('BASELINE_FAILURE\t' + json.dumps([STAGE, name, status, output[-8000:]]), flush=True)
            coverage[name] = seen, status
            if number % 100 == 0:
                print(f'PROGRESS\t{STAGE}\tgreen-and-reach\t{number}/{len(names)}', flush=True)
    for name in sorted(coverage):
        if coverage[name][1] == 'green':
            continue
        _, status, seen, output = exact(exe, name, coverage=True, limit=180)
        print('BASELINE_RETRY\t' + json.dumps([STAGE, name, status, output[-4000:]]), flush=True)
        coverage[name] = seen, status
    bad = [name for name, (_, status) in sorted(coverage.items()) if status != 'green']
    if bad:
        raise SystemExit(f'{STAGE} no-mutation errors ({len(bad)}): {bad}')
    for name, (seen, _) in sorted(coverage.items()):
        if seen:
            print(f'REACH\t{STAGE}\t{name}\t' + ','.join(map(str, sorted(seen))))
    return {name: seen for name, (seen, _) in coverage.items()}

def measure(exe, row, candidates):
    mutant = int(row['id'])
    if row['status'] != 'selected':
        return row['status'], 0, row['reason'], ''
    timed_out = []
    infra = []
    start = time.monotonic()
    for name in candidates:
        _, status, _, output = exact(exe, name, mutant=mutant)
        if status == 'caught':
            return 'caught', len(candidates), name, f'{time.monotonic() - start:.2f}'
        if status == 'timeout':
            timed_out.append(name)
            print('TIMEOUT\t' + json.dumps([STAGE, mutant, name]), flush=True)
        if status == 'runner_error':
            infra.append(name)
            print('RUNNER_FAILURE\t' + json.dumps([STAGE, mutant, name, output[-3000:]]), flush=True)
    status = 'runner_error' if infra else 'timeout' if timed_out else 'missed'
    return status, len(candidates), ';'.join(infra + timed_out), f'{time.monotonic() - start:.2f}'

def main():
    assert re.fullmatch(r'postgres://postgres@127\.0\.0\.1:[1-9][0-9]{0,4}',
                        os.environ.get('POSTGRES_TEST_DATABASE_URL_BASE', ''))
    assert os.environ.get('AGENTDESK_REQUIRE_PG') == '1'
    exe = binary_path()
    names = list_tests(exe)
    ignored = list_tests(exe, ignored=True)
    assert names and ignored <= names
    plan = set(Path(__file__).with_name(f'{STAGE}-edited-files-tests.txt').read_text().splitlines())
    assert plan <= names, sorted(plan - names)
    names &= plan
    ignored &= plan
    for name in sorted(ignored):
        print(f'IGNORED\t{STAGE}\t{name}')
    names = sorted(names - ignored)
    print(f'INVENTORY\t{STAGE}\t{len(names)}\t{len(ignored)}', flush=True)
    coverage = inspect_coverage(exe, names)
    print(f'GREEN\t{STAGE}\t{len(names)}', flush=True)
    with Path(MANIFEST).open() as handle:
        rows = list(csv.DictReader(handle, delimiter='\t', quoting=csv.QUOTE_NONE))
    with concurrent.futures.ThreadPoolExecutor(max_workers=JOBS) as pool:
        jobs = {
            pool.submit(measure, exe, row, [name for name in names if int(row['id']) in coverage[name]]): row
            for row in rows
        }
        for job in concurrent.futures.as_completed(jobs):
            row = jobs[job]
            status, count, details, seconds = job.result()
            print('RESULT', STAGE, row['id'], status, count, details, seconds, sep='\t', flush=True)

if __name__ == '__main__':
    main()
