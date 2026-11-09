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
        for reply in ({"status": "incomplete", "output": []}, {"status": "failed", "output": []},
                      {"status": "completed", "output": [{"type": "message", "role": "assistant",
                          "content": [{"type": "refusal", "refusal": "no"}]}]},
                      {"status": "completed", "output": []}):
            with self.subTest(reply=reply), self.assertRaises(bridge.BridgeError):
                bridge.from_responses(reply, bridge.OutputCache())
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
        with patch.dict(bridge.os.environ, {"https_proxy": "http://127.0.0.1:9"}), \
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
            def open(self, outbound, timeout):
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
