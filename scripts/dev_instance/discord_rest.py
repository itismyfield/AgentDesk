"""Direct Discord REST for admitted instance targets."""
import http.client
import json
from pathlib import Path
import time
import urllib.error
import urllib.request

from .discord_http import USER_AGENT
from .files import InstanceError
from .identity import _credential, _transport, recheck_credentials
from .profile import snowflake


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
            raise InstanceError('Discord REST request refused') from None
        except (OSError, ValueError, urllib.error.URLError, http.client.HTTPException):
            raise InstanceError('Discord REST request unavailable') from None

    def create_thread(self, parent, name):
        if parent not in self.admission.manifest['profile']['channels']:
            raise InstanceError('thread parent is outside the test allowlist')
        result = self._request('notify','POST',f'/channels/{snowflake(parent)}/threads',
                               {'name':name,'type':11,'auto_archive_duration':60})
        if (type(result) is not dict or result.get('type') != 11 or result.get('parent_id') != parent
                or result.get('owner_id') != self.admission.manifest['profile']['bots']['driver']):
            raise InstanceError('created thread identity mismatch')
        thread = snowflake(result.get('id'))
        if thread in self.admission.manifest['profile']['channels']:
            raise InstanceError('created thread identity mismatch')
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
