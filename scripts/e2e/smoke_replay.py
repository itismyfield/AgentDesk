#!/usr/bin/env python3
"""Replay read-only deploy-log snapshots; missing live evidence stays unknown."""
import argparse
import collections
import datetime as dt
import hashlib
import json
import re
from pathlib import Path

KST = dt.timezone(dt.timedelta(hours=9))
STAMP = re.compile(r'post-deploy-smoke(?:-turns)?-(\d{8}T\d{6}Z-\d+)')
RESULT = re.compile(r'relay (E-(?:50|51|65)) cell=(\S+) result=(\S+)')
SKIP_REASON_DISCORD_ID = re.compile(
    r'(?P<prefix>'
    r'\bpending_queue:[^;\r\n)]*?[/\\](?=[0-9]+\.json(?=[:;,\s)]|$))'
    r'|\bmailbox [^:\s]+:'
    r'|(?P<callback>\bpending_discord_callback_msg_id=)'
    r')(?P<id>[0-9]+)\b'
)

OPERATOR_HOME = re.compile(
    r'(?:(file://)/?|(?<![\w./-]))(?:/mnt/[a-z]/Users/|/(?:Users|home)/|[A-Z]:[\\/]+Users[\\/]+)'
    r'[^/\\"\'<>\r\n]+?(?=[/\\"\'<>\r\n]|$)',
    re.I,
)
BOT_HASH_DIR = re.compile(r'(?<![\w.-])discord_[0-9a-f]{16}(?![\w.-])', re.I)


def replay_redactor(hosts):
    host_aliases = {host: f'replay-node-{i}' for i, host in enumerate(sorted(hosts), 1)}
    names = '|'.join(re.escape(host) for host in sorted(hosts, key=lambda host: (-len(host), host)))
    host_pattern = re.compile(r'(?<![A-Za-z0-9_])(?:' + names + r')(?![A-Za-z0-9_])')
    bot_aliases = {}

    def redact_text(value):
        value = host_pattern.sub(lambda match: host_aliases[match[0]], value)
        value = OPERATOR_HOME.sub(lambda match: (match[1] or '') + '$HOME', value)
        return BOT_HASH_DIR.sub(
            lambda match: bot_aliases.setdefault(match[0].lower(), f'discord-bot-{len(bot_aliases) + 1}'),
            value,
        )

    return redact_text


def redact_replay(value, redact_text):
    if isinstance(value, dict):
        redacted = {}
        for key, item in value.items():
            if key == 'counts':
                counts = {}
                for count_key, total in item.items():
                    host, sep, rest = count_key.partition('/')
                    counts[redact_text(host) + sep + rest] = total
                item = counts
            elif isinstance(item, str) and (
                key in ('deploy_host', 'actual_runtime_host', 'host', 'path', 'evidence_path', 'report_path', 'skip_reason')
                or key == 'reported_path' and ('/' in item or '\\' in item)
            ):
                item = redact_text(item)
            elif isinstance(item, (dict, list)):
                item = redact_replay(item, redact_text)
            redacted[key] = item
        return redacted
    if isinstance(value, list):
        return [redact_replay(item, redact_text) for item in value]
    return value


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def parse(text, host, source, sha, cutoff):
    runs = set(STAMP.findall(text))
    if len(runs) > 1:
        raise ValueError(f'ambiguous smoke run: {source}')
    if not runs:
        return []
    run = runs.pop()
    if run[:16] < cutoff:
        return []
    stamp = dt.datetime.strptime(run[:16], '%Y%m%dT%H%M%SZ').replace(tzinfo=dt.timezone.utc)
    head = re.search(r'Deploy target pinned: ([a-f0-9]{40})', text)
    short_head = re.search(r'Build source:.*? head=([a-f0-9]+)', text)
    summaries = re.findall(r'turn scenarios: E-50=(\S+) E-51=(\S+)(?: E-65=(\S+))?', text)
    found = {}
    for number, line in enumerate(text.splitlines(), 1):
        match = RESULT.search(line)
        if match:
            scenario, cell, result = match.groups()
            if scenario in found:
                raise ValueError(f'duplicate result in {source}: {scenario}')
            found[scenario] = (cell, result.upper(), line, number)
    rows = []
    for index, scenario in enumerate(('E-50', 'E-51', 'E-65')):
        if scenario == 'E-65' and scenario not in found and not (summaries and summaries[-1][index]):
            continue
        cell, result, line, number = found.get(scenario, (None, summaries[-1][index].upper() if summaries else 'UNKNOWN', '', next((i for i, x in enumerate(text.splitlines(), 1) if 'turn scenarios:' in x), None)))
        if not found and not summaries:
            continue
        witness = 'unknown'
        if result == 'FAIL':
            for needle, name in [('HTTP 503', 'external_http_503'), ('cell-reset', 'cell_reset_http_409'), ('warm follow-up readiness', 'composer_readiness_counter'), ('dcserver log excerpt unavailable', 'observer_log_excerpt_unavailable'), ('timeout waiting', 'discord_response_timeout')]:
                if needle in line:
                    witness = name
                    break
        skip = next((x.split('=skipped:', 1)[-1].strip() for x in text.splitlines() if '=skipped:' in x and (f'relay {scenario}=' in x or re.search(r'relay E-50/E-51(?:/E-65)?=', x))), None)
        steps = re.findall(r'(\w+) ([0-9.]+)s', line.split('steps:', 1)[-1]) if 'steps:' in line else []
        markers = re.search(r'deliveries T1=(\S+) T2=(\S+) AFTER_CLEAR=(\S+)', line)
        path = re.search(r' path=(\S+)', line)
        rows.append(dict(
            run_id=run,
            scenario=scenario,
            deploy_host=host,
            smoke_started_kst=stamp.astimezone(KST).isoformat(),
            head=head.group(1) if head else None,
            head_short=short_head.group(1) if short_head else None,
            head_basis='deploy_target_pinned' if head else ('build_source_short' if short_head else 'unknown'),
            result=result,
            attempted=result in ('PASS', 'FAIL'),
            executed=False if result == 'SKIPPED' or witness == 'cell_reset_http_409' else None,
            cell=cell,
            reported_path=path.group(1) if path else None,
            actual_runtime_host=None,
            first_failing_step='cell-reset' if witness == 'cell_reset_http_409' else ('judge/log_counter' if witness == 'composer_readiness_counter' else (steps[-1][0] if result == 'FAIL' and steps else None)),
            failure_witness=witness if result == 'FAIL' else None,
            classification=('외부 503' if witness == 'external_http_503' else '불명') if result == 'FAIL' else None,
            classification_confidence='direct_http_status' if witness == 'external_http_503' else ('unknown' if result == 'FAIL' else None),
            skip_reason=skip if result == 'SKIPPED' else None,
            marker_counts=dict(zip(('T1', 'T2', 'AFTER_CLEAR'), markers.groups())) if markers else None,
            step_sum_s=round(sum(float(x[1]) for x in steps), 3) if steps else None,
            elapsed_s=None,
            acknowledged_posts=None,
            native_turns=None,
            usage=None,
            report_status=None,
            report_path=None,
            scenario_started_local=None,
            scenario_completed_local=None,
            host_metrics_during_scenario=None,
            log_rotation=None,
            evidence_path=str(source),
            evidence_line=number,
            evidence_sha256=sha,
        ))
    return rows


def augment(row, reports, root):
    cell = row['cell']
    if not cell:
        return
    report = root/'reports'/row['deploy_host']/f"post-deploy-smoke-turns-{row['run_id']}--report.{cell}.json"
    if report not in reports:
        return
    data = json.loads(report.read_text())
    if data.get('schema_version') != 2:
        raise ValueError(f'unsupported report schema: {report}')
    matches = [s for s in data.get('scenarios', []) if s.get('id') == row['scenario']]
    if len(matches) != 1:
        raise ValueError(f'report scenario identity mismatch: {report}')
    scenario = matches[0]
    if data.get('run_id') != f"{row['run_id']}-{row['scenario']}-{cell}" or data.get('cell') != cell:
        raise ValueError(f'report run/cell identity mismatch: {report}')
    row.update(executed=scenario.get('executed'), report_status=scenario.get('status'), report_path=str(report), report_sha256=digest(report), scenario_started_local=scenario.get('started_at'), scenario_completed_local=scenario.get('completed_at'), acknowledged_posts=sum(s.get('send_state') == 'acknowledged' for s in scenario.get('prompt_sends', [])) if 'prompt_sends' in scenario else None)
    if row['scenario_started_local'] and row['scenario_completed_local']:
        row['elapsed_s'] = (dt.datetime.fromisoformat(row['scenario_completed_local'])-dt.datetime.fromisoformat(row['scenario_started_local'])).total_seconds()
        if row['elapsed_s'] < 0:
            raise ValueError(f'negative report elapsed: {report}')


def count(rows):
    return dict(sorted(collections.Counter(f"{r['deploy_host']}/{r['scenario']}/{r['result']}" for r in rows).items()))


def redact_skip_reasons(rows):
    """Assign separate channel and message aliases in sorted report order."""
    aliases = {'channel': {}, 'message': {}}

    def replace(match):
        kind = 'message' if match['callback'] else 'channel'
        ids = aliases[kind]
        alias = ids.setdefault(match['id'], f'{kind}-{len(ids) + 1}')
        return match['prefix'] + alias

    for row in rows:
        if row['skip_reason'] is not None:
            row['skip_reason'] = SKIP_REASON_DISCORD_ID.sub(replace, row['skip_reason'])


def snapshot_input(root, value):
    path = (root / value).resolve(strict=True)
    if not path.is_relative_to(root) or not path.is_file():
        raise ValueError("snapshot input is outside its root or is not a regular file")
    return path


def build(root, manifest):
    root = root.resolve(strict=True)
    spec = json.loads(manifest.read_text())
    cutoff = spec['cutoff_utc']
    cutoff_time = dt.datetime.strptime(cutoff, '%Y%m%dT%H%M%SZ').replace(tzinfo=dt.timezone.utc)
    if cutoff_time.strftime('%Y%m%dT%H%M%SZ') != cutoff:
        raise ValueError('cutoff must be YYYYMMDDTHHMMSSZ')
    rows, inventories, no_smoke = [], [], []
    reports = set()
    report_witness = None
    if spec.get('report_inventory'):
        report_inventory = snapshot_input(root, spec['report_inventory'])
        report_witness = dict(path=str(report_inventory), sha256=digest(report_inventory))
        for item in json.loads(report_inventory.read_text()):
            path = snapshot_input(root, item['copy'])
            if path in reports or digest(path) != item['sha256']:
                raise ValueError(f"duplicate or changed report snapshot: {path}")
            reports.add(path)
    hosts = set()
    for host_spec in spec['hosts']:
        host = host_spec['id']
        if not re.fullmatch(r'[A-Za-z0-9][A-Za-z0-9._-]{0,99}', host) or host in hosts:
            raise ValueError("invalid or duplicate snapshot host")
        hosts.add(host)
        inventory = snapshot_input(root, host_spec['inventory'])
        data = json.loads(inventory.read_text())
        inventories.append(dict(host=host, path=str(inventory), sha256=digest(inventory), snapshot_at=data['snapshot_at'], files=len(data['files']), bytes=sum(item['bytes'] for item in data['files'])))
        sources = set()
        for item in data['files']:
            source = snapshot_input(root, item['copy'])
            if source in sources or digest(source) != item['sha256']:
                raise ValueError(f'duplicate or changed source snapshot: {source}')
            sources.add(source)
            snapshot = source.read_text(errors='replace')
            rows.extend(parse(snapshot, host, source, item['sha256'], cutoff))
            if not STAMP.search(snapshot) and item['mtime'] >= cutoff_time.timestamp():
                no_smoke.append(dict(host=host, path=str(source), mtime_basis_only=True))
    if not hosts:
        raise ValueError("manifest contains no hosts")
    rows.sort(key=lambda row: (row['smoke_started_kst'], row['deploy_host'], row['scenario']))
    keys = [(row['deploy_host'], row['run_id'], row['scenario']) for row in rows]
    if len(set(keys)) != len(keys):
        raise ValueError('duplicate host/run/scenario; refusing silent deduplication')
    for row in rows:
        augment(row, reports, root)
    redact_skip_reasons(rows)
    data = dict(schema_version=1, cutoff_kst=cutoff_time.astimezone(KST).isoformat(), inventory=inventories, report_inventory=report_witness, time_basis='smoke_run_start_stamp_utc_rendered_kst', counts=count(rows), no_smoke_timestamp_recent_mtime=no_smoke, records=rows)
    return redact_replay(data, replay_redactor(hosts))


def render(data):
    lines = ['# 배포 스모크 replay', '', f"시작 경계(KST): {data['cutoff_kst']}. 스킵과 불명은 실행 분모에 포함되지 않는다.", '', '| 호스트/시나리오/결과 | 건수 |', '| --- | ---: |']
    lines.extend(f'| {key} | {value} |' for key, value in data['counts'].items())
    lines += ['', '| 묶음 시작 KST | 호스트 | 시나리오 | 결과 | 원문 로그:행 |', '| --- | --- | --- | --- | --- |']
    for row in data['records']:
        lines.append(f"| {row['smoke_started_kst']} | {row['deploy_host']} | {row['scenario']} | {row['result']} | {Path(row['evidence_path']).name}:{row['evidence_line']} |")
    return '\n'.join(lines) + '\n'


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--snapshot', type=Path, required=True)
    parser.add_argument('--manifest', type=Path, required=True)
    parser.add_argument('--json', type=Path, required=True)
    parser.add_argument('--markdown', type=Path, required=True)
    args=parser.parse_args()
    data=build(args.snapshot, args.manifest)
    args.json.write_text(json.dumps(data, ensure_ascii=False, indent=2)+'\n')
    args.markdown.write_text(render(data))
    print(json.dumps(dict(records=len(data['records']), counts=data['counts']), ensure_ascii=False))


if __name__ == '__main__':
    main()
