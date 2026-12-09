import base64
import io
import json
import pathlib
import sys
import threading
import unittest
from unittest.mock import patch


sys.path.insert(0, str(pathlib.Path(__file__).resolve().parents[1]))
import openai_bridge as bridge


def request(messages=None):
    return {"model": "gpt-6.1-sol", "messages": messages if messages is not None else [
        {"role": "System", "content": "Use the tool."}, {"role": "User", "content": "Check."}],
        "max_tokens": 4096, "stream": False, "tools": [{"type": "function", "function": {
            "name": "microduck_health", "description": "Read status", "parameters": {
                "type": "object", "properties": {}, "additionalProperties": False}}}]}


def tool_output():
    return [{"type": "reasoning", "id": "rs-test", "summary": [], "encrypted_content": "opaque-test"},
            {"type": "function_call", "id": "fc-test", "call_id": "call-test", "name": "microduck__health",
             "arguments": "{}", "status": "completed"}]


def declared_cache():
    cache = bridge.OutputCache()
    bridge.to_responses(request(), cache)
    return cache


class ConversionTests(unittest.TestCase):
    def test_persistent_user_media_keeps_each_request_image_and_never_enters_tool_output(self):
        original=request([
            {"role":"User","content":{"text":"first","parts":[{"type":"image_base64","media_type":"image/png","data":"AQI=","detail":"low"}]}},
            {"role":"Assistant","content":"saved observation"},
            {"role":"User","content":{"text":"second","parts":[{"type":"image_base64","media_type":"image/png","data":"BA==","detail":"high"}]}},
        ])
        before=json.dumps(original,sort_keys=True)
        result=bridge.to_responses(original,bridge.OutputCache())["input"]
        self.assertEqual(result[0]["content"][0],{"type":"input_text","text":"first"})
        self.assertEqual(result[0]["content"][1]["image_url"],"data:image/png;base64,AQI=")
        self.assertEqual(result[2]["content"][1]["image_url"],"data:image/png;base64,BA==")
        self.assertEqual(json.dumps(original,sort_keys=True),before)
        original["messages"][0]["content"]["parts"]=[{"type":"image_ref","reference":{"id":"unhydrated"}}]
        with self.assertRaises(bridge.BridgeError): bridge.to_responses(original,bridge.OutputCache())
    def test_media_results_keep_atomic_calls_error_order_and_original_user_attachments(self):
        cache = declared_cache()
        outputs = tool_output()
        outputs.append({**outputs[1], "id": "fc-two", "call_id": "call-two"})
        reply = bridge.from_responses({"status": "completed", "output": outputs}, cache)
        history = request()["messages"] + [
            {"role": "Assistant", "content": "", "tool_calls": reply["tool_calls"]},
            {"role": "Tool", "name": "microduck_health", "tool_call_id": "call-test", "content": {
                "is_error": True, "content": [{"type": "text", "text": "before"},
                    {"type": "binary", "mime_type": "image/png", "data": "AQI="},
                    {"type": "json", "value": {"observed": False}}]}},
            {"role": "Tool", "tool_call_id": "call-two", "content": "second result"},
        ]
        original = request(history)
        original["input_parts"] = [{"type": "text", "text": "Check."},
            {"type": "image_base64", "media_type": "image/png", "data": "BA==", "detail": "high"}]
        before = json.dumps(original, sort_keys=True)
        converted = bridge.to_responses(original, cache)["input"]
        self.assertEqual(converted[1]["content"], [{"type": "input_text", "text": "Check."},
            {"type": "input_image", "image_url": "data:image/png;base64,BA==", "detail": "high"}])
        self.assertEqual([item["type"] for item in converted[5:7]], ["function_call_output", "function_call_output"])
        self.assertTrue(json.loads(converted[5]["output"])["is_error"])
        observation = converted[7]
        self.assertEqual(observation["role"], "user")
        self.assertIn("call-test", observation["content"][0]["text"])
        self.assertEqual([part["type"] for part in observation["content"][1:]], ["input_text", "input_image", "input_text"])
        self.assertEqual(observation["content"][2]["detail"], "low")
        self.assertEqual(json.dumps(original, sort_keys=True), before)

    def test_media_rejects_bad_encoding_mime_unhydrated_refs_and_wrong_call_source(self):
        for block in [{"type": "binary", "mime_type": "text/html", "data": "AQI="},
                      {"type": "binary", "mime_type": "image/png", "data": "AR=="},
                      {"type": "binary", "mime_type": "image/png", "data": "AQI"},
                      {"type": "media", "reference": {"id": "untrusted"}}]:
            with self.subTest(block=block), self.assertRaises(bridge.BridgeError):
                bridge._tool_result({"is_error": False, "content": [block]}, "call-test")
        cache = declared_cache()
        reply = bridge.from_responses({"status": "completed", "output": tool_output()}, cache)
        history = [{"role": "Assistant", "content": "", "tool_calls": reply["tool_calls"]},
            {"role": "Tool", "name": "another_tool", "tool_call_id": "call-test", "content": "result"}]
        with self.assertRaisesRegex(bridge.BridgeError, "name does not match"):
            bridge.to_responses(request(history), cache)
        with self.assertRaisesRegex(bridge.BridgeError, "original user"):
            bridge.to_responses({**request([]), "input_parts": [{"type": "text", "text": "orphan"}]}, cache)

    def test_media_checks_actual_neutral_and_api_json_byte_limits(self):
        original = {**request(), "input_parts": [{"type": "image_base64", "media_type": "image/png", "data": "AQI="}]}
        original["messages"][-1]["content"] = ""
        overhead = len(bridge._encoded(original))
        for delta in (-1, 0, 1):
            with self.subTest(layer="neutral", delta=delta):
                original["messages"][-1]["content"] = "x" * (bridge.MAX_FRAME_BYTES + delta - overhead)
                self.assertEqual(len(bridge._encoded(original)), bridge.MAX_FRAME_BYTES + delta)
                if delta > 0:
                    with self.assertRaisesRegex(bridge.BridgeError, "Claw model request is too large"):
                        bridge.to_responses(original, bridge.OutputCache())
                else:
                    converted = bridge.to_responses(original, bridge.OutputCache())
                    self.assertEqual(converted["input"][-1]["content"][-1]["type"], "input_image")

        output = tool_output()
        cache = declared_cache()
        reply = bridge.from_responses({"status": "completed", "output": output}, cache)
        history = request(request()["messages"] + [
            {"role": "Assistant", "content": "", "tool_calls": reply["tool_calls"]},
            {"role": "Tool", "tool_call_id": "call-test", "content": "healthy"}])
        overhead = len(bridge._encoded(bridge.to_responses(history, cache)))
        for delta in (-1, 0, 1):
            with self.subTest(layer="api", delta=delta):
                candidate = json.loads(json.dumps(output))
                candidate[0]["encrypted_content"] += "x" * (bridge.MAX_API_BYTES + delta - overhead)
                cache = declared_cache()
                bridge.from_responses({"status": "completed", "output": candidate}, cache)
                self.assertLess(len(bridge._encoded(history)), bridge.MAX_FRAME_BYTES)
                if delta > 0:
                    with self.assertRaisesRegex(bridge.BridgeError, "model request is too large"):
                        bridge.to_responses(history, cache)
                else:
                    converted = bridge.to_responses(history, cache)
                    self.assertEqual(len(bridge._encoded(converted)), bridge.MAX_API_BYTES + delta)
                    self.assertEqual(converted["input"][-1]["call_id"], "call-test")

    def test_request_keeps_model_token_limit_and_tool_schema(self):
        original = request()
        result = bridge.to_responses(original, bridge.OutputCache())
        self.assertEqual(result["model"], "gpt-6.1-sol")
        self.assertFalse(result["store"])
        self.assertEqual(result["reasoning"], {"effort": "max"})
        self.assertEqual(result["include"], ["reasoning.encrypted_content"])
        self.assertEqual(result["max_output_tokens"], 4096)
        self.assertEqual(result["input"], [{"role": "system", "content": "Use the tool."},
                                           {"role": "user", "content": "Check."}])
        self.assertEqual(result["tools"], [{"type": "function", "name": "microduck__health",
            "description": "Read status", "parameters": original["tools"][0]["function"]["parameters"],
            "strict": False}])

    def test_sampling_fields_are_omitted_and_reported_without_values(self):
        original = {**request(), "temperature": 0.7, "top_p": 0.9}
        result = bridge.to_responses(original, bridge.OutputCache())
        self.assertNotIn("temperature", result)
        self.assertNotIn("top_p", result)
        self.assertEqual(bridge.ignored_sampling_fields(original), ["temperature", "top_p"])

    def test_dotted_name_is_restored_but_raw_output_is_replayed(self):
        original = request()
        original["tools"][0]["function"]["name"] = "robot.health"
        cache = bridge.OutputCache()
        converted = bridge.to_responses(original, cache)
        self.assertEqual(converted["tools"][0]["name"], "robot_x2ehealth")
        output = tool_output()
        output[1]["name"] = "robot_x2ehealth"
        result = bridge.from_responses({"status": "completed", "output": output}, cache)
        self.assertEqual(result["tool_calls"][0]["function"]["name"], "robot.health")
        self.assertEqual(result["tool_calls"][0]["function"]["arguments"], "{}")
        self.assertEqual(result["tool_calls"][0]["id"], "call-test")
        history = original["messages"] + [{"role": "Assistant", "content": "", "tool_calls": result["tool_calls"]},
            {"role": "Tool", "content": "healthy", "tool_call_id": "call-test"}]
        continuation = bridge.to_responses({**original, "messages": history}, cache)
        self.assertEqual(continuation["input"][2:], output + [
            {"type": "function_call_output", "call_id": "call-test", "output": "healthy"}])

    def test_alias_is_injective_bounded_and_requires_current_declaration(self):
        self.assertEqual(bridge.tool_alias("robot.health"), "robot_x2ehealth")
        self.assertEqual(bridge.tool_alias("robot_x2ehealth"), "robot__x2ehealth")
        self.assertEqual(bridge.tool_alias("医疗"), "_xe5_x8c_xbb_xe7_x96_x97")
        self.assertEqual(bridge.tool_alias("a" * 64), "a" * 64)
        with self.assertRaisesRegex(bridge.BridgeError, "64 bytes"):
            bridge.tool_alias("a" * 65)
        duplicate = request()
        duplicate["tools"].append(duplicate["tools"][0])
        with self.assertRaisesRegex(bridge.BridgeError, "duplicate"):
            bridge.to_responses(duplicate, bridge.OutputCache())
        cache = declared_cache()
        unknown = tool_output()
        unknown[1]["name"] = "robot_x2ehealth"
        with self.assertRaisesRegex(bridge.BridgeError, "undeclared"):
            bridge.from_responses({"status": "completed", "output": unknown}, cache)
        original = request()
        original["tools"][0]["function"]["name"] = "robot.health"
        bridge.to_responses(original, cache)
        with self.assertRaisesRegex(bridge.BridgeError, "undeclared"):
            bridge.from_responses({"status": "completed", "output": tool_output()}, cache)

    def test_tool_continuation_replays_opaque_items_and_original_id(self):
        cache = declared_cache()
        output = tool_output()
        reply = bridge.from_responses({"status": "completed", "output": output,
            "usage": {"input_tokens": 12, "output_tokens": 8, "total_tokens": 20}}, cache)
        self.assertEqual(reply["tool_calls"][0]["id"], "call-test")
        self.assertEqual(reply["usage"], {"prompt_tokens": 12, "completion_tokens": 8, "total_tokens": 20})
        history = request()["messages"] + [{"role": "Assistant", "content": "", "tool_calls": reply["tool_calls"]},
            {"role": "Tool", "content": "healthy", "tool_call_id": "call-test"}]
        converted = bridge.to_responses(request(history), cache)
        self.assertEqual(converted["input"][2:], output + [
            {"type": "function_call_output", "call_id": "call-test", "output": "healthy"}])

    def test_missing_or_changed_continuation_fails(self):
        cache = declared_cache()
        reply = bridge.from_responses({"status": "completed", "output": tool_output()}, cache)
        history = [{"role": "Assistant", "content": "", "tool_calls": reply["tool_calls"]},
                   {"role": "Tool", "content": "healthy", "tool_call_id": "call-test"}]
        with self.assertRaisesRegex(bridge.BridgeError, "unavailable"):
            bridge.to_responses(request(history), bridge.OutputCache())
        changed = [{**history[0], "tool_calls": [{"id": "call-test", "function": {
            "name": "microduck_health", "arguments": '{"changed":true}'}}]}, history[1]]
        with self.assertRaisesRegex(bridge.BridgeError, "mismatched"):
            bridge.to_responses(request(changed), cache)
        with self.assertRaisesRegex(bridge.BridgeError, "unmatched"):
            bridge.to_responses(request([history[0], {**history[1], "tool_call_id": "call-other"}]), cache)

    def test_incomplete_refusal_and_invalid_parameters_fail(self):
        partial = {"type": "message", "role": "assistant", "status": "incomplete",
                   "content": [{"type": "output_text", "text": "unfinished plan"}]}
        for reply in ({"status": "incomplete", "output": []},
                      {"status": "incomplete", "output": [partial],
                       "incomplete_details": {"reason": "max_output_tokens"}},
                      {"status": "incomplete", "output": tool_output(),
                       "incomplete_details": {"reason": "max_output_tokens"}},
                      {"status": "failed", "output": []},
                      {"status": "completed", "output": [{"type": "message", "role": "assistant",
                          "content": [{"type": "refusal", "refusal": "no"}]}]},
                      {"status": "completed", "output": []}):
            cache = declared_cache()
            with self.subTest(reply=reply), self.assertRaises(bridge.BridgeError):
                bridge.from_responses(reply, cache)
            self.assertEqual(cache._by_id, {})
            self.assertEqual(cache._item_count, 0)
            self.assertEqual(cache._bytes, 0)
        for change in ({"model": "other"}, {"max_tokens": 0}, {"stream": True},
                       {"input_parts": [{"type": "image"}]}, {"temperature": "bad"},
                       {"presence_penalty": 0.1}, {"new_unhandled_option": "value"}):
            with self.subTest(change=change), self.assertRaises(bridge.BridgeError):
                bridge.to_responses({**request(), **change}, bridge.OutputCache())

    def test_cache_rejects_conflicts_missing_reasoning_and_limit(self):
        cache = declared_cache()
        result = {"status": "completed", "output": tool_output()}
        bridge.from_responses(result, cache)
        with self.assertRaisesRegex(bridge.BridgeError, "already exists"):
            bridge.from_responses(result, cache)
        incomplete = tool_output()
        del incomplete[0]["encrypted_content"]
        with self.assertRaisesRegex(bridge.BridgeError, "unavailable"):
            bridge.from_responses({"status": "completed", "output": incomplete}, declared_cache())
        invalid = tool_output()
        invalid[1]["arguments"] = "{"
        with self.assertRaisesRegex(bridge.BridgeError, "arguments"):
            bridge.from_responses({"status": "completed", "output": invalid}, declared_cache())
        with patch.object(bridge, "MAX_OUTPUT_ITEMS", 1):
            with self.assertRaisesRegex(bridge.BridgeError, "full"):
                bridge.from_responses(result, declared_cache())

    def test_completed_text_is_preserved(self):
        reply = bridge.from_responses({"status": "completed", "output": [{"type": "message", "role": "assistant",
            "status": "completed", "content": [{"type": "output_text", "text": "Hello"},
                                                {"type": "output_text", "text": " world"}]}]}, bridge.OutputCache())
        self.assertEqual(reply, {"content": "Hello world", "finish_reason": "stop"})


class RelayTests(unittest.TestCase):
    camera_fixture = pathlib.Path(__file__).resolve().parents[3] / "tests/fixtures/embodied/camera-320-gray.png"

    def test_http_headers_only_expose_safe_diagnostics(self):
        exchange = type("Exchange", (), {"last_diagnostics": {"ignored_sampling_fields": ["temperature"]}})()
        self.assertEqual(bridge._sampling_header(exchange), "temperature")
        exchange.last_diagnostics = {"ignored_sampling_fields": ["temperature\r\nInjected: secret"]}
        self.assertIsNone(bridge._sampling_header(exchange))
        self.assertEqual(bridge._upstream_status_header(bridge.BridgeError("model API returned HTTP 400")), "400")
        self.assertIsNone(bridge._upstream_status_header(bridge.BridgeError("model API returned HTTP 400 secret")))
        self.assertIsNone(bridge._upstream_status_header(ValueError("model API returned HTTP 400")))

    def test_default_opener_uses_standard_proxy_handler_and_disables_redirects(self):
        class Response:
            headers = {}
            def __enter__(self):
                return self
            def __exit__(self, *_args):
                return None
            def getcode(self):
                return 200
            def read(self, _limit):
                return json.dumps({"status": "completed", "output": [{"type": "message", "role": "assistant",
                    "content": [{"type": "output_text", "text": "OK"}]}]}).encode()

        real_builder = bridge.urllib.request.build_opener
        constructed = []
        def build(*handlers):
            opener = real_builder(*handlers)
            constructed.append((handlers, opener))
            return opener
        with patch.object(bridge.os, "environ", bridge.os.environ | {"https_proxy": "http://127.0.0.1:9"}), \
                patch.object(bridge.urllib.request, "build_opener", side_effect=build), \
                patch.object(bridge.urllib.request.OpenerDirector, "open", return_value=Response()):
            self.assertEqual(bridge.call_openai(request(), "synthetic-key", bridge.OutputCache())["content"], "OK")
        handlers, opener = constructed[0]
        self.assertEqual(len(handlers), 1)
        self.assertIsInstance(handlers[0], bridge._NoRedirect)
        self.assertTrue(any(isinstance(handler, bridge.urllib.request.ProxyHandler) for handler in opener.handlers))
        self.assertIsNone(handlers[0].redirect_request(None, None, None, None, None, None))

    def test_openai_request_uses_fixed_endpoint_and_bounded_response(self):
        class Response:
            headers = {}
            def __enter__(self):
                return self
            def __exit__(self, *_args):
                return None
            def getcode(self):
                return 200
            def read(self, _limit):
                return json.dumps({"status": "completed", "output": [{"type": "message", "role": "assistant",
                    "content": [{"type": "output_text", "text": "OK"}]}]}).encode()

        class Opener:
            calls = 0
            def open(self, outbound, timeout):
                self.calls += 1
                self.outbound, self.timeout = outbound, timeout
                return Response()

        opener = Opener()
        result = bridge.call_openai({**request(), "temperature": 0.7}, "synthetic-key", bridge.OutputCache(), opener)
        self.assertEqual(result["content"], "OK")
        self.assertEqual(opener.outbound.full_url, bridge.API_URL)
        self.assertEqual(opener.timeout, 30)
        payload = json.loads(opener.outbound.data)
        self.assertNotIn("temperature", payload)
        self.assertEqual(payload["max_output_tokens"], 4096)
        self.assertEqual(opener.calls, 1)

        frame = self.camera_fixture.read_bytes()
        self.assertTrue(frame.startswith(b"\x89PNG\r\n\x1a\n"))
        encoded = base64.b64encode(frame).decode("ascii")
        for source in ("user", "tool"):
            for max_tokens in (512, 4096):
                with self.subTest(source=source, max_tokens=max_tokens):
                    original, cache = request(), declared_cache()
                    original["max_tokens"] = max_tokens
                    if source == "user":
                        original["messages"][-1]["content"] = {"text": "检查图像", "parts": [
                            {"type": "image_base64", "media_type": "image/png", "data": encoded, "detail": "low"}]}
                    else:
                        reply = bridge.from_responses({"status": "completed", "output": tool_output()}, cache)
                        original["messages"] += [
                            {"role": "Assistant", "content": "", "tool_calls": reply["tool_calls"]},
                            {"role": "Tool", "tool_call_id": "call-test", "content": {"is_error": False,
                                "content": [{"type": "binary", "mime_type": "image/png", "data": encoded}]}}]
                    before = bridge._encoded(original)
                    self.assertLessEqual(len(before), bridge.MAX_FRAME_BYTES)
                    opener = Opener()
                    result = bridge.call_openai(original, "synthetic-key", cache, opener)
                    self.assertEqual(opener.calls, 1)
                    self.assertEqual(result["content"], "OK")
                    self.assertEqual(bridge._encoded(original), before)
                    self.assertLessEqual(len(opener.outbound.data), bridge.MAX_API_BYTES)
                    payload = json.loads(opener.outbound.data)
                    self.assertEqual(payload["max_output_tokens"], max_tokens)
                    self.assertEqual(payload["model"], original["model"])
                    observation = payload["input"][-1]
                    self.assertEqual(observation["role"], "user")
                    images = [part for part in observation["content"] if part["type"] == "input_image"]
                    self.assertEqual(len(images), 1)
                    self.assertEqual(images[0]["detail"], "low")
                    header, data = images[0]["image_url"].split(",", 1)
                    self.assertEqual(header, "data:image/png;base64")
                    self.assertEqual(base64.b64decode(data, validate=True), frame)
                    if source == "tool":
                        self.assertEqual(payload["input"][-2]["call_id"], "call-test")
                        self.assertIn("Tool observation for call 'call-test'", observation["content"][0]["text"])
                    else:
                        self.assertEqual(observation["content"][0], {"type": "input_text", "text": "检查图像"})

        class Large(Response):
            headers = {"Content-Length": str(bridge.MAX_API_BYTES + 1)}
            def read(self, _limit):
                raise AssertionError("oversized body must not be read")

        class LargeOpener:
            def open(self, _request, timeout):
                return Large()

        with self.assertRaisesRegex(bridge.BridgeError, "too large"):
            bridge.call_openai(request(), "synthetic-key", bridge.OutputCache(), LargeOpener())

        class Truncated(Response):
            headers = {"Content-Length": "1000"}

        class TruncatedOpener:
            def open(self, _request, timeout):
                return Truncated()

        with self.assertRaisesRegex(bridge.BridgeError, "truncated"):
            bridge.call_openai(request(), "synthetic-key", bridge.OutputCache(), TruncatedOpener())

    def test_host_stdio_reports_ignored_fields_and_preserves_ids(self):
        messages = [{"id": 1, "request": {**request(), "temperature": 0.7}},
                    {"id": 2, "request": request()}]
        reader = io.BytesIO(b"".join(json.dumps(item).encode() + b"\n" for item in messages))
        writer, diagnostics = io.BytesIO(), []
        calls = []
        def send(value, key, _cache):
            calls.append(value)
            self.assertEqual(key, "synthetic-key")
            return {"content": "OK", "finish_reason": "stop"}
        self.assertEqual(bridge.host_relay(reader, writer, "synthetic-key", send, diagnostics.append), 0)
        self.assertEqual(len(calls), 2)
        results = [json.loads(line) for line in writer.getvalue().splitlines()]
        self.assertEqual([item["id"] for item in results], [1, 2])
        self.assertEqual(diagnostics, [{"ignored_sampling_fields": ["temperature"]},
                                       {"ignored_sampling_fields": []}])
        self.assertNotIn(b"synthetic-key", writer.getvalue())

    def test_host_stdio_stops_on_first_error_or_wrong_id(self):
        messages = [{"id": 1, "request": request()}, {"id": 2, "request": request()}]
        reader = io.BytesIO(b"".join(json.dumps(item).encode() + b"\n" for item in messages))
        writer, calls = io.BytesIO(), []
        def fail(value, _key, _cache):
            calls.append(value)
            raise bridge.BridgeError("model API unavailable")
        self.assertEqual(bridge.host_relay(reader, writer, "synthetic-key", fail), 1)
        self.assertEqual(len(calls), 1)
        reply = json.loads(writer.getvalue())
        self.assertFalse(reply["ok"])
        self.assertEqual(reply["id"], 1)
        self.assertNotIn(b"synthetic-key", writer.getvalue())
        reader = io.BytesIO(json.dumps({"id": 2, "request": request()}).encode() + b"\n")
        self.assertEqual(bridge.host_relay(reader, io.BytesIO(), "synthetic-key", fail), 1)
        self.assertEqual(len(calls), 1)

        for layer in ("neutral", "envelope"):
            for delta in (-1, 0, 1):
                with self.subTest(layer=layer, delta=delta):
                    original = request()
                    original["messages"][-1]["content"] = ""
                    if layer == "neutral":
                        overhead = len(bridge._encoded(original))
                        original["messages"][-1]["content"] = "x" * (bridge.MAX_FRAME_BYTES + delta - overhead)
                    frame = bridge._encoded({"id": 1, "request": original})
                    if layer == "envelope":
                        frame += b" " * (bridge.MAX_FRAME_BYTES + 1024 + delta - len(frame) - 1)
                    frame += b"\n"
                    seen, writer = [], io.BytesIO()
                    def send(value, _key, _cache):
                        seen.append(value)
                        return {"content": "OK", "finish_reason": "stop"}
                    result = bridge.host_relay(io.BytesIO(frame), writer, "synthetic-key", send)
                    self.assertEqual(result, int(delta > 0))
                    self.assertEqual(len(seen), int(delta <= 0))
                    if delta <= 0:
                        self.assertEqual(json.loads(writer.getvalue())["data"]["content"], "OK")
                    else:
                        self.assertEqual(writer.getvalue(), b"")
                        fresh = bridge._encoded({"id": 1, "request": request()}) + b"\n"
                        self.assertEqual(bridge.host_relay(io.BytesIO(fresh), writer, "synthetic-key", send), 0)
                        self.assertEqual(len(seen), 1)

    def test_host_timeout_ends_relay_before_late_result(self):
        release = threading.Event()
        reader = io.BytesIO(json.dumps({"id": 1, "request": request()}).encode() + b"\n")
        writer = io.BytesIO()
        def slow(_value, _key, _cache):
            release.wait(1)
            return {"content": "late"}
        try:
            with patch.object(bridge, "_request_timeout", return_value=0.01):
                self.assertEqual(bridge.host_relay(reader, writer, "synthetic-key", slow), 1)
        finally:
            release.set()
        self.assertEqual(json.loads(writer.getvalue())["error"], "model exchange timed out")
        self.assertNotIn(b"late", writer.getvalue())

    def test_stdio_mismatch_and_eof_permanently_close_exchange(self):
        def ready(readers, writers, _errors, _timeout):
            return (readers, writers, [])
        for reply in (b'{"id":2,"ok":true,"data":{}}\n', b""):
            with self.subTest(reply=reply), patch.object(bridge.os, "set_blocking"), \
                    patch.object(bridge.select, "select", side_effect=ready), \
                    patch.object(bridge.os, "write", side_effect=lambda _fd, data: len(data)), \
                    patch.object(bridge.os, "read", return_value=reply):
                exchange = bridge.StdioExchange(10, 11)
                with self.assertRaises(bridge.BridgeError):
                    exchange.exchange(request())
                self.assertTrue(exchange.failed)
                with self.assertRaisesRegex(bridge.BridgeError, "closed"):
                    exchange.exchange(request())

    def test_stdio_preserves_only_valid_diagnostics_and_safe_upstream_status(self):
        def ready(readers, writers, _errors, _timeout):
            return (readers, writers, [])
        packets = [
            (b'{"id":1,"ok":true,"data":{"content":"ok"},"diagnostics":{"ignored_sampling_fields":["temperature"]}}\n',
             None),
            (b'{"id":1,"ok":false,"error":"model API returned HTTP 400"}\n', "model API returned HTTP 400"),
        ]
        for packet, expected_error in packets:
            with self.subTest(expected_error=expected_error), patch.object(bridge.os, "set_blocking"), \
                    patch.object(bridge.select, "select", side_effect=ready), \
                    patch.object(bridge.os, "write", side_effect=lambda _fd, data: len(data)), \
                    patch.object(bridge.os, "read", return_value=packet):
                exchange = bridge.StdioExchange(10, 11)
                if expected_error:
                    with self.assertRaisesRegex(bridge.BridgeError, expected_error):
                        exchange.exchange(request())
                    self.assertTrue(exchange.failed)
                else:
                    self.assertEqual(exchange.exchange(request()), {"content": "ok"})
                    self.assertEqual(bridge._sampling_header(exchange), "temperature")


if __name__ == "__main__":
    unittest.main()
