"""One allowed-bot Discord turn for an admitted instance; no runtime lifecycle authority."""
import argparse
from contextlib import contextmanager, suppress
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
from .agy_acp_evidence import delivery_terminal, pending, steering_prefix, turn_state
from .config import provider_home
from .driver_admission import IdentityRefused, admit
from .files import InstanceError, safe_absolute, _open_parent, read_regular_text
from .identity import request_json
from .manifest import child_environment, read_json
from .profile import AGY_ACP_PROFILE, snowflake

MAX_OBSERVE_SECONDS = 600


@contextmanager
def load_assertions(bots):
    module = importlib.import_module('scripts.e2e.tui_relay.assertions')
    previous = module.OUR_BOT_ID, module.PROVIDER_BOT_IDS
    module.OUR_BOT_ID = bots['driver']
    module.PROVIDER_BOT_IDS = {role:bots[role] for role in ('claude','codex')}
    try:yield module
    finally:module.OUR_BOT_ID, module.PROVIDER_BOT_IDS = previous


def transcript_request(path, provider, marker):
    session_id, session, active = None, None, False
    try:
        data = read_regular_text(path)
        if marker not in data:
            return None, False
        for line in filter(str.strip, data.splitlines()):
            match provider, json.loads(line):
                case 'claude', {'sessionId': sid, 'type': 'user'} if sid == path.stem and marker in line:
                    session, active = sid, True
                case 'claude', {'sessionId': sid, 'message': {'stop_reason': 'end_turn' | 'stop_sequence'}} if sid == path.stem:
                    active = False
                case 'codex', {'type': 'session_meta', 'payload': {'id': str(sid)}} if path.stem.endswith(f'-{sid}'):
                    session_id = sid
                case 'codex', {'type': 'response_item', 'payload': {'type': 'message', 'role': 'user', 'content': list(parts)}}:
                    if any(p.get('type') == 'input_text' and marker in p.get('text', '') for p in parts if isinstance(p, dict)):
                        session, active = session_id, True
                case 'codex', {'payload': {'type': 'task_complete' | 'turn_aborted' | 'task_started'}}:
                    active = False
                case _, row if not isinstance(row, dict):
                    return None, False
        return session, active
    except (OSError, ValueError, TypeError, RecursionError):
        return None, False


def transcript_witness(root, provider, marker):
    pattern = {'claude': 'projects/*/*.jsonl', 'codex': 'sessions/**/rollout-*.jsonl'}[provider]
    matches = []
    for path in provider_home(root, provider).glob(pattern):
        session, _ = transcript_request(path, provider, marker)
        if session and re.fullmatch(r'[A-Za-z0-9_-]+', session):
            matches.append(dict(provider=provider, session_id=session, output_path=str(path)))
    return matches[0] if len(matches) == 1 else None


def admission_witness(manifest, provider, parent, thread, message, marker):
    with suppress(OSError, ValueError):
        if message in handoffs(manifest, thread, {message}):
            if proof := transcript_witness(Path(manifest['root']), provider, marker):
                return dict(proof, channel_id=int(thread), thread_id=int(thread), logical_channel_id=int(parent),
                            user_msg_id=int(message), request_owner_user_id=int(manifest['profile']['bots']['driver']))


def observation_seconds(manifest, provider='claude'):
    return 300 if provider in ('claude', 'codex') and f'{provider}_login' in manifest else 120


def instance_log(manifest):
    root, limit = Path(manifest['root']), 8*1024*1024
    parent, name = _open_parent(root, 'logs/dcserver.stdout.log', private=True)
    try:
        descriptor = os.open(name, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=parent)
        with os.fdopen(descriptor, 'rb') as source:
            metadata = os.fstat(source.fileno())
            if not stat.S_ISREG(metadata.st_mode) or metadata.st_uid != os.geteuid() or metadata.st_nlink != 1:
                raise InstanceError('instance diagnostic log must be an owned single regular file')
            data = source.read(limit+1)
    finally:
        os.close(parent)
    if len(data) > limit:
        raise InstanceError('instance diagnostic snapshot exceeds its bound')
    return data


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
    parent, name = _open_parent(root, relative, private=True)
    try:
        descriptor = os.open(name, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o600, dir_fd=parent)
        with os.fdopen(descriptor, 'w') as output:
            output.write(content)
    finally:
        os.close(parent)
    return {'status': 'SAVED', 'path': relative, 'source_bytes': len(data), 'limit_bytes': limit, 'redacted': True}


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
    channel, bot = profile["channels"][0], profile["bots"]["antigravity"]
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
    proof = None
    while time.monotonic() < deadline:
        current = turn_state(manifest, int(message), proof)
        if current is not None:
            state, proof = current
            terminal = delivery_terminal(state)
            if terminal == "Failed":
                return {**summary, "status": "FAIL(acp_terminal_failed)"}
            if terminal is not None and marker in terminal["body"]:
                if all(card["pending"] is None for card in state["live"]["cards"]):
                    body, owned = acp_receipt_ids(state, bot)
                    rows = client.channel_messages(channel, after)
                    if owned is None or len(rows) >= 100:
                        return summary
                    responses = [row["id"] for row in rows if row.get("author", {}).get("id") == bot
                                 and row["author"].get("bot") is True and marker in (row.get("content") or "")]
                    if len(responses) > 1:
                        return {**summary, "status": "FAIL(duplicate_post)"}
                    if responses and responses[0] in body:
                        return {**summary, "status": "OBSERVED", "response_ids": responses, "admission": proof}
        time.sleep(min(1.0, max(0, deadline - time.monotonic())))
    return summary


def codex_transcript_persisted(manifest, thread, message, marker, deadline):
    url = manifest['api']['self_url']
    if url != f"http://127.0.0.1:{manifest['api']['port']}":
        return False
    page = request_json(url + '/api/agents/codex/transcripts?limit=10', deadline, max_body_bytes=2*1024*1024)
    rows = page.get('transcripts')
    if page.get('agent_id') != 'codex' or type(rows) is not list or len(rows) > 10:
        return False
    turn_id = f'discord:{thread}:{message}'
    exact = [row for row in rows if type(row) is dict and row.get('turn_id') == turn_id]
    if len(exact) != 1:
        return False
    row = exact[0]
    return (row.get('channel_id') == thread and row.get('provider') == 'codex'
            and all(type(row.get(field)) is str and marker in row[field]
                    for field in ('user_message', 'assistant_message')))


def completion_check_mark(row):
    reactions = row.get('reactions')
    return type(reactions) is list and any(
        type(reaction) is dict and type(reaction.get('count')) is int and reaction['count'] > 0
        and type(reaction.get('emoji')) is dict and 'id' in reaction['emoji']
        and reaction['emoji']['id'] is None and reaction['emoji'].get('name') == '✅'
        for reaction in reactions)


def codex_response_ids(assertions, rows, bot, thread, message, marker):
    return list(dict.fromkeys(
        response_id for row in rows
        if row.get('channel_id') == thread and type(row.get('author')) is dict
        and row['author'].get('bot') is True and row['author'].get('id') == bot
        and marker in (assertions.author_relay_body(row, bot) or '')
        and int(response_id := snowflake(row.get('id'))) > int(message)))


def run(base, instance_id, provider, timeout, *, identity_request=None, rest_factory=None, busy_wake=False):
    if provider not in ('claude','codex','agy') or type(timeout) not in (int,float) or not math.isfinite(timeout) or not 0<timeout<=600:
        return {'status':'UNEVALUABLE(identity)','transmissions':0}
    deadline = time.monotonic()+timeout
    try:
        admitted = admit(base,instance_id,deadline,request=identity_request)
    except IdentityRefused as error:
        print(f"instance identity admission refused: {error}", file=sys.stderr)
        return {'status':'UNEVALUABLE(identity)','transmissions':0}
    manifest = admitted.manifest
    profile_name = AGY_ACP_PROFILE if provider == "agy" else "tui-live"
    if manifest["profile"]["name"] != profile_name:
        return {"status": "UNEVALUABLE(identity)", "transmissions": 0}
    if provider == 'codex' and 'codex_login' not in manifest:
        return {'status':'UNEVALUABLE(codex_login)','provider':'codex','transmissions':0}
    deadline = min(deadline,time.monotonic()+min(MAX_OBSERVE_SECONDS,observation_seconds(manifest, provider)))
    summary = {'status':'UNEVALUABLE(observation)','input_source':'allowed_bot','human_input_coverage':False,
               'instance_id':instance_id,'nonce':admitted.run['nonce'],'head':manifest['head'],
               'authors':manifest['profile']['bots'],'transmissions':0,'transmission_attempts':0}
    if provider == "codex":
        summary["provider"] = provider
    if provider == "agy":
        try:
            return run_agy(admitted, deadline, rest_factory or discord_rest.Client, summary)
        except (InstanceError, OSError, ValueError, TypeError, KeyError, AttributeError) as error:
            return dict(summary, observation_error=repr(error))
    try:
        with load_assertions(manifest['profile']['bots']) as assertions:
            client = (rest_factory or discord_rest.Client)(admitted,deadline)
            parent = manifest['profile']['channels'][('claude','codex').index(provider)]
            summary['transmission_attempts']=1
            thread = client.create_thread(parent,'adk-test-'+instance_id)
            summary.update(thread_id=thread,transmissions=1)
            marker = 'ADK_INSTANCE_'+uuid.uuid4().hex
            summary['transmission_attempts']=2
            prompt = f'Reply with exactly: {marker}'
            if busy_wake:
                prompt = f'Post {marker} as a progress update, then run a 20 second timer with a tool before finishing.'
            message = client.send_prompt(thread,f'DISPATCH:{instance_id}\n{prompt}')
            summary.update(message_id=message,transmissions=2)
            window = assertions.Window(setup_marker_id=message)
            witness = wake = None
            second = 'ADK_WAKE_'+uuid.uuid4().hex
            while time.monotonic()<deadline:
                rows = client.messages(thread, message)
                if rows and not witness:
                    witness = admission_witness(manifest, provider, parent, thread, message, marker)
                if provider == 'codex' and not busy_wake:
                    responses = codex_response_ids(assertions, rows, manifest['profile']['bots'][provider],
                                                   thread, message, marker)
                    if witness and responses:
                        try:
                            complete = (completion_check_mark(client.message(thread, message))
                                        and codex_transcript_persisted(manifest, thread, message, marker, deadline))
                        except (InstanceError, OSError, ValueError, TypeError, AttributeError, RecursionError) as error:
                            summary["observation_error"] = repr(error)
                            complete = False
                        if complete and time.monotonic() < deadline:
                            summary.pop('observation_error', None)
                            summary.update(status='OBSERVED', admission=witness, response_ids=responses,
                                           completion_mark='✅', transcript_persisted=True)
                            return summary
                else:
                    for row in rows:window.add(row)
                    try:
                        assertions.provider_text_present(window,needle=marker,author_id=manifest['profile']['bots'][provider])
                        if witness and busy_wake:
                            if wake is None:
                                current = admit(base, instance_id, deadline, request=identity_request)
                                if current.run != admitted.run or not active_request(witness, marker):
                                    return summary
                                summary.update(transmission_attempts=3, api_started_ms=time.time_ns()//1000000)
                                wake = inject_wake(manifest, provider, thread, second, deadline)
                                summary.update(transmissions=3, api_input_id=wake)
                            times = handoffs(manifest, thread, {message, wake}, direct=True)
                            if 'handoffs_ms' not in summary:
                                if not active_request(witness, marker):
                                    return summary
                                if len(times) != 2:
                                    time.sleep(min(1.0,max(0,deadline-time.monotonic())))
                                    continue
                                if times[wake] < summary['api_started_ms']:
                                    return summary
                                summary.update(handoffs_ms=times, owner_front_held=0)
                            assertions.provider_text_present(window,needle=second,author_id=manifest['profile']['bots'][provider])
                        if witness:
                            summary.update(status='OBSERVED',admission=witness,
                                response_ids=[str(row['id']) for row in window.messages
                                              if str(row.get('author',{}).get('id'))==manifest['profile']['bots'][provider]
                                              and marker in (row.get('content') or '')])
                            return summary
                    except assertions.AssertionError:pass
                time.sleep(min(1.0,max(0,deadline-time.monotonic())))
    except (InstanceError,OSError,ValueError,TypeError,KeyError,AttributeError,http.client.HTTPException) as error:
        summary.update(transmissions=None, observation_error=repr(error))
    finally:
        if f'{provider}_login' in manifest:
            try:summary['log_capture'] = preserve_instance_log(manifest, provider)
            except (InstanceError, OSError, ValueError, TypeError) as error:
                summary['log_capture'] = {'status': 'REFUSED', 'observation_error': repr(error)}
    # No DELETE/archive: public threads auto-archive without broader bot permissions.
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
    parser = Parser(description='Observe one isolated instance Discord turn')
    parser.add_argument('--busy-wake',action='store_true')
    parser.add_argument('--instance',required=True)
    parser.add_argument('--provider',choices=('claude','codex','agy'),required=True)
    parser.add_argument('--timeout',type=float,default=MAX_OBSERVE_SECONDS)
    try:
        args = parser.parse_args(argv)
        result=run(safe_absolute(Path.home()/'.adk/dev/instances'),args.instance,args.provider,args.timeout,busy_wake=args.busy_wake)
    except (InstanceError,OSError,ValueError):result={'status':'UNEVALUABLE(identity)','transmissions':0}
    print(json.dumps(result,sort_keys=True))
    return 0 if result['status']=='OBSERVED' else 3


if __name__=='__main__':sys.exit(main())
