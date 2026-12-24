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

from . import discord_rest, host
from .agy_acp_evidence import delivery_terminal, pending, steering_prefix, turn_state
from .turn_evidence import admission_witness, transcript_request
from .driver_admission import IdentityRefused, admit
from .files import InstanceError, safe_absolute, _open_parent
from .identity import request_json
from .manifest import child_environment, read_json
from .profile import AGY_ACP_PROFILE, home_move, home_cycle, snowflake

MAX_OBSERVE_SECONDS = 600


@contextmanager
def load_assertions(bots):
    module = importlib.import_module('scripts.e2e.tui_relay.assertions')
    previous = module.OUR_BOT_ID, module.PROVIDER_BOT_IDS
    module.OUR_BOT_ID = bots['driver']
    module.PROVIDER_BOT_IDS = {role:bots[role] for role in ('claude','codex')}
    try:yield module
    finally:module.OUR_BOT_ID, module.PROVIDER_BOT_IDS = previous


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


def instance_log(manifest, *, tail=False):
    limit = 8*1024*1024
    with open_instance_log(Path(manifest['root'])) as source:
        size = os.fstat(source.fileno()).st_size
        if size <= limit:
            return source.read(size)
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


def save_attempt_text(root, relative, content):
    parent, name = _open_parent(root, relative, private=True)
    try:
        descriptor = os.open(name, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o600, dir_fd=parent)
        with os.fdopen(descriptor, 'w') as output:
            output.write(content)
    finally:
        os.close(parent)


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


def handoffs(manifest, thread, ids, *, direct=False):
    log = re.sub(r'\x1b\[[0-?]*[ -/]*[@-~]', '', instance_log(manifest).decode(errors='replace'))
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


def acp_receipt_ids(state, bot):
    body = state["receipts"]
    receipts = [*body, state["footer"]]
    receipts.extend(card["receipt"] for card in state["live"]["cards"] if card["receipt"] is not None)
    owned = {str(row["message"]) for row in receipts if str(row["bot"]) == bot}
    return {str(row["message"]) for row in body}, owned if len(owned) == len(receipts) else None


def run_agy(admitted, deadline, client_factory, summary):
    from scripts.e2e.agy_cell import scenario

    manifest = admitted.manifest
    profile = manifest["profile"]
    channel = profile["channels"][0]
    base = manifest["api"]["self_url"]
    summary.update(status="UNEVALUABLE(precondition)", input_source="human_api")
    author = profile.get("human_user")
    if (not author
            or not scenario.acp_writer_ready(scenario.local_json(base + "/api/health/detail", deadline), channel)
            or time.monotonic() >= deadline):
        return summary
    client = client_factory(admitted, deadline)
    guid = uuid.uuid4().hex
    marker = "ADK_ACP_" + guid
    after = scenario.snowflake_at(time.time())
    summary.update(status="UNEVALUABLE(completion)", transmission_attempts=1, transmissions=None)
    reply = scenario.deliver(base, "antigravity", f"Reply with exactly: {marker}", author, guid, deadline)
    message = snowflake(scenario.turn_message(reply, channel))
    summary.update(message_id=message, transmissions=1)
    return observe_agy(manifest, deadline, client, summary, message, marker, after)


def observe_agy(manifest, deadline, client, summary, message, marker, after, conversation=None):
    profile = manifest["profile"]
    channel, bot = profile["channels"][0], profile["bots"]["antigravity"]
    proof = None
    while time.monotonic() < deadline:
        current = turn_state(manifest, int(message), proof)
        if current is not None:
            state, proof = current
            terminal = delivery_terminal(state)
            if terminal == "Failed":
                return {**summary, "status": "FAIL(acp_terminal_failed)"}
            if terminal is not None and conversation is not None and terminal["conversation"] != conversation:
                return {**summary, "status": "FAIL(changed_conversation)"}
            if terminal is not None and marker in terminal["body"]:
                if all(card["pending"] is None for card in state["live"]["cards"]):
                    body, owned = acp_receipt_ids(state, bot)
                    rows = client.channel_messages(channel, after)
                    if owned is None or len(rows) >= 100 or (summary.get("input_source") == "command_bot" and len(body) != 1):
                        return summary
                    responses = [row["id"] for row in rows if row.get("author", {}).get("id") == bot
                                 and row["author"].get("bot") is True and not row.get("webhook_id") and marker in (row.get("content") or "")]
                    if len(responses) > 1:
                        return {**summary, "status": "FAIL(duplicate_post)"}
                    if responses and responses[0] in body:
                        return {**summary, "status": "OBSERVED", "response_ids": responses, "admission": proof,
                                "conversation": terminal["conversation"]}
        time.sleep(min(1.0, max(0, deadline - time.monotonic())))
    return summary


def run_home_phase(admitted, deadline, client_factory, summary, phase):
    from scripts.e2e.agy_cell import scenario

    manifest, run = admitted.manifest, admitted.run
    expected = {"baseline":0, "post":1, "release":1, "verify":2}
    if (phase not in expected or not home_cycle(manifest["profile"])
            or type(run.get("home_phase")) is not int or run["home_phase"] != expected[phase]):
        raise InstanceError("verified home phase does not match the requested step")
    root, channel = Path(manifest["root"]), manifest["profile"]["channels"][0]
    prefix = "outputs/agy-home-" + run["nonce"] + "-"
    def load(name):
        return read_json(root / (prefix + name))
    def save(name, data, *, strict=False):
        try:
            save_attempt_text(root, prefix + name, json.dumps(data))
        except FileExistsError:
            if strict or load(name) != data:
                raise InstanceError("home cycle receipt is already claimed or inconsistent")
    ready = scenario.acp_writer_ready(scenario.local_json(manifest["api"]["self_url"] + "/api/health/detail", deadline), channel)
    if ready != (phase in ("baseline", "verify")) or time.monotonic() >= deadline:
        raise InstanceError("home phase writer readiness differs or admission expired")
    client = client_factory(admitted, deadline)
    baseline = load("baseline") if phase != "baseline" else None
    if phase in ("post", "release") and run.get("restarted_from") != baseline["pid"]:
        raise InstanceError("standby does not follow the observed home")
    summary["input_source"] = "command_bot"
    if phase in ("baseline", "post"):
        name = phase + "-input"
        if not (root / (prefix + name)).exists():
            marker = "ADK_ACP_" + uuid.uuid4().hex
            after = scenario.snowflake_at(time.time())
            with open_instance_log(root) as log:
                st = os.fstat(log.fileno())
            save(phase + "-claim", {"pid":run["pid"]}, strict=True)
            summary.update(transmission_attempts=1, transmissions=None)
            message = client.send_command(channel, "Reply with exactly: " + marker)
            save(name, {"pid":run["pid"], "message":message, "marker":marker, "after":after,
                        "log":[st.st_dev, st.st_ino, st.st_size]})
            summary["transmissions"] = 1
        entry = load(name)
        if entry["pid"] != run["pid"]:
            raise InstanceError("input receipt does not belong to the current gateway")
        summary["message_id"] = entry["message"]
        if phase == "post":
            return {**summary, "status":"SUBMITTED"}
        result = observe_agy(manifest, deadline, client, summary, entry["message"], entry["marker"], entry["after"])
        if result["status"] == "OBSERVED":
            save("baseline", {"conversation":result["conversation"], "pid":run["pid"]})
            result["frame"] = home_move(manifest, run)
        return result
    post = load("post-input")
    message, marker, after = post["message"], post["marker"], post["after"]
    summary["message_id"] = message
    if phase == "release":
        command = next(i["application_id"] for i in admitted.observed if i["name"] == "command_bot_token")
        with open_instance_log(root) as log:
            st = os.fstat(log.fileno())
            dev, ino, offset = post["log"]
            if (st.st_dev, st.st_ino) != (dev, ino) or not 0 <= st.st_size-offset <= 8*1024*1024:
                raise InstanceError("standby log identity or bounds changed")
            log.seek(offset)
            lines = re.sub(rb"\x1b\[[0-?]*[ -/]*[@-~]", b"", log.read(8*1024*1024)).decode(errors="replace").splitlines()
        rows = client.channel_messages(channel, after)
        auth = next((i for i, line in enumerate(lines)
                     if f"intake_stage: intake_stage msg_id={message} stage=auth " in line
                     and " result=allowed_automation" in line), None)
        if (auth is None or post["pid"] != run["pid"] or len(rows) != 1 or rows[0].get("id") != message
                or rows[0].get("channel_id") != channel or rows[0].get("content") != "Reply with exactly: " + marker
                or rows[0].get("webhook_id") is not None
                or rows[0].get("author",{}).get("id") != command or rows[0]["author"].get("bot") is not True
                or turn_state(manifest, int(message)) is not None
                or not any(re.search(r"\bintake_gate::gate: O input left unread for its remote writer\s", line)
                           and re.search(r"\bchannel=" + re.escape(channel) + r"(?:\s|$)", line)
                           and re.search(r"\bowner=" + re.escape(root.name) + r"(?:\s|$)", line) for line in lines[auth+1:])):
            return summary
        save("held", {"pid":run["pid"], "message":message})
        return {**summary, "status":"HELD","frame":home_move(manifest, run)}
    if load("held") != {"pid":run.get("restarted_from"), "message":message} or run.get("restarted_from") != post["pid"]:
        raise InstanceError("home did not follow the observed standby")
    return observe_agy(manifest, deadline, client, summary, message, marker, after, baseline["conversation"])


def instance_birth(pid):
    identity = host.process_start(pid)
    if identity['platform'] == 'darwin':
        born = datetime.fromtimestamp(identity['seconds'], timezone.utc).replace(microsecond=identity['micros'])
    elif identity['platform'] == 'linux':
        uptime = time.clock_gettime(time.CLOCK_BOOTTIME)
        born = datetime.fromtimestamp(time.time() - uptime + (identity['ticks'] + 1) / os.sysconf('SC_CLK_TCK'), timezone.utc)
    else:
        raise InstanceError('instance start identity unavailable')
    if host.process_start(pid) != identity:
        raise InstanceError('instance process identity changed')
    return born


def herdr_launch_log(root, log, offset, start, provider, channel, session_key, run):
    limit = 8*1024*1024
    log.seek(offset)
    data = log.read(limit + 1)
    if len(data) > limit:
        raise InstanceError('instance launch log exceeds its bound')
    pattern = (r'(?m)^(?:([0-9]{4}-[^ \n]+)[ \t]+)?[ \t]*INFO[ \t]+(?:\w+\{[^\n{}]*\}:[ \t]*)*'
               r'(?:[\w]+::)+herdr::launch_host: (herdr launch evidence pane=[\w.:%-]+ probed=Ok\(ExpectedExecution '
               r'\{ binding_provider: "' + re.escape(provider) + r'", binding_nonce: "([0-9a-f]{32})")')

    def evidence(raw, since, until, historical=False):
        text = re.sub(r'\x1b\[[0-?]*[ -/]*[@-~]', '', raw.decode(errors='replace'))
        matches = {}
        for match in re.finditer(pattern, text):
            nonce = match[3]
            try:
                context = read_json(root / 'runtime/binding_contexts' / provider / (nonce + '.json'))
                created = datetime.fromisoformat(context['created_at'].replace('Z', '+00:00'))
                observed = datetime.fromisoformat(match[1].replace('Z', '+00:00')) if historical else until
                if (context.get('schema') == 1 and context.get('host') == root.name and since <= created <= observed <= until
                        and context.get('execution_nonce') == nonce and context.get('provider') == provider
                        and context.get('owner_runtime_root') == str(root) and context.get('channel_id') == int(channel)
                        and session_key.rpartition(':')[1:] == (':', context.get('tmux_session'))):
                    matches[nonce] = re.sub(r'pane=[^ ]+', 'pane=<redacted>', match[2]) + ', … })'
            except (InstanceError, KeyError, TypeError, ValueError, AttributeError):
                continue
        return matches

    matches = evidence(data, start, datetime.now(timezone.utc))
    available = min(offset, limit - len(data))
    if not matches and available:
        with suppress(InstanceError, OSError, OverflowError, ValueError, TypeError, KeyError, AttributeError):
            receipt = root / 'runtime/instance-run.json'
            if read_json(receipt) != run:
                return None
            born = instance_birth(run['pid'])
            log.seek(offset - available)
            prior = log.read(available)
            if len(prior) != available or read_json(receipt) != run:
                return None
            if available < offset:
                prior = prior.partition(b'\n')[2]
            matches = evidence(prior[:prior.rfind(b'\n') + 1], born, start, historical=True)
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
            prompt = f"DISPATCH:{manifest['instance_id']}\nReply with exactly: {marker}"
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


def run(base, instance_id, provider, timeout, *, input_target=None, identity_request=None, rest_factory=None, busy_wake=False, home_phase=None):
    if input_target is None:
        input_target = 'channel' if provider == 'agy' else 'thread'
    refused = {'status':'UNEVALUABLE(identity)','transmissions':0,'input_target':input_target}
    if (home_phase is not None and provider != 'agy'):
        return refused
    if (provider not in ('claude','codex','agy') or input_target not in ('thread', 'channel', 'both')
            or (busy_wake and input_target != 'thread')
            or (provider == 'agy' and input_target != 'channel') or type(timeout) not in (int,float)
            or not math.isfinite(timeout) or not 0<timeout<=600):
        return refused
    deadline = time.monotonic()+timeout
    try:
        admitted = admit(base,instance_id,deadline,request=identity_request)
    except IdentityRefused as error:
        print(f"instance identity admission refused: {error}", file=sys.stderr)
        return refused
    manifest = admitted.manifest
    profile_name = AGY_ACP_PROFILE if provider == "agy" else "tui-live"
    if manifest["profile"]["name"] != profile_name:
        return refused
    if provider == 'codex' and 'codex_login' not in manifest:
        return {**refused,'status':'UNEVALUABLE(codex_login)','provider':'codex'}
    summary = {'status':'UNEVALUABLE(observation)','input_source':'allowed_bot','human_input_coverage':False,
               'instance_id':instance_id,'input_target':input_target,'nonce':admitted.run['nonce'],'head':manifest['head'],
               'authors':manifest['profile']['bots'],'transmissions':0,'transmission_attempts':0}
    if provider == "codex":
        summary["provider"] = provider
    if provider == "agy":
        try:
            window = min(MAX_OBSERVE_SECONDS, observation_seconds(manifest, provider))
            end = min(deadline, time.monotonic()+window)
            if home_phase is not None:
                return run_home_phase(admitted, end, rest_factory or discord_rest.Client, summary, home_phase)
            return run_agy(admitted, end, rest_factory or discord_rest.Client, summary)
        except (InstanceError, OSError, ValueError, TypeError, KeyError, AttributeError) as error:
            return dict(summary, observation_error=repr(error))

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
                target = client.create_thread(parent, 'adk-test-'+instance_id)
                summary.update(thread_id=target, transmissions=1)
            marker = 'ADK_INSTANCE_'+uuid.uuid4().hex
            prompt = f'Reply with exactly: {marker}'
            if busy_wake:
                prompt = f'Post {marker} as a progress update, then run a 20 second timer with a tool before finishing.'
                second = 'ADK_WAKE_'+uuid.uuid4().hex
            offset = log.seek(0, os.SEEK_END) if log else log_end(manifest)
            start = datetime.now(timezone.utc)
            summary['transmission_attempts'] += 1
            message = client.send_prompt(target, f'DISPATCH:{instance_id}\n{prompt}')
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
                        if message in handoffs(manifest, target, {message}):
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
                            summary['herdr_launch_log'] = herdr_launch_log(root, log, offset, start, provider, target, turn['session_key'], admitted.run)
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
                        times = handoffs(manifest, target, {message, wake}, direct=True)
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
    return summary


def observe_agy_acp(base, instance_id, original, steering, marker, timeout, *, ready, identity_request=None, rest_factory=None):
    result = {"status": "UNEVALUABLE(identity)", "transmissions": 0}
    try:
        original, steering = int(snowflake(original)), int(snowflake(steering))
        if (not 1 < original < steering or not re.fullmatch(r"ADK_ACP_[A-Za-z0-9_]{8,64}", marker)
                or type(timeout) not in (int, float) or not math.isfinite(timeout)
                or not 0 < timeout <= MAX_OBSERVE_SECONDS):
            return result
        deadline = time.monotonic() + timeout
        admitted = admit(base, instance_id, deadline, request=identity_request)
        manifest, before = admitted.manifest, admitted.run
        profile = manifest["profile"]
        if profile["name"] != AGY_ACP_PROFILE or not profile.get("human_user") or "restarted_from" in before:
            return result
        channel, human, bot = profile["channels"][0], profile["human_user"], profile["bots"]["antigravity"]
        client = (rest_factory or discord_rest.Client)(admitted, deadline)
        result["status"] = "UNEVALUABLE(steering)"
        while time.monotonic() < deadline:
            current = turn_state(manifest, original)
            if current is not None:
                _, proof = current
                if not pending(manifest, proof):
                    return result
                try:
                    log, written = steering_prefix(manifest, proof, steering)
                except FileNotFoundError:
                    written = False
                if written:
                    rows = client.channel_messages(channel, str(original - 1))
                    authentic = {row["id"] for row in rows if row.get("author", {}).get("id") == human
                                   and row["author"].get("bot", False) is False}
                    if {str(original), str(steering)}.issubset(authentic):
                        break
            time.sleep(min(0.25, max(0, deadline-time.monotonic())))
        else:
            return result
        ready({"status": "RESTART_READY", "frame": {"root": manifest["root"], "nonce": before["nonce"],
               "pid": before["pid"], "action": "agy-acp-restart", "turn": proof}})
        result["status"] = "UNEVALUABLE(restart)"
        root = Path(manifest["root"])
        while time.monotonic() < deadline:
            try:
                receipt = read_json(root / "runtime/instance-run.json")
                if receipt.get("restarted_from") == before["pid"]:
                    restarted = admit(base, instance_id, deadline, request=identity_request)
                    after = restarted.run
                    if (after["pid"] == before["pid"] or after["nonce"] != before["nonce"]
                            or after["binary_sha256"] != before["binary_sha256"]
                            or after["restarted_from"] != before["pid"] or after["restart_custody"] != proof
                            or restarted.manifest != manifest):
                        return result
                    break
            except InstanceError:
                pass
            time.sleep(min(0.25, max(0, deadline-time.monotonic())))
        else:
            return result
        result["status"] = "UNEVALUABLE(completion)"
        client = (rest_factory or discord_rest.Client)(restarted, deadline)
        while time.monotonic() < deadline:
            current = turn_state(manifest, original, proof)
            state = current[0] if current is not None else None
            terminal = delivery_terminal(state) if state is not None else None
            if terminal == "Failed":
                return {**result, "status": "FAIL(acp_terminal_failed)"}
            if (terminal is not None
                    and all(card["pending"] is None for card in state["live"]["cards"])):
                after_log, written = steering_prefix(manifest, proof, steering)
                if after_log != log or not written or marker not in terminal["body"]:
                    return result
                rows = client.channel_messages(channel, str(original - 1))
                if len(rows) >= 100:
                    return result
                posted = [row for row in rows if row.get("author", {}).get("id") == bot and row["author"].get("bot") is True]
                replies = [row["id"] for row in posted if marker in (row.get("content") or "")]
                if len(replies) > 1:
                    return {**result, "status": "FAIL(duplicate_post)", "duplicate_posts": len(replies) - 1}
                _, owned = acp_receipt_ids(state, bot)
                if owned is None or any(row["id"] not in owned for row in posted):
                    return {**result, "status": "FAIL(unmatched_post)"}
                if replies and {row["id"] for row in posted} == owned:
                    return {**result, "status": "OBSERVED", "input_source": "human_discord",
                            "restart_survived": True, "busy_steering": True, "duplicate_posts": 0,
                            "original": str(original), "steering": str(steering), "response_ids": replies}
            time.sleep(min(0.25, max(0, deadline-time.monotonic())))
    except (InstanceError, OSError, ValueError, TypeError, KeyError, AttributeError) as error:
        result['observation_error'] = repr(error)
    return result


class Parser(argparse.ArgumentParser):
    def error(self,message):
        raise IdentityRefused('invalid instance Driver arguments')


def main(argv=None):
    parser = Parser(description='Observe isolated instance Discord turns')
    parser.add_argument('--home-phase',choices=('baseline','post','release','verify'))
    parser.add_argument('--busy-wake',action='store_true')
    parser.add_argument('--instance',required=True)
    parser.add_argument('--provider',choices=('claude','codex','agy'),required=True)
    parser.add_argument('--input-target', choices=('thread', 'channel', 'both'))
    parser.add_argument('--timeout',type=float,default=MAX_OBSERVE_SECONDS)
    try:
        args = parser.parse_args(argv)
        result=run(safe_absolute(Path.home()/'.adk/dev/instances'),args.instance,args.provider,args.timeout,
                   input_target=args.input_target,busy_wake=args.busy_wake,home_phase=args.home_phase)
    except (InstanceError,OSError,ValueError):result={'status':'UNEVALUABLE(identity)','transmissions':0}
    print(json.dumps(result,sort_keys=True))
    return 0 if result['status'] in ('OBSERVED', 'HELD', 'SUBMITTED') else 3


if __name__=='__main__':sys.exit(main())
