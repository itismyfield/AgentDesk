"""Direct Discord REST for admitted instance targets."""
import fcntl
import http.client
import json
import os
from pathlib import Path
import sys
import time
from types import SimpleNamespace
import urllib.error
import urllib.request
import uuid

from .discord_http import USER_AGENT
from .files import InstanceError, _open_dir, open_attempt_text, read_regular_text
from .identity import _credential, _transport, recheck_credentials
from .profile import snowflake

CREATED_THREAD = 'created-thread-'
ARCHIVE_SECONDS = 10


class RateLimited(InstanceError):
    pass


def thread_name(manifest):
    return 'adk-test-'+manifest['instance_id']


def lock_thread_records(manifest, deadline):
    descriptor = _open_dir(Path(manifest['root'])/'outputs', raise_missing=True)
    try:
        while True:
            try:
                fcntl.flock(descriptor, fcntl.LOCK_EX | fcntl.LOCK_NB)
                return descriptor
            except BlockingIOError:
                if time.monotonic() >= deadline:
                    raise InstanceError('test thread records are busy') from None
                time.sleep(.02)
    except BaseException:
        os.close(descriptor)
        raise


class Client:
    def __init__(self, admission, deadline, request=None):
        self.admission, self.deadline = admission, deadline
        self._request = request or self._http
        self.prompt_targets = set()

    def _http(self, role, method, path, body=None):
        try:
            root = Path(self.admission.manifest['root'])
            recheck_credentials(root, self.admission.observed)
            _, token = _credential(root, role+'_bot_token', read=True)
            headers = {'Authorization':'Bot '+token.decode('ascii'), 'Accept':'application/json',
                       'Content-Type':'application/json', 'User-Agent':USER_AGENT}
            request = urllib.request.Request('https://discord.com/api/v10'+path, headers=headers,
                method=method, data=None if body is None else json.dumps(body).encode())
            remaining = self.deadline-time.monotonic()
            if remaining <= 0:raise TimeoutError()
            with _transport(self.deadline) as opener, opener.open(request,timeout=min(5,remaining)) as response:
                raw = response.read(1024*1024+1)
                if response.status not in (200,201) or len(raw)>1024*1024:
                    raise InstanceError('Discord response refused')
                result = json.loads(raw)
                if type(result) not in (dict,list) or time.monotonic() >= self.deadline:
                    raise InstanceError('Discord response refused')
                return result
        except urllib.error.HTTPError as error:
            error.close()
            refusal = RateLimited if error.code == 429 else InstanceError
            raise refusal('Discord REST request refused') from None
        except (OSError, ValueError, urllib.error.URLError, http.client.HTTPException):
            raise InstanceError('Discord REST request unavailable') from None

    def create_thread(self, parent):
        if parent not in self.admission.manifest['profile']['channels']:
            raise InstanceError('thread parent is outside the test allowlist')
        records = lock_thread_records(self.admission.manifest, self.deadline)
        try:
            return self._create_recorded_thread(parent)
        finally:
            os.close(records)

    def _create_recorded_thread(self, parent):
        manifest = self.admission.manifest
        with open_attempt_text(Path(manifest['root']), f'outputs/{CREATED_THREAD}{uuid.uuid4().hex}.json') as record:
            result = self._request('notify','POST',f'/channels/{snowflake(parent)}/threads',
                                   {'name':thread_name(manifest),'type':11,'auto_archive_duration':60})
            if (type(result) is not dict or result.get('type') != 11 or result.get('parent_id') != parent
                    or result.get('owner_id') != manifest['profile']['bots']['driver']):
                raise InstanceError('created thread identity mismatch')
            thread = snowflake(result.get('id'))
            if thread in manifest['profile']['channels']:
                raise InstanceError('created thread identity mismatch')
            json.dump({'instance_id':manifest['instance_id'], 'parent_id':parent, 'id':thread}, record)
        self.prompt_targets.add(thread)
        return thread

    def archive_thread(self, thread):
        self.deadline = time.monotonic() + 5
        result = self._request('notify', 'PATCH', f'/channels/{snowflake(thread)}', {'archived': True})
        if (type(result) is not dict or result.get('id') != thread
                or (result.get('thread_metadata') or {}).get('archived') is not True):
            raise InstanceError('thread archive was not confirmed')

    def select_parent(self, provider):
        profile = self.admission.manifest['profile']
        if profile['name'] != 'tui-live' or provider not in ('claude', 'codex'):
            raise InstanceError('provider has no direct test parent')
        parent = snowflake(profile['channels'][('claude', 'codex').index(provider)])
        self.prompt_targets.add(parent)
        return parent

    def send_prompt(self, target, text):
        if target not in self.prompt_targets:raise InstanceError('unselected input target refused')
        result = self._request('notify','POST',f'/channels/{target}/messages',
                               {'content':text,'allowed_mentions':{'parse':[]}})
        if (type(result) is not dict or result.get('channel_id') != target
                or result.get('author',{}).get('id') != self.admission.manifest['profile']['bots']['driver']):
            raise InstanceError('input message identity mismatch')
        return snowflake(result.get('id'))

    def messages(self, target, after):
        if target not in self.prompt_targets:raise InstanceError('unselected input target refused')
        result = self._request('command','GET',f'/channels/{target}/messages?after={snowflake(after)}&limit=100')
        if type(result) is not list or any(type(row) is not dict or row.get('channel_id') != target for row in result):
            raise InstanceError('observed message channel mismatch')
        return result

    def message(self, target, message_id):
        if target not in self.prompt_targets:
            raise InstanceError('unselected input target refused')
        message_id = snowflake(message_id)
        result = self._request('command', 'GET', f'/channels/{target}/messages/{message_id}')
        if (type(result) is not dict or result.get('id') != message_id or result.get('channel_id') != target
                or type(result.get('author')) is not dict
                or result['author'].get('id') != self.admission.manifest['profile']['bots']['driver']):
            raise InstanceError('observed input message identity mismatch')
        return result

    def send_command(self, channel, text):
        """Post one plain Test-Announce input into a declared test channel of the admitted instance."""
        if channel not in self.admission.manifest['profile']['channels']:
            raise InstanceError('command target is outside the test allowlist')
        command = next(item['application_id'] for item in self.admission.observed
                       if item['name'] == 'command_bot_token')
        result = self._request('command','POST',f'/channels/{snowflake(channel)}/messages',
                               {'content':text,'allowed_mentions':{'parse':[]}})
        if (type(result) is not dict or result.get('channel_id') != channel
                or result.get('author',{}).get('id') != command or result['author'].get('bot') is not True
                or result.get('webhook_id') is not None):
            raise InstanceError('input message identity mismatch')
        return snowflake(result.get('id'))

    def channel_messages(self, channel, after):
        if channel not in self.admission.manifest['profile']['channels']:
            raise InstanceError('observed channel is outside the test allowlist')
        result = self._request('command','GET',f'/channels/{snowflake(channel)}/messages?after={snowflake(after)}&limit=100')
        if type(result) is not list or any(type(row) is not dict or row.get('channel_id') != channel for row in result):
            raise InstanceError('observed message channel mismatch')
        return result


def _created_thread(manifest, name):
    record = json.loads(read_regular_text(Path(manifest['root'])/'outputs'/name))
    if record['instance_id'] != manifest['instance_id']:
        raise InstanceError('created thread record belongs to another instance')
    return {'id':snowflake(record['id']), 'parent_id':record['parent_id'], 'name':thread_name(manifest)}


def _archive_refusal(client, record):
    profile, thread = client.admission.manifest['profile'], record['id']
    current = client._request('command', 'GET', f'/channels/{thread}')
    if (any(current.get(key) != value for key, value in record.items()) or current.get('type') != 11
            or current.get('parent_id') not in profile['channels'] or current.get('owner_id') != profile['bots']['driver']):
        return 'not_owned'
    if current['thread_metadata']['archived'] is True:
        return None
    before, seen = '', 0
    while True:
        rows = client._request('command', 'GET', f'/channels/{thread}/messages?limit=100{before}')
        if any(row['channel_id'] != thread for row in rows):
            raise InstanceError('observed message channel mismatch')
        if any(row['author'].get('bot') is not True for row in rows):
            return 'human_message'
        seen += len(rows)
        if len(rows) < 100:
            break
        before = '&before='+snowflake(rows[-1]['id'])
    if seen < current['message_count'] or (seen == 0 and current['last_message_id'] is not None):
        return 'unconfirmed'
    result = client._request('notify', 'PATCH', f'/channels/{thread}', {'archived':True})
    if result.get('id') != thread or result['thread_metadata']['archived'] is not True:
        raise InstanceError('archived thread identity mismatch')
    return None


def archive_created_threads(manifest, observed):
    report = {'archived':[], 'kept':{}}
    try:
        names = [name for name in os.listdir(Path(manifest['root'])/'outputs') if name.startswith(CREATED_THREAD)]
    except FileNotFoundError:
        return report
    except OSError:
        report['kept']['records'] = 'unreadable'
        names = []
    threads = {}
    for name in names:
        try:
            record = _created_thread(manifest, name)
            threads[record['id']] = record
        except (InstanceError, OSError, ValueError, KeyError, TypeError, RecursionError):
            report['kept'][name] = 'unconfirmed'
    pending = sorted(threads)
    client = Client(SimpleNamespace(manifest=manifest, observed=observed), time.monotonic()+ARCHIVE_SECONDS)
    for index, thread in enumerate(pending):
        try:
            refusal = _archive_refusal(client, threads[thread])
        except RateLimited:
            report['kept'].update(dict.fromkeys(pending[index:], 'rate_limited'))
            break
        except (InstanceError, KeyError, TypeError, AttributeError):
            refusal = 'unconfirmed'
        if refusal is None:
            report['archived'].append(thread)
        else:
            report['kept'][thread] = refusal
    if report['kept']:
        print('test threads left open: '+json.dumps(report['kept'], sort_keys=True), file=sys.stderr)
    return report
