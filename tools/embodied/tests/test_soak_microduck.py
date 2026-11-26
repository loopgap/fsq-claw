import unittest
import argparse
import contextlib
import io
import itertools
import json
import os
from pathlib import Path
import sqlite3
import sys
import tempfile
from types import SimpleNamespace
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from soak_microduck import db_rows, health_run, percentile, positive_seconds, prestarted_pids, process_sample, run
from smoke_gateway import final_assistant_text, run as smoke_run, verify_health, verify_user_input

TEMP_ROOT = Path(__file__).resolve().parents[3] / '.tmp'


class PercentileTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        TEMP_ROOT.mkdir(exist_ok=True)

    def test_seconds_must_be_finite_and_positive(self):
        for value in ('nan', 'inf', '-inf', '0', '-1'):
            with self.subTest(value=value), self.assertRaises(argparse.ArgumentTypeError):
                positive_seconds(value)
        self.assertEqual(positive_seconds('1.5'), 1.5)

    def test_nearest_rank(self):
        self.assertIsNone(percentile([], 95))
        self.assertEqual(percentile([4, 1, 3, 2], 50), 2)
        self.assertEqual(percentile([4, 1, 3, 2], 99), 4)

    @unittest.skipUnless(sys.platform.startswith('linux'), 'requires Linux /proc')
    def test_process_sample_reads_real_process_resources(self):
        sample = process_sample(os.getpid())
        self.assertGreater(sample['rss_bytes'], 0)
        self.assertGreaterEqual(sample['threads'], 1)
        self.assertGreaterEqual(sample['cpu_seconds'], 0)

    def test_health_run_rejects_wrong_replay(self):
        replies = [
            {'thread_id': 't', 'snapshot_fingerprint': 'f'},
            {'run_id': 'r'},
            {'state': 'completed_pending_ack', 'messages': [{'role': 'Assistant', 'content': '{"healthy":true,"degraded":false,"reason":null}'}]},
            {},
            {'run_id': 'different', 'replay': True},
        ]
        with patch('soak_microduck.http', side_effect=replies):
            with self.assertRaises(AssertionError):
                health_run(18585, False)

    def test_health_run_records_confirmed_replay(self):
        replies = [
            {'thread_id': 't', 'snapshot_fingerprint': 'f'},
            {'run_id': 'r'},
            {'state': 'completed_pending_ack', 'messages': [{'role': 'Assistant', 'content': '{"healthy":true,"degraded":false,"reason":null}'}]},
            {},
            {'run_id': 'r', 'replay': True},
        ]
        with patch('soak_microduck.http', side_effect=replies):
            _, checks = health_run(18585, False)
        self.assertEqual(checks['run_id'], 'r')
        self.assertTrue(checks['replay'])

    def test_health_run_records_separate_phases(self):
        replies = [
            {'thread_id': 't', 'snapshot_fingerprint': 'f'},
            {'run_id': 'r'},
            {'state': 'completed_pending_ack', 'messages': [{'role': 'Assistant', 'content': '{"healthy":true,"degraded":false,"reason":null}'}]},
            {},
            {'run_id': 'r', 'replay': True},
        ]
        context = {}
        with patch('soak_microduck.http', side_effect=replies), patch('soak_microduck.time.monotonic', side_effect=[1, 1.2, 1.21, 1.4, 1.45, 1.5, 1.8]):
            total, checks = health_run(18585, False, context)
        self.assertAlmostEqual(total, 0.8)
        for phase, expected in {'submit': 0.2, 'terminal': 0.2, 'ack': 0.05, 'replay': 0.3}.items():
            self.assertAlmostEqual(checks['timing_seconds'][phase], expected)
        self.assertEqual(context['phase'], 'complete')
        self.assertEqual(context['run_id'], 'r')

    def test_normal_health_must_be_healthy(self):
        content = json.dumps({'healthy': False, 'degraded': True, 'reason': 'low frequency'})
        with self.assertRaises(AssertionError):
            verify_health(content, False)

    def test_completion_requires_nonempty_assistant_and_no_terminal_error(self):
        snapshot = {'state': 'completed_pending_ack', 'messages': [{'role': 'Assistant', 'content': 'answer'}]}
        self.assertEqual(final_assistant_text(snapshot), 'answer')
        for invalid in [dict(snapshot, state='failed'), dict(snapshot, error={'code': 'provider'}),
                        dict(snapshot, messages=[]),
                        dict(snapshot, messages=[{'role': 'Tool', 'content': 'answer'}]),
                        dict(snapshot, messages=[{'role': 'Assistant', 'content': ''}]),
                        dict(snapshot, messages=[{'role': 'Assistant', 'content': ' \n'}])]:
            with self.subTest(snapshot=invalid), self.assertRaises(AssertionError):
                final_assistant_text(invalid)

    def test_smoke_compares_sse_with_snapshot(self):
        def response(value, headers=None):
            stream = io.BytesIO(value)
            stream.headers = headers or {}
            stream.status = 200
            return stream

        identity = {'run_id': 'r', 'request_id': 'test-fixture', 'thread_id': 't',
                    'trace_id': 'trace', 'snapshot_fingerprint': 'f'}
        events = [dict(identity, state='running', sequence=1),
                  dict(identity, state='completed_pending_ack', sequence=2)]
        snapshot = dict(identity, state='completed_pending_ack', sequence=2, messages=[{'role': 'Assistant', 'content': 'ok'}])

        def invoke(event_rows, final_snapshot, replay=None, acknowledged=None):
            payload = b''.join(b'data: ' + json.dumps(event).encode() + b'\n' for event in event_rows)
            replies = [response(b'{"run_id":"r"}'), response(json.dumps(identity).encode()),
                       response(payload, {'Content-Type': 'text/event-stream'}),
                       response(json.dumps(final_snapshot).encode()), response(b'{}'),
                       response(json.dumps(acknowledged or dict(snapshot, state='completed')).encode()),
                       response(json.dumps(replay or {'run_id': 'r', 'replay': True}).encode())]
            with patch('smoke_gateway.runtime', return_value={'thread_id': 't', 'snapshot_fingerprint': 'f'}), \
                 patch('smoke_gateway.uuid.uuid4', return_value=SimpleNamespace(hex='fixture')), \
                 patch('smoke_gateway.http', side_effect=replies), contextlib.redirect_stdout(io.StringIO()):
                return smoke_run('test', lambda content: self.assertEqual(content, 'ok'), 18586)

        command, run_id = invoke(events, snapshot)
        self.assertEqual(command['user_message'], 'test')
        self.assertEqual(run_id, 'r')
        for key in identity:
            with self.subTest(snapshot_identity=key), self.assertRaises(AssertionError):
                invoke(events, dict(snapshot, **{key: 'different'}))
            with self.subTest(event_identity=key), self.assertRaises(AssertionError):
                invoke([dict(events[0], **{key: 'different'}), events[1]], snapshot)
        with self.subTest(sequence='decreasing'), self.assertRaises(AssertionError):
            invoke([dict(events[0], sequence=3), events[1]], snapshot)
        with self.subTest(events='empty'), self.assertRaises(AssertionError):
            invoke([], snapshot)
        with self.subTest(replay='different run'), self.assertRaises(AssertionError):
            invoke(events, snapshot, {'run_id': 'different', 'replay': True})
        for invalid in [snapshot, dict(snapshot, state='completed', run_id='different'),
                        dict(snapshot, state='completed', sequence=1),
                        dict(snapshot, state='completed', error={'code': 'provider'})]:
            with self.subTest(acknowledged=invalid), self.assertRaises(AssertionError):
                invoke(events, snapshot, acknowledged=invalid)

    def test_user_input_reaches_the_bridge_once(self):
        image = {'type': 'image_base64', 'media_type': 'image/png', 'data': 'AQ==', 'detail': 'low'}
        request = {'messages': [{'role': 'User', 'content': {'type': 'user', 'text': 'inspect', 'parts': [image]}}]}
        verify_user_input(request, 'inspect', [image])
        verify_user_input({'messages': [{'role': 'User', 'content': 'hello'}]}, 'hello', None)
        verify_user_input({'messages': [{'role': 'User', 'content': {'type': 'user', 'text': '',
                           'parts': [{'type': 'text', 'text': 'inspect'}, image]}}]}, 'inspect', [image])
        for invalid in [dict(request, input_parts=[image]),
                        {'messages': [{'role': 'Tool', 'content': request['messages'][0]['content']}]},
                        {'messages': [{'role': 'User', 'content': {'type': 'user', 'text': 'inspect', 'parts': [image, image]}}]},
                        {'messages': [{'role': 'User', 'content': {'type': 'user', 'text': 'inspect',
                          'parts': [{'type': 'text', 'text': 'inspect'}, image]}}]}]:
            with self.subTest(request=invalid), self.assertRaises(AssertionError):
                verify_user_input(invalid, 'inspect', [image])

    def test_database_row_counts_and_errors_are_explicit(self):
        with tempfile.TemporaryDirectory(dir=TEMP_ROOT) as directory:
            root = Path(directory)
            with contextlib.closing(sqlite3.connect(root / 'graph.db')) as db:
                db.execute('CREATE TABLE graph_runs (id INTEGER)')
                db.executemany('INSERT INTO graph_runs VALUES (?)', [(1,), (2,)])
                db.commit()
            (root / 'bad.db').write_bytes(b'not sqlite')
            result = db_rows(root)
        self.assertEqual(result['graph.db']['graph_runs'], 2)
        self.assertIn('error', result['bad.db'])

    def test_prestarted_pids_are_validated(self):
        pids = {name + '.' + label: number for number, (name, label) in enumerate(
            ((name, label) for name in ('normal', 'unhealthy') for label in ('robotd', 'host', 'gateway')), 1)}
        with tempfile.TemporaryDirectory(dir=TEMP_ROOT) as directory:
            path = Path(directory) / 'pids.json'
            path.write_text(json.dumps(pids))
            self.assertEqual(prestarted_pids(path), pids)
            pids['normal.host'] = pids['normal.robotd']
            path.write_text(json.dumps(pids))
            with self.assertRaises(ValueError):
                prestarted_pids(path)

    def test_prestarted_preflight_failure_is_recorded(self):
        with tempfile.TemporaryDirectory(dir=TEMP_ROOT) as directory:
            output = Path(directory) / 'output'
            args = SimpleNamespace(claw='unused', gateway='unused', robotd='unused', output=str(output),
                                   duration=1, interval=1, prestarted_pids='pids.json', data_root=None)
            with self.assertRaisesRegex(ValueError, 'provided together'):
                run(args)
            status = json.loads((output / 'summary.json').read_text())
            self.assertEqual(status['status'], 'failed')
            self.assertIn('provided together', status['error'])

    def test_prestarted_failure_preserves_first_error_and_does_not_stop_processes(self):
        with tempfile.TemporaryDirectory(dir=TEMP_ROOT) as directory:
            root = Path(directory)
            pids = {name + '.' + label: number for number, (name, label) in enumerate(
                ((name, label) for name in ('normal', 'unhealthy') for label in ('robotd', 'host', 'gateway')), 100)}
            pid_file = root / 'pids.json'
            pid_file.write_text(json.dumps(pids))
            binary = root / 'binary'
            binary.write_bytes(b'fake')
            data = root / 'data'
            data.mkdir()
            output = root / 'output'
            args = SimpleNamespace(claw=str(binary), gateway=str(binary), robotd=str(binary), output=str(output),
                                   duration=1, interval=1, prestarted_pids=str(pid_file), data_root=str(data))
            with patch('soak_microduck.http', side_effect=RuntimeError('first failure')), patch('soak_microduck.stop') as stop:
                with self.assertRaisesRegex(RuntimeError, 'first failure'):
                    run(args)
            status = json.loads((output / 'summary.json').read_text())
            self.assertIn('first failure', status['error'])
            self.assertEqual(status['instance'], 'normal')
            self.assertNotIn('post_shutdown_database_bytes', status)
            stop.assert_not_called()

    def test_prestarted_run_records_processes_and_phase_samples(self):
        with tempfile.TemporaryDirectory(dir=TEMP_ROOT) as directory:
            root = Path(directory)
            pids = {name + '.' + label: number for number, (name, label) in enumerate(
                ((name, label) for name in ('normal', 'unhealthy') for label in ('robotd', 'host', 'gateway')), 100)}
            pid_file = root / 'pids.json'
            pid_file.write_text(json.dumps(pids))
            binary = root / 'binary'
            binary.write_bytes(b'fake')
            data = root / 'data'
            data.mkdir()
            output = root / 'output'
            args = SimpleNamespace(claw=str(binary), gateway=str(binary), robotd=str(binary), output=str(output),
                                   duration=1, interval=1, prestarted_pids=str(pid_file), data_root=str(data))
            state = {'microduck': {'reference_api_version': 47, 'motion_available': False}}
            checks = {'timing_seconds': {'submit': 0.1, 'terminal': 0.2, 'ack': 0.3, 'replay': 0.4}}
            with patch('soak_microduck.http', return_value=state), \
                 patch('soak_microduck.health_run', return_value=(1.0, checks)), \
                 patch('soak_microduck.process_sample', return_value={'rss_bytes': 1024, 'threads': 2}), \
                 patch('soak_microduck.time.monotonic', side_effect=itertools.count()), \
                 patch('soak_microduck.stop') as stop:
                run(args)
            status = json.loads((output / 'summary.json').read_text())
            sample = json.loads((output / 'samples.jsonl').read_text())
            manifest = json.loads((output / 'manifest.json').read_text())
            self.assertEqual(status['health_and_replay_samples'], {'normal': 1, 'unhealthy': 1})
            self.assertEqual(status['phase_latency_seconds']['normal']['ack']['p50'], 0.3)
            self.assertIsNone(status['latency_seconds']['normal']['p99'])
            self.assertEqual(len(sample['processes']), 6)
            self.assertIn('does not measure', manifest['fake_control_loop'])
            self.assertIn('emulator overhead', manifest['process_resources'])
            stop.assert_not_called()


if __name__ == '__main__':
    unittest.main()
