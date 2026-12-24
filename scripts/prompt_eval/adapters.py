import http.client
import ipaddress
import json
import math
import os
from pathlib import Path
import re
import subprocess
import tempfile
from urllib.parse import urlsplit

if __package__:
    from .dataset import (
        JUDGE_QUESTION, DecisionUnavailableError, EvalError, external_file_path, reject_json_constant, unique_fields,
    )
else:
    from dataset import (
        JUDGE_QUESTION, DecisionUnavailableError, EvalError, external_file_path, reject_json_constant, unique_fields,
    )

MAX_RESPONSE = 2 * 1024 * 1024
DEFAULT_API_URL = "http://127.0.0.1:8791"
MODEL = "claude-opus-5-6"
EFFORT = "medium"
MODEL_PRICES = {
    "opus-5-6": (4.0, 20.0, 0.2, 5.0),
    "opus-4-8": (5.0, 25.0, 0.5, 6.25),
    "opus-4-6": (5.0, 25.0, 0.5, 6.25),
    "opus-4-5": (5.0, 25.0, 0.5, 6.25),
    "sonnet-4-6": (3.0, 15.0, 0.3, 3.75),
    "sonnet-4-5": (3.0, 15.0, 0.3, 3.75),
    "haiku-5-5": (0.1, 0.5, 0.01, 0.125),
    "haiku-4-5": (1.0, 5.0, 0.1, 1.25),
}
PRIVATE_TERMS_ENV = "ADK_PROMPT_EVAL_PRIVATE_TERMS"


class DecisionDisabledError(DecisionUnavailableError):
    pass


def decode(raw):
    try:
        if not isinstance(raw, (str, bytes)) or len(raw) > MAX_RESPONSE:
            return None
        value = json.loads(raw, object_pairs_hook=unique_fields, parse_constant=reject_json_constant)
        return value if isinstance(value, dict) else None
    except (ValueError, RecursionError):
        return None


def valid_number(value):
    return type(value) in (int, float) and 0 <= value <= float.fromhex("0x1.fffffffffffffp+1023")


class LoopbackApi:
    def __init__(self, base_url=DEFAULT_API_URL, token=None, timeout=15):
        try:
            base = urlsplit(base_url)
            host = "127.0.0.1" if base.hostname == "localhost" else base.hostname
            if (base.scheme != "http" or base.path not in ("", "/") or base.query
                    or base.fragment or base.username is not None
                    or "%" in (host or "") or not ipaddress.ip_address(host).is_loopback):
                raise ValueError
            self.host, self.port = host, base.port if base.port is not None else 80
            if not self.port:
                raise ValueError
        except (ValueError, TypeError):
            raise EvalError("AgentDesk API requires a loopback HTTP base URL") from None
        if not isinstance(token, str) or not re.fullmatch(r"[\x21-\x7e]+", token):
            raise EvalError("AgentDesk API requires an operator-provisioned bearer token")
        self._token, self.timeout = token, timeout

    @classmethod
    def from_env(cls):
        return cls(os.environ.get("AGENTDESK_API_URL", DEFAULT_API_URL),
                   os.environ.get("AGENTDESK_API_TOKEN"))

    def get(self, path):
        return self._request("GET", path)

    def post(self, path, data):
        return self._request("POST", path, data)

    def _request(self, method, path, data=None):
        if not isinstance(path, str) or not re.fullmatch(r"/api/[a-zA-Z0-9_./?&=%+~:@-]+", path):
            raise EvalError("invalid AgentDesk API route")
        headers = {"Authorization": f"Bearer {self._token}", "Accept": "application/json"}
        connection = http.client.HTTPConnection(self.host, self.port, timeout=self.timeout)
        try:
            body = None if method == "GET" else json.dumps(data, allow_nan=False).encode("utf-8")
            if body is not None:
                headers["Content-Type"] = "application/json"
            connection.request(method, path, body, headers)
            with connection.getresponse() as response:
                status = response.status
                value = decode(response.read(MAX_RESPONSE + 1))
        except (OSError, ValueError, http.client.HTTPException, RecursionError):
            raise EvalError("AgentDesk loopback API request failed") from None
        finally:
            connection.close()
        if method == "POST" and path == "/api/decision":
            if status == 503:
                if value and value.get("error") == "decision_disabled":
                    raise DecisionDisabledError("decision API disabled")
                raise DecisionUnavailableError("decision API unavailable (HTTP 503)")
            if status in (502, 504) and value and value.get("error") == "decision_no_answer":
                return None
        if not 200 <= status < 300:
            raise EvalError(f"AgentDesk loopback API returned HTTP {status}")
        if value is None:
            raise EvalError("AgentDesk loopback API returned invalid JSON")
        return value


class ClaudeCliGenerator:
    def __init__(self, model=MODEL, *, effort=EFFORT, timeout=300):
        self.model, self.effort, self.timeout = model, effort, timeout
        self.calls = self.retries = 0
        self.cost_usd = 0.0

    def __call__(self, *, prompt, input_text):
        command = [
            "claude", "-p", "--model", self.model, "--effort", self.effort, "--tools", "", "--strict-mcp-config",
            "--mcp-config", '{"mcpServers":{}}', "--disable-slash-commands",
            "--no-session-persistence", "--output-format", "json", "--system-prompt", prompt,
            "--setting-sources", "", "--settings", '{"disableAllHooks":true}',
        ]
        env = {
            name: value for name, value in os.environ.items()
            if name in ("HOME", "PATH", "USER", "LOGNAME", "LANG", "TMPDIR", "CLAUDE_CONFIG_DIR")
            or name.startswith("LC_")
        }
        try:
            with tempfile.TemporaryDirectory(prefix="prompt-eval-") as cwd:
                self.calls += 1
                result = subprocess.run(command, input=input_text, capture_output=True,
                                        text=True, encoding="utf-8", cwd=cwd, env=env,
                                        timeout=self.timeout, check=False)
        except (OSError, ValueError, subprocess.SubprocessError):
            self.cost_usd = None
            raise EvalError("Claude generator could not complete") from None
        record = decode(result.stdout)
        cost = claude_cost(record, self.model) if record is not None else None
        self.cost_usd = None if self.cost_usd is None or cost is None else self.cost_usd + cost
        if (result.returncode or record is None or record.get("is_error") is True
                or not isinstance(record.get("result"), str)):
            raise EvalError("Claude generator did not return a successful JSON result")
        return record["result"]


def claude_cost(record, model):
    reported = record.get("total_cost_usd")
    if valid_number(reported):
        return float(reported)
    model = "haiku-5-5" if model == "haiku" else model
    prices = next((rates for name, rates in MODEL_PRICES.items() if name in model), None)
    usage = record.get("usage")
    if prices is None or not isinstance(usage, dict):
        return None
    tokens = (usage.get("input_tokens"), usage.get("output_tokens"),
              usage.get("cache_read_input_tokens", 0), usage.get("cache_creation_input_tokens", 0))
    if not all(type(value) is int and valid_number(value) for value in tokens):
        return None
    return math.fsum(value / 1_000_000 * rate for value, rate in zip(tokens, prices))


def decision_unit_cost(value=None):
    value = os.environ.get("ADK_PROMPT_EVAL_DECISION_COST_USD") if value is None else value
    if isinstance(value, str):
        try:
            value = float(value)
        except ValueError:
            raise EvalError("invalid Decision API unit cost") from None
    if value is not None and not valid_number(value):
        raise EvalError("invalid Decision API unit cost")
    return value


def private_terms():
    location = os.environ.get(PRIVATE_TERMS_ENV)
    if not location:
        return ()
    try:
        path = external_file_path(location, Path(__file__).resolve().parents[2], must_exist=True)
        lines = path.read_text(encoding="utf-8").splitlines()
    except (OSError, UnicodeError):
        raise EvalError(f"cannot read the {PRIVATE_TERMS_ENV} file") from None
    return tuple(sorted({line.strip() for line in lines if line.strip()}, key=len, reverse=True))


class DecisionApiJudge:
    def __init__(self, api=None, *, unit_cost_usd=None, min_confidence=0.8):
        unit_cost_usd = decision_unit_cost(unit_cost_usd)
        if not valid_number(min_confidence) or min_confidence > 1:
            raise EvalError("invalid Decision API confidence threshold")
        self.api = api if api is not None else LoopbackApi.from_env()
        self.min_confidence, self.unit_cost_usd = min_confidence, unit_cost_usd
        self.calls = self.retries = self.redactions = 0
        self.cost_usd = None if unit_cost_usd is None else 0.0
        terms = private_terms()
        self.private = re.compile("|".join(map(re.escape, terms)), re.IGNORECASE) if terms else None

    def redact(self, value):
        if isinstance(value, dict):
            return {key: self.redact(item) for key, item in value.items()}
        if isinstance(value, list):
            return [self.redact(item) for item in value]
        return self.private.sub("[REDACTED]", value) if isinstance(value, str) else value

    def decide(self, question, state):
        if self.private:
            original = [question, state]
            question, state = redacted = self.redact(original)
            self.redactions += redacted != original
        payload = {
            "format": "bool", "question": question, "state": state,
            "true_description": "Yes", "false_description": "No",
        }
        for attempt in range(2):
            self.calls += 1
            self.retries += attempt
            if self.cost_usd is not None:
                self.cost_usd += self.unit_cost_usd
            response = self.api.post("/api/decision", payload)
            if response is None:
                return None
            if not isinstance(response, dict):
                raise EvalError("Decision API returned an invalid bool result")
            answer, confidence = response.get("answer"), response.get("confidence")
            if type(answer) is not bool or not valid_number(confidence) or confidence > 1:
                raise EvalError("Decision API returned an invalid bool result")
            probabilities = response.get("probabilities")
            if "probabilities" in response and (
                not isinstance(probabilities, dict)
                or any(key not in ("true", "false") or not valid_number(value) or value > 1
                       for key, value in probabilities.items())
            ):
                raise EvalError("Decision API returned invalid bool probabilities")
            if confidence >= self.min_confidence:
                return answer
        return None

    def __call__(self, *, surface, input_text, user_correction, must_follow, must_avoid, answer,
                 judge_question=None):
        if judge_question:
            return self.decide(judge_question, {"input": input_text, "answer": answer})
        return self.decide(JUDGE_QUESTION, {
            "surface": surface, "input": input_text, "answer": answer,
            "user_correction": user_correction, "must_follow": list(must_follow),
            "must_avoid": list(must_avoid),
        })
