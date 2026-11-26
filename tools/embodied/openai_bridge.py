"""Test-only translation between Claw chat messages and OpenAI Responses."""

import base64
import binascii
import http.client
import http.server
import json
import math
import os
import queue
import re
import select
import sys
import threading
import time
import urllib.error
import urllib.request


MODELS = frozenset(("gpt-6.1-sol", "gpt-6.1-terra"))
MAX_OUTPUT_ITEMS = 32
MAX_CACHED_BYTES = 4 * 1024 * 1024
MAX_FRAME_BYTES = 256 * 1024
MAX_API_BYTES = 1024 * 1024
API_URL = "https://api.openai.com/v1/responses"


class BridgeError(ValueError):
    """A model exchange cannot be faithfully represented by this bridge."""


def _encoded(value):
    try:
        return json.dumps(value, ensure_ascii=False, separators=(",", ":"), allow_nan=False).encode("utf-8")
    except (TypeError, ValueError) as error:
        raise BridgeError("invalid JSON value") from error


def _calls(value):
    if not isinstance(value, list) or not value:
        raise BridgeError("invalid function calls")
    result = []
    for call in value:
        if not isinstance(call, dict) or not isinstance(call.get("function"), dict):
            raise BridgeError("invalid function call")
        function = call["function"]
        signature = (call.get("id"), function.get("name"), function.get("arguments"))
        if any(not isinstance(part, str) or not part for part in signature):
            raise BridgeError("invalid function call identity")
        result.append(signature)
    if len({call[0] for call in result}) != len(result):
        raise BridgeError("duplicate function call identity")
    return tuple(result)


def tool_alias(name):
    if not isinstance(name, str) or not name:
        raise BridgeError("invalid tool name")
    try:
        raw = name.encode("utf-8")
    except UnicodeEncodeError:
        raise BridgeError("invalid tool name") from None
    parts = []
    for byte in raw:
        if 48 <= byte <= 57 or 65 <= byte <= 90 or 97 <= byte <= 122 or byte == 45:
            parts.append(chr(byte))
        elif byte == 95:
            parts.append("__")
        else:
            parts.append(f"_x{byte:02x}")
    alias = "".join(parts)
    if len(alias) > 64:
        raise BridgeError("tool alias exceeds 64 bytes")
    return alias


class OutputCache:
    """Keep opaque Responses items in memory for a later tool continuation."""

    def __init__(self):
        self._by_id = {}
        self._item_count = 0
        self._bytes = 0
        self._declared = {}

    def declare(self, aliases):
        self._declared = aliases

    def original_name(self, alias):
        if not isinstance(alias, str) or alias not in self._declared:
            raise BridgeError("model called an undeclared tool alias")
        return self._declared[alias]

    def remember(self, output, calls, content):
        encoded = _encoded(output)
        if (self._item_count + len(output) > MAX_OUTPUT_ITEMS
                or self._bytes + len(encoded) > MAX_CACHED_BYTES):
            raise BridgeError("model continuation cache is full")
        if any(call[0] in self._by_id for call in calls):
            raise BridgeError("model continuation identity already exists")
        saved = (calls, content, json.loads(encoded))
        for call in calls:
            self._by_id[call[0]] = saved
        self._item_count += len(output)
        self._bytes += len(encoded)

    def replay(self, calls, content):
        group = self._by_id.get(calls[0][0])
        if group is None or group[0] != calls or group[1] != content:
            raise BridgeError("model continuation is unavailable or mismatched")
        return json.loads(_encoded(group[2]))


def _input_part(part):
    if not isinstance(part, dict):
        raise BridgeError("invalid input part")
    kind = part.get("type")
    if kind == "text" and isinstance(part.get("text"), str):
        return {"type": "input_text", "text": part["text"]}
    if kind == "file_text" and isinstance(part.get("name"), str) and isinstance(part.get("text"), str):
        return {"type": "input_text", "text": f"[Attached file: {part['name']}]\n{part['text']}"}
    if kind == "image_base64":
        mime, encoded = part.get("media_type"), part.get("data")
        if mime not in ("image/png", "image/jpeg", "image/webp", "image/gif") or not isinstance(encoded, str) or not encoded or len(encoded) > MAX_FRAME_BYTES:
            raise BridgeError("invalid image MIME or byte limit")
        try:
            data = base64.b64decode(encoded, validate=True)
        except (ValueError, binascii.Error):
            raise BridgeError("invalid image Base64") from None
        if base64.b64encode(data).decode("ascii") != encoded:
            raise BridgeError("noncanonical image Base64")
        image_url = f"data:{mime};base64,{encoded}"
    elif kind == "image_url" and isinstance(part.get("url"), str):
        image_url = part["url"]
        if image_url.startswith("data:"):
            header, separator, encoded = image_url.partition(",")
            if not separator or not header.endswith(";base64"):
                raise BridgeError("invalid image data URL")
            return _input_part({"type": "image_base64", "media_type": header[5:-7], "data": encoded, "detail": part.get("detail")})
        if not image_url.startswith(("https://", "http://")):
            raise BridgeError("invalid image URL")
    else:
        raise BridgeError("unsupported input part")
    result = {"type": "input_image", "image_url": image_url}
    detail = part.get("detail")
    if detail is not None:
        if detail not in ("auto", "low", "high"):
            raise BridgeError("invalid image detail")
        result["detail"] = detail
    return result


def _tool_result(content, call_id):
    if isinstance(content, str):
        return content, None
    if (not isinstance(content, dict) or set(content) != {"content", "is_error"}
            or type(content["is_error"]) is not bool or not isinstance(content["content"], list)):
        raise BridgeError("invalid structured tool output")
    projection, parts = [], []
    has_image = False
    for block in content["content"]:
        if not isinstance(block, dict):
            raise BridgeError("invalid tool content")
        kind = block.get("type")
        if kind == "text" and isinstance(block.get("text"), str):
            projection.append(block)
            parts.append({"type": "input_text", "text": block["text"]})
        elif kind == "json" and "value" in block:
            projection.append(block)
            parts.append({"type": "input_text", "text": _encoded(block["value"]).decode("utf-8")})
        elif kind == "binary":
            image = _input_part({"type": "image_base64", "media_type": block.get("mime_type"), "data": block.get("data"), "detail": "low"})
            has_image = True
            parts.append(image)
            projection.append({"type": "image", "mime_type": block["mime_type"]})
        else:
            raise BridgeError("unsupported or unhydrated tool content")
    output = _encoded({"is_error": content["is_error"], "content": projection}).decode("utf-8")
    observation = None
    if has_image:
        source = {"type": "input_text", "text": f"Tool observation for call '{call_id}'; error={content['is_error']}. Source: tool output."}
        observation = {"role": "user", "content": [source] + parts}
    return output, observation


def to_responses(request, cache):
    if (not isinstance(request, dict) or not isinstance(request.get("model"), str)
            or request["model"] not in MODELS):
        raise BridgeError("unsupported model")
    known = {"model", "messages", "temperature", "top_p", "frequency_penalty", "presence_penalty",
             "stop_sequences", "request_timeout_secs", "max_retries", "max_tokens", "tools", "stream", "input_parts"}
    if any(value not in (None, [], {}) for key, value in request.items() if key not in known):
        raise BridgeError("unsupported request field")
    if len(_encoded(request)) > MAX_FRAME_BYTES:
        raise BridgeError("Claw model request is too large")
    if request.get("stream") is not None and request["stream"] is not False:
        raise BridgeError("streaming is unavailable")
    ignored_sampling_fields(request)
    for field in ("frequency_penalty", "presence_penalty", "stop_sequences"):
        if request.get(field) not in (None, []):
            raise BridgeError("unsupported sampling or stop parameter")
    messages = request.get("messages")
    if not isinstance(messages, list):
        raise BridgeError("invalid messages")
    input_parts = request.get("input_parts") or []
    if not isinstance(input_parts, list) or len(input_parts) > 8:
        raise BridgeError("invalid input part count")
    projected_input = [_input_part(part) for part in input_parts]
    last_user = next((index for index in range(len(messages) - 1, -1, -1) if isinstance(messages[index], dict) and messages[index].get("role") == "User"), None)
    if projected_input and last_user is None:
        raise BridgeError("input parts have no original user message")
    inputs, observations = [], []
    pending = {}
    for index, message in enumerate(messages):
        if not isinstance(message, dict):
            raise BridgeError("invalid message")
        role = message.get("role")
        original_content = message.get("content")
        durable_user_parts = None
        if role == "User" and isinstance(original_content, dict):
            if set(original_content) != {"text", "parts"} or not isinstance(original_content["text"], str) or not isinstance(original_content["parts"], list):
                raise BridgeError("invalid persistent user content")
            durable_user_parts = [_input_part(part) for part in original_content["parts"]]
            message = {**message, "content": original_content["text"]}
        if role != "Tool" and (not isinstance(message.get("content"), str) or (message.get("name") and not (role == "Assistant" and message["name"] == "context_summary"))):
            raise BridgeError("invalid or named message")
        calls = message.get("tool_calls")
        if role == "Tool":
            call_id = message.get("tool_call_id")
            if calls or not isinstance(call_id, str) or call_id not in pending:
                raise BridgeError("unmatched function output")
            if message.get("name") not in (None, pending[call_id]):
                raise BridgeError("tool output name does not match its call")
            output, observation = _tool_result(message.get("content"), call_id)
            inputs.append({"type": "function_call_output", "call_id": call_id, "output": output})
            if observation is not None:
                observations.append(observation)
            del pending[call_id]
            if not pending:
                inputs.extend(observations)
                observations.clear()
        elif role == "Assistant" and calls:
            if pending or message.get("tool_call_id") is not None:
                raise BridgeError("incomplete function output history")
            signatures = _calls(calls)
            inputs.extend(cache.replay(signatures, message["content"]))
            pending = {call[0]: call[1] for call in signatures}
        elif role in ("System", "User", "Assistant"):
            if pending or calls or message.get("tool_call_id") is not None:
                raise BridgeError("invalid message history")
            content = message["content"]
            user_parts = durable_user_parts if durable_user_parts is not None else projected_input if index == last_user else None
            if user_parts:
                content = list(user_parts)
                if message["content"] and not any(part == {"type": "input_text", "text": message["content"]} for part in content):
                    content.insert(0, {"type": "input_text", "text": message["content"]})
            inputs.append({"role": role.lower(), "content": content})
        else:
            raise BridgeError("unsupported message role")
    if pending:
        raise BridgeError("incomplete function output history")
    result = {"model": request["model"], "input": inputs, "store": False,
              "reasoning": {"effort": "max"}, "include": ["reasoning.encrypted_content"]}
    if request.get("max_tokens") is not None:
        if type(request["max_tokens"]) is not int or request["max_tokens"] <= 0:
            raise BridgeError("invalid max_tokens")
        result["max_output_tokens"] = request["max_tokens"]
    aliases = {}
    if request.get("tools") is not None:
        if not isinstance(request["tools"], list):
            raise BridgeError("invalid tools")
        result["tools"] = []
        for tool in request["tools"]:
            if not isinstance(tool, dict) or tool.get("type") != "function" or not isinstance(tool.get("function"), dict):
                raise BridgeError("unsupported tool")
            function = tool["function"]
            if (not isinstance(function.get("name"), str) or not function["name"]
                    or not isinstance(function.get("description"), str)
                    or not isinstance(function.get("parameters"), dict)):
                raise BridgeError("invalid tool schema")
            alias = tool_alias(function["name"])
            if alias in aliases:
                raise BridgeError("duplicate tool alias")
            aliases[alias] = function["name"]
            result["tools"].append({"type": "function", "name": alias,
                                    "description": function["description"],
                                    "parameters": function["parameters"], "strict": False})
    if len(_encoded(result)) > MAX_API_BYTES:
        raise BridgeError("model request is too large")
    cache.declare(aliases)
    return result


def ignored_sampling_fields(request):
    ignored = []
    for field in ("temperature", "top_p"):
        value = request.get(field)
        if value is not None:
            if type(value) not in (int, float) or not math.isfinite(value):
                raise BridgeError("invalid sampling parameter")
            ignored.append(field)
    return ignored


def from_responses(response, cache):
    if not isinstance(response, dict) or response.get("status") != "completed" or response.get("error"):
        raise BridgeError("model response failed or was incomplete")
    output = response.get("output")
    if not isinstance(output, list):
        raise BridgeError("invalid model output")
    text, calls = [], []
    for item in output:
        if not isinstance(item, dict):
            raise BridgeError("invalid model output item")
        kind = item.get("type")
        if kind == "reasoning":
            continue
        if kind == "function_call":
            if item.get("status") not in (None, "completed"):
                raise BridgeError("incomplete function call")
            calls.append({"id": item.get("call_id"), "function": {"name": cache.original_name(item.get("name")),
                                                                    "arguments": item.get("arguments")}})
        elif kind == "message":
            if item.get("role") != "assistant" or item.get("status") not in (None, "completed"):
                raise BridgeError("invalid assistant message")
            parts = item.get("content")
            if not isinstance(parts, list):
                raise BridgeError("invalid assistant message content")
            for part in parts:
                if not isinstance(part, dict) or part.get("type") != "output_text" or not isinstance(part.get("text"), str):
                    raise BridgeError("unsupported assistant message content")
                text.append(part["text"])
        else:
            raise BridgeError("unsupported model output item")
    content = "".join(text)
    if not content and not calls:
        raise BridgeError("empty completed model output")
    result = {"content": content if text else None,
              "finish_reason": "tool_calls" if calls else "stop"}
    usage = response.get("usage")
    if usage is not None:
        if (not isinstance(usage, dict) or any(type(usage.get(key)) is not int or not 0 <= usage[key] <= 0xffffffff
                                               for key in ("input_tokens", "output_tokens", "total_tokens"))):
            raise BridgeError("invalid model usage")
        result["usage"] = {"prompt_tokens": usage["input_tokens"], "completion_tokens": usage["output_tokens"],
                           "total_tokens": usage["total_tokens"]}
    if calls:
        signatures = _calls(calls)
        for _call_id, _name, arguments in signatures:
            try:
                json.loads(arguments)
            except ValueError:
                raise BridgeError("invalid function call arguments") from None
        if any(item.get("type") == "reasoning" and not item.get("encrypted_content") for item in output):
            raise BridgeError("encrypted model continuation is unavailable")
        cache.remember(output, signatures, content)
        result["tool_calls"] = calls
    return result


def _request_timeout(request):
    seconds = request.get("request_timeout_secs")
    if seconds is None:
        return 30
    if type(seconds) is not int or seconds <= 0:
        raise BridgeError("invalid model timeout")
    return min(seconds, 30)


class _NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, *_args, **_kwargs):
        return None


def call_openai(request, api_key, cache, opener=None):
    """Make one bounded request; caller owns the key and must not log it."""
    if not isinstance(api_key, str) or not api_key or "\n" in api_key or "\r" in api_key:
        raise BridgeError("API key is unavailable")
    body = _encoded(to_responses(request, cache))
    if len(body) > MAX_API_BYTES:
        raise BridgeError("model request is too large")
    timeout = _request_timeout(request)
    deadline = time.monotonic() + timeout
    outbound = urllib.request.Request(API_URL, data=body, method="POST", headers={
        "Authorization": "Bearer " + api_key, "Content-Type": "application/json", "Accept-Encoding": "identity"})
    if opener is None:
        opener = urllib.request.build_opener(_NoRedirect())
    try:
        with opener.open(outbound, timeout=timeout) as response:
            if response.getcode() != 200:
                raise BridgeError("model API returned a non-success status")
            encoding = response.headers.get("Content-Encoding")
            if encoding is not None and encoding.strip().lower() != "identity":
                raise BridgeError("unsupported model response encoding")
            length = response.headers.get("Content-Length")
            if length is not None and (not length.isdigit() or int(length) > MAX_API_BYTES):
                raise BridgeError("model response is too large or invalid")
            data = response.read(MAX_API_BYTES + 1)
            if len(data) > MAX_API_BYTES or time.monotonic() >= deadline:
                raise BridgeError("model response exceeded its size or time limit")
            if length is not None and len(data) != int(length):
                raise BridgeError("model response was truncated")
    except urllib.error.HTTPError as error:
        raise BridgeError(f"model API returned HTTP {error.code}") from None
    except (urllib.error.URLError, TimeoutError, OSError, http.client.HTTPException):
        raise BridgeError("model API unavailable") from None
    try:
        response = json.loads(data)
    except (ValueError, UnicodeDecodeError):
        raise BridgeError("model API returned invalid JSON") from None
    result = from_responses(response, cache)
    if len(_encoded(result)) > MAX_FRAME_BYTES:
        raise BridgeError("Claw model response is too large")
    return result


def host_relay(reader, writer, api_key, send=call_openai, on_diagnostics=None):
    """Serve one ordered stdio stream. A failure ends this relay instance."""
    cache = OutputCache()
    next_id = 1
    while True:
        line = reader.readline(MAX_FRAME_BYTES + 1025)
        if not line:
            return 0
        if len(line) > MAX_FRAME_BYTES + 1024 or not line.endswith(b"\n"):
            return 1
        try:
            envelope = json.loads(line)
            if (not isinstance(envelope, dict) or type(envelope.get("id")) is not int
                    or envelope["id"] != next_id or not isinstance(envelope.get("request"), dict)):
                return 1
            request = envelope["request"]
            if len(_encoded(request)) > MAX_FRAME_BYTES:
                raise BridgeError("Claw model request is too large")
            timeout = _request_timeout(request)
            diagnostics = {"ignored_sampling_fields": ignored_sampling_fields(request)}
        except (ValueError, UnicodeDecodeError):
            return 1
        result_queue = queue.Queue(maxsize=1)

        def worker():
            try:
                result_queue.put((True, send(request, api_key, cache)))
            except BridgeError as error:
                result_queue.put((False, str(error)))
            except Exception:
                result_queue.put((False, "model exchange failed"))

        threading.Thread(target=worker, daemon=True).start()
        try:
            ok, data = result_queue.get(timeout=timeout)
        except queue.Empty:
            ok, data = False, "model exchange timed out"
        reply = {"id": next_id, "ok": ok, "diagnostics": diagnostics}
        reply["data" if ok else "error"] = data
        try:
            if on_diagnostics is not None:
                on_diagnostics(diagnostics)
            encoded = _encoded(reply)
            if len(encoded) > MAX_FRAME_BYTES + 1024:
                return 1
            writer.write(encoded + b"\n")
            writer.flush()
        except Exception:
            return 1
        if not ok:
            return 1
        next_id += 1


class StdioExchange:
    """Linux relay: one outstanding request on a bounded stdio stream."""

    def __init__(self, read_fd, write_fd):
        self.read_fd = read_fd
        self.write_fd = write_fd
        self.next_id = 1
        self.failed = False
        self.last_diagnostics = None
        os.set_blocking(read_fd, False)
        os.set_blocking(write_fd, False)

    def exchange(self, request):
        if self.failed:
            raise BridgeError("stdio relay is closed")
        deadline = time.monotonic() + _request_timeout(request)
        request_id = self.next_id
        packet = _encoded({"id": request_id, "request": request}) + b"\n"
        if len(packet) > MAX_FRAME_BYTES + 1024:
            self.failed = True
            raise BridgeError("stdio request is too large")
        try:
            offset = 0
            while offset < len(packet):
                remaining = deadline - time.monotonic()
                if remaining <= 0 or not select.select([], [self.write_fd], [], remaining)[1]:
                    raise BridgeError("stdio request timed out")
                try:
                    count = os.write(self.write_fd, packet[offset:offset + 4096])
                except BlockingIOError:
                    continue
                if count <= 0:
                    raise BridgeError("stdio relay closed")
                offset += count
            received = bytearray()
            while b"\n" not in received:
                remaining = deadline - time.monotonic()
                if remaining <= 0 or not select.select([self.read_fd], [], [], remaining)[0]:
                    raise BridgeError("stdio response timed out")
                try:
                    chunk = os.read(self.read_fd, min(4096, MAX_FRAME_BYTES + 1025 - len(received)))
                except BlockingIOError:
                    continue
                if not chunk:
                    raise BridgeError("stdio relay closed")
                received.extend(chunk)
                if len(received) > MAX_FRAME_BYTES + 1024:
                    raise BridgeError("stdio response is too large")
            if not received.endswith(b"\n") or received.count(b"\n") != 1:
                raise BridgeError("stdio response framing mismatch")
            response = json.loads(received)
            if not isinstance(response, dict) or type(response.get("id")) is not int or response["id"] != request_id:
                raise BridgeError("stdio response identity or result mismatch")
            if response.get("ok") is False:
                error = response.get("error")
                if isinstance(error, str) and re.fullmatch(r"model API returned HTTP [1-5][0-9]{2}", error):
                    raise BridgeError(error)
                raise BridgeError("model relay returned an error")
            if response.get("ok") is not True or not isinstance(response.get("data"), dict):
                raise BridgeError("stdio response identity or result mismatch")
            if time.monotonic() >= deadline:
                raise BridgeError("stdio response timed out")
            if len(_encoded(response["data"])) > MAX_FRAME_BYTES:
                raise BridgeError("Claw model response is too large")
            self.last_diagnostics = response.get("diagnostics")
            if _sampling_header(self) is None:
                raise BridgeError("stdio response diagnostics are unavailable")
        except BridgeError:
            self.failed = True
            raise
        except (OSError, ValueError, UnicodeDecodeError) as error:
            self.failed = True
            raise BridgeError("stdio relay failed") from error
        self.next_id += 1
        return response["data"]


def _sampling_header(exchange):
    diagnostics = getattr(exchange, "last_diagnostics", None)
    fields = diagnostics.get("ignored_sampling_fields") if isinstance(diagnostics, dict) else None
    if (not isinstance(fields, list) or any(field not in ("temperature", "top_p") for field in fields)
            or len(set(fields)) != len(fields)):
        return None
    return ",".join(fields)


def _upstream_status_header(error):
    if not isinstance(error, BridgeError):
        return None
    match = re.fullmatch(r"model API returned HTTP ([1-5][0-9]{2})", str(error))
    return match.group(1) if match else None


def serve_local_http(port, exchange):
    """Expose only the fixed loopback endpoint used by the Rust gateway."""
    if type(port) is not int or not 1 <= port <= 65535:
        raise BridgeError("invalid local relay port")

    class Handler(http.server.BaseHTTPRequestHandler):
        def log_message(self, *_args):
            pass

        def do_POST(self):
            try:
                lengths = self.headers.get_all("Content-Length") or []
                length = lengths[0] if len(lengths) == 1 else None
                if (self.path != "/model" or self.headers.get("Transfer-Encoding") is not None
                        or length is None or not length.isdigit() or not 0 < int(length) <= MAX_FRAME_BYTES):
                    raise BridgeError("invalid local request")
                self.connection.settimeout(30)
                body = self.rfile.read(int(length))
                if len(body) != int(length):
                    raise BridgeError("incomplete local request")
                request = json.loads(body)
                if not isinstance(request, dict):
                    raise BridgeError("invalid local request")
                result = _encoded(exchange.exchange(request))
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(result)))
                sampling = _sampling_header(exchange)
                if sampling is not None:
                    self.send_header("X-FSQ-Ignored-Sampling-Fields", sampling)
                self.end_headers()
                self.wfile.write(result)
            except (OSError, ValueError, UnicodeDecodeError) as error:
                exchange.failed = True
                try:
                    body = b'{"error":"model relay unavailable"}'
                    self.send_response(502)
                    self.send_header("Content-Type", "application/json")
                    self.send_header("Content-Length", str(len(body)))
                    status = _upstream_status_header(error)
                    if status is not None:
                        self.send_header("X-FSQ-Upstream-Status", status)
                    self.end_headers()
                    self.wfile.write(body)
                except OSError:
                    pass

    with http.server.HTTPServer(("127.0.0.1", port), Handler) as server:
        while not exchange.failed:
            server.handle_request()
    return 1


def main(argv):
    if len(argv) != 2 or argv[0] != "serve-local" or not argv[1].isdigit():
        raise BridgeError("usage: openai_bridge.py serve-local PORT")
    return serve_local_http(int(argv[1]), StdioExchange(sys.stdin.fileno(), sys.stdout.fileno()))


if __name__ == "__main__":
    try:
        sys.exit(main(sys.argv[1:]))
    except (BridgeError, OSError):
        sys.exit(1)
