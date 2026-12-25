"""Allowed-bot Discord turns for an admitted instance; no runtime lifecycle authority."""
import argparse
from contextlib import contextmanager, nullcontext, suppress
from datetime import datetime, timezone
import http.client
import importlib
import json
import math
import os
import re
import stat
from pathlib import Path
import sys
import time
import uuid

from . import discord_rest
from .turn_evidence import admission_witness, transcript_request
from .driver_admission import IdentityRefused, admit
from .files import InstanceError, safe_absolute, save_attempt_text, _open_parent
from .identity import request_json
from .manifest import child_environment, read_json
from .profile import PROFILE_NAME, snowflake

MAX_OBSERVE_SECONDS = 600


@contextmanager
def load_assertions(bots):
    module = importlib.import_module('scripts.e2e.tui_relay.assertions')
    previous = module.OUR_BOT_ID, module.PROVIDER_BOT_IDS
    module.OUR_BOT_ID = bots['driver']
    module.PROVIDER_BOT_IDS = {role:bots[role] for role in ('claude','codex')}
    try:yield module
    finally:module.OUR_BOT_ID, module.PROVIDER_BOT_IDS = previous


def reply_prompt(marker, instance_id):
    return (f'DISPATCH:{instance_id}\nDo not use any tools. '
            f'Reply directly in this chat with only this exact text: {marker}')


def observation_seconds(manifest, provider='claude', *, lifecycle=False):
    if lifecycle and provider in ('claude', 'codex'):
        return MAX_OBSERVE_SECONDS
    return 300 if provider in ('claude', 'codex') and f'{provider}_login' in manifest else 120


@contextmanager
def open_instance_log(root):
    parent, name = _open_parent(root, 'logs/dcserver.stdout.log', private=True)
    try:
        descriptor = os.open(name, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=parent)
        with os.fdopen(descriptor, 'rb') as source:
            metadata = os.fstat(source.fileno())
            if not stat.S_ISREG(metadata.st_mode) or metadata.st_uid != os.geteuid() or metadata.st_nlink != 1:
                raise InstanceError('instance diagnostic log must be an owned single regular file')
            yield source
    finally:
        os.close(parent)


def instance_log(manifest, *, tail=False, start=0):
    limit = 8*1024*1024
    with open_instance_log(Path(manifest['root'])) as source:
        size = os.fstat(source.fileno()).st_size
        if size - start <= limit:
            source.seek(start)
            return source.read(size - start)
        if not tail:
            raise InstanceError('instance diagnostic snapshot exceeds its bound')
        source.seek(size-limit-1)
        return source.read(limit+1).partition(b'\n')[2]


def preserve_instance_log(manifest, provider='claude'):
    if provider not in ('claude', 'codex') or f'{provider}_login' not in manifest:
        return None
    child_environment(manifest, {})
    root, limit = Path(manifest['root']), 8*1024*1024
    data = instance_log(manifest)
    content = re.sub(r'\x1b\[[0-?]*[ -/]*[@-~]', '', data.decode('utf-8', errors='replace'))
    content = re.sub(r'https?://[^\s\"<>]+|[\w.!#$%&*+/=?^`{|}~-]+@[\w.-]+[.][A-Za-z]{2,}', '<redacted>', content)
    content = re.sub(r'(?<![A-Za-z0-9_-])(?:mfa[.][A-Za-z0-9_-]{80,100}|[A-Za-z0-9_-]{23,28}[.][A-Za-z0-9_-]{6}[.][A-Za-z0-9_-]{27,45}|[A-Za-z0-9_-]{40,})(?![A-Za-z0-9_-])', '<redacted>', content)
    content = re.sub(r"(?im)((?:token|password|authorization|api[_-]?key|(?:client[_-]?)?secret|(?:set[-_])?cookie|private[_-]?key)[\"']?\s*[=:]\s*)[^\r\n]+", r'\1<redacted>', content)
    content = re.sub(r"(?im)^.*\b(?:account|organization|subscription)\w*[\"']?\s*[:=].*$", '<redacted>', content)
    relative = f'outputs/{provider}-instance-startup-{uuid.uuid4().hex}.log'
    save_attempt_text(root, relative, content)
    return {'status': 'SAVED', 'path': relative, 'source_bytes': len(data), 'limit_bytes': limit, 'redacted': True}


def intake_evidence(manifest, inputs):
    facts = []
    records = (r'^(?:[0-9]{4}-[^ \n]+[ \t]+)?[ \t]*INFO[ \t]+(?:\w+\{[^\n{}]*\}:[ \t]*)*'
               r'(?:\w+::)+(?:intake_stage: (intake_stage)|intake_dispatch::notice: (intake_notice_posted))\s+(.*)$')
    text = re.sub(r'\x1b\[[0-?]*[ -/]*[@-~]', '', instance_log(manifest, tail=True).decode(errors='replace'))
    for line in text.splitlines():
        header = re.match(records, line)
        if not header:
            continue
        fields = dict(re.findall(r'(?:^|\s)(\w+)="?([A-Za-z0-9_]+)"?(?=\s|$)', header[3].split(' placement=', 1)[0]))
        message = fields.get('input_id') if header[2] else fields.get('msg_id')
        pair = (fields.get('channel_id'), message)
        if pair not in inputs and not (header[1] and 'channel_id' not in fields and any(msg == message for _, msg in inputs)):
            continue
        if header[1] and fields.get('stage') != 'route':
            continue
        keys = ('channel_id', 'input_id', 'provider', 'notice_id', 'notice_kind', 'reason', 'reason_class') if header[2] else (
            'channel_id', 'msg_id', 'stage', 'result', 'reason')
        facts.append({k: fields[k] for k in keys if k in fields and len(fields[k]) <= 48})
    return facts


def observe_messages(client, manifest, provider, target, message):
    rows = client.messages(target, message)
    posted = {row.get('id') for row in rows if row.get('channel_id') == target
              and isinstance(row.get('author'), dict) and row['author'].get('bot') is True
              and row['author'].get('id') == manifest['profile']['bots'][provider]
              and isinstance(row.get('content'), str) and row['content'].startswith('⛔')}
    if not posted:
        return rows, None
    facts = intake_evidence(manifest, {(target, message)})
    for row in facts:
        if (row.get('provider') == provider and row.get('notice_id') in posted
                and row.get('reason_class') == 'permanent' and row.get('notice_kind') == 'blocked'):
            return rows, {'status':'UNEVALUABLE(intake_blocked)', 'blocked_reason':row.get('reason', 'permanent_intake_refusal'), 'notice_id':row['notice_id']}
    return rows, None


def log_end(manifest):
    with suppress(OSError, InstanceError), open_instance_log(Path(manifest['root'])) as log:
        return log.seek(0, os.SEEK_END)
    return 0


def turn_refusal(manifest, target, offset):
    if offset is not None:
        with suppress(OSError, InstanceError), open_instance_log(Path(manifest['root'])) as log:
            if os.fstat(log.fileno()).st_size < offset:
                offset = 0
            log.seek(offset)
            data = log.read(8*1024*1024)
            end = data.rfind(b'\n') + 1
            text = re.sub(r'\x1b\[[0-?]*[ -/]*[@-~]', '', data[:end].decode(errors='replace'))
            match = re.search(r'(?m)^(?:[0-9]{4}-\S+[ \t]+)?[ \t]*WARN[ \t]+(?:\w+\{[^\n{}]*\}:[ \t]*)*'
                              r'(?:\w+::)+\w+: herdr turn refused: (host_unconfigured|hosted_herdr_unconfigured|'
                              r'provider_unsupported|endpoint_not_local|executor_not_wired)(?:\(.*?\))? channel_id='
                              + re.escape(target) + r'(?=\s|$)', text)
            return offset + end, match[1] if match else None
    return offset, None


def poll_message_evidence(client, manifest, provider, target, message, deadline, diagnostics, read_evidence, offset):
    observed = False
    while time.monotonic() < deadline:
        try:
            offset, reason = turn_refusal(manifest, target, offset)
            if reason:
                yield None, {'status':f'UNEVALUABLE({reason})', 'observation_error':reason, 'blocked_reason':reason}
                return
            rows, refusal = observe_messages(client, manifest, provider, target, message)
            evidence = None if refusal else read_evidence(rows)
        except (OSError, ValueError, TypeError, AttributeError, RecursionError, http.client.HTTPException) as error:
            if observed and 'observation_error' not in diagnostics and time.monotonic() >= deadline:
                break
            diagnostics['read_errors'] = diagnostics.get('read_errors', 0) + 1
            diagnostics['observation_error'] = repr(error)
        else:
            observed = True
            diagnostics.pop('observation_error', None)
            yield evidence, refusal
        time.sleep(min(1.0, max(0, deadline - time.monotonic())))


def save_attempt(manifest, provider, summary):
    root = Path(manifest['root'])
    prefix = f'outputs/{provider}-driver-{uuid.uuid4().hex}'
    if f'{provider}_login' in manifest:
        try:
            summary['log_capture'] = preserve_instance_log(manifest, provider)
        except (InstanceError, OSError, ValueError, TypeError) as error:
            summary['log_capture'] = {'status':'REFUSED', 'observation_error':type(error).__name__}
    try:
        observations = summary.get('observations', {'input':summary}).values()
        inputs = set()
        for row in observations:
            target = row.get('thread_id') or row.get('channel_id')
            steps = row.get('lifecycle_steps', {}).values()
            messages = (step['in'] for step in steps) if steps else (row.get('message_id'),)
            inputs.update((target, message) for message in messages if message)
        facts = intake_evidence(manifest, inputs) if inputs else []
        save_attempt_text(root, prefix + '.jsonl', ''.join(json.dumps(row, sort_keys=True)+'\n' for row in facts))
        summary['attempt_log'] = prefix + '.jsonl'
    except (InstanceError, OSError, ValueError, TypeError) as error:
        summary['attempt_log_error'] = type(error).__name__
    try:
        def safe(value):
            if isinstance(value, dict):
                return {k: '<redacted>' if k == 'observation_error' else safe(v) for k, v in value.items()}
            return value
        path = prefix + '.json'
        save_attempt_text(root, path, json.dumps(safe({**summary, 'attempt_file':path}), sort_keys=True, ensure_ascii=False)+'\n')
        summary['attempt_file'] = path
    except (InstanceError, OSError, ValueError, TypeError) as error:
        summary['attempt_file_error'] = type(error).__name__


def active_request(witness, marker):
    return transcript_request(Path(witness['output_path']), witness['provider'], marker) == (witness['session_id'], True)


def inject_wake(manifest, provider, thread, marker, deadline):
    body = json.dumps(dict(channel_id=thread, provider=provider, source='wake-watch',
                           origin_id=marker, prompt='Reply with exactly '+marker))
    conn = http.client.HTTPConnection('127.0.0.1', manifest['api']['port'], timeout=max(0, deadline-time.monotonic()))
    try:
        conn.request('POST', f'/api/agents/{provider}/turn/start', body, {'Content-Type':'application/json'})
        reply = conn.getresponse()
        if reply.status != 200:
            raise InstanceError('wake-watch refused')
        result = json.loads(reply.read(8192))
        match = re.fullmatch(r'discord:(\d+):(\d+)', result.get('turn_id', ''))
        if not result.get('ok') or not match or match[1] != str(thread):
            raise InstanceError('unverified wake-watch target')
        return match[2]
    finally:
        conn.close()


def handoffs(manifest, thread, ids, start, *, direct=False):
    log = re.sub(r'\x1b\[[0-?]*[ -/]*[@-~]', '', instance_log(manifest, start=start).decode(errors='replace'))
    observed = {}
    for line in log.splitlines():
        if not re.search(rf'\bchannel_id={thread}\b', line):
            continue
        if direct and 'owner front held' in line:
            raise InstanceError('owner held input')
        if 'owner front handoff' not in line:
            continue
        fields = dict(re.findall(r'(\w+)=(\w+)', line))
        if (mid := fields.get('message_id')) in ids and (direct or fields.get('delivered') == 'true'):
            if direct and (mid in observed or fields.get('held') != 'false' or fields.get('delivered') != 'true'):
                raise InstanceError('owner did not deliver directly')
            observed[mid] = int(fields['at_ms'])
    return observed


def herdr_launch_log(root, log, offset, start, provider, channel, session_key):
    log.seek(offset)
    data = log.read(8*1024*1024 + 1)
    if len(data) > 8*1024*1024:
        raise InstanceError('instance launch log exceeds its bound')
    text = re.sub(r'\x1b\[[0-?]*[ -/]*[@-~]', '', data.decode(errors='replace'))
    pattern = (r'(?m)^(?:[0-9]{4}-[^ \n]+[ \t]+)?[ \t]*INFO[ \t]+(?:\w+\{[^\n{}]*\}:[ \t]*)*'
               r'(?:[\w]+::)+herdr::launch_host: (herdr launch evidence pane=[\w.:%-]+ probed=Ok\(ExpectedExecution '
               r'\{ binding_provider: "' + re.escape(provider) + r'", binding_nonce: "([0-9a-f]{32})")')
    matches = {}
    for match in re.finditer(pattern, text):
        nonce = match[2]
        try:
            context = read_json(root / 'runtime/binding_contexts' / provider / (nonce + '.json'))
            created = datetime.fromisoformat(context['created_at'].replace('Z', '+00:00'))
            if (context.get('schema') == 1 and context.get('host') == root.name and start <= created <= datetime.now(timezone.utc)
                    and context.get('execution_nonce') == nonce and context.get('provider') == provider
                    and context.get('owner_runtime_root') == str(root) and context.get('channel_id') == int(channel)
                    and session_key.rpartition(':')[1:] == (':', context.get('tmux_session'))):
                matches[nonce] = re.sub(r'pane=[^ ]+', 'pane=<redacted>', match[1]) + ', … })'
        except (InstanceError, KeyError, TypeError, ValueError, AttributeError):
            continue
    return next(iter(matches.values())) if len(matches) == 1 else None


def api_turn_witness(manifest, provider, target, message, marker, deadline):
    url = manifest['api']['self_url']
    if url != f"http://127.0.0.1:{manifest['api']['port']}":
        return None
    page = request_json(url + f'/api/agents/{provider}/transcripts?limit=10', deadline, max_body_bytes=2*1024*1024)
    rows = page.get('transcripts')
    if page.get('agent_id') != provider or type(rows) is not list or len(rows) > 10:
        return None
    turn_id = f'discord:{target}:{message}'
    exact = [row for row in rows if type(row) is dict and row.get('turn_id') == turn_id]
    if len(exact) != 1:
        return None
    row = exact[0]
    if (type(row.get('session_key')) is str and row['session_key'] and row.get('channel_id') == target and row.get('provider') == provider
            and all(type(row.get(field)) is str and marker in row[field] for field in ('user_message', 'assistant_message'))):
        return {'turn_id': turn_id, 'session_key': row['session_key']}
    return None


def completion_check_mark(row):
    reactions = row.get('reactions')
    if not isinstance(reactions, list):
        return False
    checks = [reaction.get('count') for reaction in reactions
              if isinstance(reaction, dict) and isinstance(reaction.get('emoji'), dict)
              and reaction['emoji'].get('id', '') is None and reaction['emoji'].get('name') == '✅']
    return len(checks) == 1 and type(checks[0]) is int and checks[0] == 1


def response_ids(assertions, rows, bot, target, message, marker):
    return list(dict.fromkeys(
        response_id for row in rows
        if row.get('channel_id') == target and type(row.get('author')) is dict
        and row['author'].get('bot') is True and row['author'].get('id') == bot
        and marker in (assertions.author_relay_body(row, bot) or '')
        and int(response_id := snowflake(row.get('id'))) > int(message)))


def is_stop_success(text):
    holder = 'holder 노드가 중지 키를 보냈어요.'
    return isinstance(text, str) and text.strip() in (
        '중지하고 있어요...', '이미 중지 중이에요.', '중지할 활성 턴이 없어요.',
        holder, holder + ' 작업 종료 기록을 기다려요.')


def is_clear_success(text):
    return (isinstance(text, str) and text.strip().startswith(('세션을 초기화했어요.', '대화는 초기화했어요.'))
            and not any(marker in text for marker in ('못했어요', '실패', '거절', '정리가 남아 있어요', '⚠️')))


def command_replies(rows, target, message, bot):
    return [row for row in rows if row.get('channel_id') == target
            and (row.get('author') or {}).get('id') == bot and row['author'].get('bot') is True
            and isinstance(ref := row.get('message_reference'), dict) and ref.get('message_id') == message
            and ref.get('channel_id', target) == target and ref.get('type', 0) == 0
            and int(snowflake(row.get('id'))) > int(message)]


def finish_thread_lifecycle(summary, client, assertions, manifest, provider, target, deadline):
    steps = summary['lifecycle_steps']
    bot = manifest['profile']['bots'][provider]

    def read_step(rows):
        message = step['in']
        if verdict:
            replies = command_replies(rows, target, message, bot)
            if not replies:
                return None
            step['out'] = [row['id'] for row in replies]
            text = replies[0].get('content')
            step['text'] = text[:240] if isinstance(text, str) else ''
            return len(replies) == 1 and verdict(text)
        step['out'] = response_ids(assertions, rows, bot, target, message, marker)
        if not step['out']:
            return None
        if step['api_session_key'] is None:
            turn = api_turn_witness(manifest, provider, target, message, marker, deadline)
            if not turn:
                return None
            step['api_session_key'] = turn['session_key']
            if 'same_session' in step:
                step['same_session'] = turn['session_key'] == steps['first_turn']['api_session_key']
        if provider == 'codex':
            step['completion_mark'] = '✅' if completion_check_mark(client.message(target, message)) else None
            if not step['completion_mark']:
                return None
        return True

    for name, verdict in (('followup_turn', None), ('stop', is_stop_success), ('clear', is_clear_success),
                          ('post_clear_turn', None)):
        summary['status'] = f'FAIL({name})'
        step = steps[name] = {'ok': False, 'in': None, 'out': []}
        if verdict:
            step['text'] = ''
            prompt = '!' + name
        else:
            marker = 'ADK_INSTANCE_' + uuid.uuid4().hex
            prompt = reply_prompt(marker, manifest['instance_id'])
            step['api_session_key'] = None
            if name == 'followup_turn':
                step['same_session'] = None
        if time.monotonic() >= deadline:
            return summary
        summary['transmission_attempts'] += 1
        summary['transmissions'] = None
        offset = None if verdict else log_end(manifest)
        message = step['in'] = client.send_prompt(target, prompt)
        summary['transmissions'] = summary['transmission_attempts']
        for result, refusal in poll_message_evidence(
                client, manifest, provider, target, message, deadline, step, read_step, offset):
            if refusal:
                return {**summary, **refusal}
            if result is not None:
                step['ok'] = result and time.monotonic() < deadline
                break
        if 'observation_error' in step:
            summary['status'] = f'UNEVALUABLE({name})'
        if not step['ok']:
            return summary
    summary['status'] = 'OBSERVED'
    return summary


def run(base, instance_id, provider, timeout, *, input_target='thread', identity_request=None, rest_factory=None, busy_wake=False):
    refused = {'status':'UNEVALUABLE(identity)','transmissions':0,'input_target':input_target}
    if (provider not in ('claude','codex') or input_target not in ('thread', 'channel', 'both')
            or (busy_wake and input_target != 'thread')
            or type(timeout) not in (int,float)
            or not math.isfinite(timeout) or not 0<timeout<=600):
        return refused
    deadline = time.monotonic()+timeout
    try:
        admitted = admit(base,instance_id,deadline,request=identity_request)
    except IdentityRefused as error:
        print(f"instance identity admission refused: {error}", file=sys.stderr)
        return refused
    manifest = admitted.manifest
    if manifest["profile"]["name"] != PROFILE_NAME:
        return refused
    if provider == 'codex' and 'codex_login' not in manifest:
        return {**refused,'status':'UNEVALUABLE(codex_login)','provider':'codex'}
    summary = {'status':'UNEVALUABLE(observation)','input_source':'allowed_bot','human_input_coverage':False,
               'instance_id':instance_id,'input_target':input_target,'nonce':admitted.run['nonce'],'head':manifest['head'],
               'authors':manifest['profile']['bots'],'transmissions':0,'transmission_attempts':0}
    if provider == "codex":
        summary["provider"] = provider
    def observe(target):
        window = min(MAX_OBSERVE_SECONDS, observation_seconds(manifest, provider, lifecycle=target == 'thread' and not busy_wake))
        return observe_input(admitted, provider, min(deadline, time.monotonic()+window),
                             rest_factory or discord_rest.Client, target, busy_wake, identity_request)

    if input_target == 'both':
        channel = observe('channel')
        if 'blocked_reason' in channel:
            thread = {'status':channel['status'].replace('UNEVALUABLE', 'NOT_RUN'), 'transmissions':0, 'transmission_attempts':0}
        elif time.monotonic() < deadline:
            thread = observe('thread')
        else:
            thread = {
                'status':'UNEVALUABLE(timeout)', 'transmissions':0, 'transmission_attempts':0}
        primary = thread if channel['status'] == 'OBSERVED' else channel
        if 'observation_error' in primary:
            summary['observation_error'] = primary['observation_error']
        counts = channel['transmissions'], thread['transmissions']
        summary.update(observations={'channel':channel, 'thread':thread},
                       status=primary['status'],
                       transmissions=None if None in counts else sum(counts),
                       transmission_attempts=channel['transmission_attempts'] + thread['transmission_attempts'])
    else:
        summary.update(observe(input_target))
    save_attempt(manifest, provider, summary)
    return summary


def observe_input(admitted, provider, deadline, client_factory, input_target, busy_wake, identity_request):
    manifest, instance_id = admitted.manifest, admitted.run['instance_id']
    summary = {'status':'UNEVALUABLE(observation)', 'transmissions':0, 'transmission_attempts':0}
    root, bots = Path(manifest['root']), manifest['profile']['bots']
    direct = input_target == 'channel'
    first_deadline = deadline
    first = None
    if not direct and not busy_wake:
        first = {'ok': False, 'in': None, 'out': [], 'api_session_key': None}
        summary['lifecycle_steps'] = {'first_turn': first}
        first_deadline = min(deadline, time.monotonic() + observation_seconds(manifest, provider))
    if direct:
        summary['status'] = 'UNEVALUABLE(admission)'
    features = manifest['profile']['features']
    require_launch = direct and (features.get('herdr_claude') or features.get(f'herdr_{provider}'))
    try:
        with load_assertions(bots) as assertions, (open_instance_log(root) if require_launch else nullcontext()) as log:
            client = client_factory(admitted, deadline)
            parent = manifest['profile']['channels'][('claude','codex').index(provider)]
            if direct:
                target = client.select_parent(provider)
                summary.update(channel_id=target, herdr_launch_log=None)
            else:
                summary['transmission_attempts'] = 1
                target = client.create_thread(parent)
                summary.update(thread_id=target, transmissions=1)
            marker = 'ADK_INSTANCE_'+uuid.uuid4().hex
            prompt = reply_prompt(marker, instance_id)
            if busy_wake:
                prompt = f'DISPATCH:{instance_id}\nPost {marker} as a progress update, then run a 20 second timer with a tool before finishing.'
                second = 'ADK_WAKE_'+uuid.uuid4().hex
            offset = log.seek(0, os.SEEK_END) if log else log_end(manifest)
            start = datetime.now(timezone.utc)
            summary['transmission_attempts'] += 1
            message = client.send_prompt(target, prompt)
            summary.update(message_id=message, transmissions=summary['transmission_attempts'])
            if first is not None:
                first['in'] = message
            witness = turn = wake = None
            window = assertions.Window(setup_marker_id=message)

            def read_first(rows):
                nonlocal witness, turn
                original = client.message(target, message) if rows and (not direct or provider == 'codex') else None
                if original and not direct and not witness:
                    with suppress(OSError, ValueError):
                        if message in handoffs(manifest, target, {message}, offset):
                            witness = admission_witness(root, provider, parent, target, message,
                                                        bots['driver'], original, marker)
                settled = bool(original) and completion_check_mark(original)
                if provider == 'claude' or busy_wake:
                    for row in rows:window.add(row)
                    rows = window.messages
                responses = response_ids(assertions, rows, bots[provider], target, message, marker)
                if first is not None:
                    first['out'] = responses
                if not busy_wake:
                    if not turn and (direct or (witness and responses)):
                        turn = api_turn_witness(manifest, provider, target, message, marker, first_deadline)
                    if direct and turn:
                        summary.update(transcript_persisted=True, admission={'turn_id':turn['turn_id'], 'channel_id':target, 'provider':provider})
                        if log:
                            summary['herdr_launch_log'] = herdr_launch_log(root, log, offset, start, provider, target, turn['session_key'])
                        summary['status'] = 'UNEVALUABLE(herdr_launch)' if log and not summary['herdr_launch_log'] else 'UNEVALUABLE(response)'
                return responses, settled

            for evidence, refusal in poll_message_evidence(
                    client, manifest, provider, target, message, first_deadline, summary, read_first, offset):
                if refusal:
                    return {**summary, **refusal}
                responses, settled = evidence
                if busy_wake:
                    if witness and responses:
                        if wake is None:
                            current = admit(root.parent, instance_id, deadline, request=identity_request)
                            if current.run != admitted.run or not active_request(witness, marker):
                                return summary
                            summary.update(transmission_attempts=3, api_started_ms=time.time_ns()//1000000)
                            wake = inject_wake(manifest, provider, target, second, deadline)
                            summary.update(transmissions=3, api_input_id=wake)
                        times = handoffs(manifest, target, {message, wake}, offset, direct=True)
                        if 'handoffs_ms' not in summary:
                            if not active_request(witness, marker):
                                return summary
                            if len(times) == 2:
                                if times[wake] < summary['api_started_ms']:
                                    return summary
                                summary.update(handoffs_ms=times, owner_front_held=0)
                        if ('handoffs_ms' in summary and settled
                                and response_ids(assertions, window.messages, bots[provider], target, message, second)):
                            summary.update(status='OBSERVED', admission=witness, response_ids=responses,
                                           completion_mark='✅')
                            return summary
                elif (turn and (direct or witness) and responses and (not log or summary['herdr_launch_log'])
                        and (settled or (direct and provider != 'codex'))
                        and time.monotonic() < first_deadline):
                    if witness:summary['admission'] = witness
                    if settled:summary['completion_mark'] = '✅'
                    summary.update(transcript_persisted=True, response_ids=responses)
                    if first is None:
                        summary['status'] = 'OBSERVED'
                        return summary
                    first.update(ok=True, api_session_key=turn['session_key'], completion_mark='✅')
                    break
            else:
                if not direct and not witness:
                    summary['reason'] = 'missing_owned_input_witness'
                elif not turn and not busy_wake:
                    summary['reason'] = 'missing_terminal_transcript'
                elif require_launch and not summary.get('herdr_launch_log'):
                    summary['reason'] = 'missing_herdr_launch'
                else:
                    summary['reason'] = 'missing_completion_evidence'
                return summary
            return finish_thread_lifecycle(summary, client, assertions, manifest, provider, target, deadline)
    except (InstanceError,OSError,ValueError,TypeError,KeyError,AttributeError,RecursionError,http.client.HTTPException) as error:
        if not summary['status'].startswith('FAIL('):
            summary.update(status='UNEVALUABLE(observation)', transmissions=None)
        summary['observation_error'] = repr(error)
    finally:
        if 'thread_id' in summary:
            try:
                client.archive_thread(summary['thread_id'])
            except (InstanceError, OSError, ValueError) as error:
                summary['thread_archive_error'] = repr(error)
    return summary


class Parser(argparse.ArgumentParser):
    def error(self,message):
        raise IdentityRefused('invalid instance Driver arguments')


def main(argv=None):
    parser = Parser(description='Observe isolated instance Discord turns')
    parser.add_argument('--busy-wake',action='store_true')
    parser.add_argument('--instance',required=True)
    parser.add_argument('--provider',choices=('claude','codex'),required=True)
    parser.add_argument('--input-target', choices=('thread', 'channel', 'both'), default='thread')
    parser.add_argument('--timeout',type=float,default=MAX_OBSERVE_SECONDS)
    try:
        args = parser.parse_args(argv)
        result=run(safe_absolute(Path.home()/'.adk/dev/instances'),args.instance,args.provider,args.timeout,
                   input_target=args.input_target,busy_wake=args.busy_wake)
    except (InstanceError,OSError,ValueError):result={'status':'UNEVALUABLE(identity)','transmissions':0}
    print(json.dumps(result,sort_keys=True))
    return 0 if result['status'] == 'OBSERVED' else 3


if __name__=='__main__':sys.exit(main())
