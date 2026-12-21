"""Repeatable, offline API 47 and patched Agent socket checks against FakeIo."""
import contextlib
import json
import random
import subprocess
import sys
import tempfile
import time
from pathlib import Path

from test_fake_socket import connect, request, result, wait_manual


def request_retry(connection, stream, request_id, method, params=None):
    """Retry robotd's transient lock-contention response.

    robotd uses try_lock for control requests and answers busy rather than
    queueing. A slow emulator can hit that window; the request has no side
    effect, so retrying the same id keeps the test about API semantics.
    """
    for _ in range(50):
        response = request(connection, stream, request_id, method, params)
        if response.get('error', {}).get('message') != 'busy':
            return response
        time.sleep(0.01)
    return response


def applied_matches(applied, params):
    for key in ('session', 'lease', 'sequence', 'observation', 'action_id'):
        assert applied[key] == params[key], (key, applied, params)
    assert isinstance(applied['applied_ms'], int)


def run(binary, seed):
    rng = random.Random(seed)
    with contextlib.ExitStack() as stack:
        instances = []
        for index in range(2):
            directory = Path(stack.enter_context(tempfile.TemporaryDirectory(prefix='api47-')))
            robot, agent = directory / 'robot.sock', directory / 'agent.sock'
            proc = subprocess.Popen([binary, '--fake', '--no-policy', '--socket', str(robot),
                                     '--agent-socket', str(agent)], stdout=subprocess.DEVNULL,
                                    stderr=subprocess.DEVNULL)
            def stop_process(process=proc):
                process.terminate()
                try:
                    process.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    process.kill()
                    process.wait()
            stack.callback(stop_process)
            for _ in range(100):
                if robot.exists() and agent.exists():
                    break
                assert proc.poll() is None, proc.returncode
                time.sleep(0.05)
            connections = [connect(path) for path in (robot, agent, agent)]
            for connection, stream in connections:
                stack.callback(connection.close)
                stack.callback(stream.close)
            instances.append(connections)

        # A malformed JSON frame must fail, and the same connection must remain usable.
        client, stream = instances[0][1]
        client.sendall(b'{bad json}\n')
        assert json.loads(stream.readline()) == {'jsonrpc': '2.0', 'id': None,
                                                  'error': {'code': -32700, 'message': 'parse error'}}
        client.sendall(b'{"jsonrpc":"1.0","id":900,"method":"agent.acquire"}\n')
        assert json.loads(stream.readline())['error']['code'] == -32600

        commands = []
        for index, ((manual, manual_in), (client, client_in), (other, other_in)) in enumerate(instances):
            hello = result(request_retry(manual, manual_in, 0, 'hello', {'api_version': 47}))
            assert hello['api_version'] == 47, hello
            assert isinstance(result(request_retry(manual, manual_in, 1, 'robot.health'))['healthy'], bool)
            assert result(request_retry(client, client_in, 2, 'agent.applied')) == {'applied': None}
            observation = result(request_retry(client, client_in, 3, 'agent.observe'))
            state = observation['state']
            assert {'t', 'move', 'head', 'policy', 'safety', 'loop', 'joints', 'targets'} <= state.keys()
            assert {'requested', 'applied'} <= state['move'].keys()
            lease = result(request_retry(client, client_in, 4, 'agent.acquire'))
            assert lease['session'] == observation['session']
            assert request_retry(other, other_in, 5, 'agent.acquire')['error']['message'] == 'control unavailable'
            other_observation = result(request_retry(other, other_in, 6, 'agent.observe'))
            base = {'session': lease['session'], 'lease': lease['lease'], 'sequence': 1,
                    'action_id': f'{seed}-{index}', 'vx': rng.choice([-0.1, 0.0, 0.1]),
                    'vy': 0.0, 'vyaw': 0.0}
            # Every negative case gets a fresh observation/deadline.  Reusing the
            # observation above makes a slow emulator expire the control window
            # before the fault under test, which masks the intended error.
            faults = [({'sequence': 0}, 'expired or invalid control'),
                      ({'deadline_ms': 0}, 'expired or invalid control'),
                      ({'lease': 'wrong'}, 'expired or invalid control'),
                      ({'session': 'wrong'}, 'expired or invalid control'),
                      ({'observation': None}, 'observation or velocity invalid'),
                      ({'vx': 0.251}, 'observation or velocity invalid')]
            rng.shuffle(faults)
            for number, (change, message) in enumerate(faults, 10):
                fresh = result(request_retry(client, client_in, 1000 + number, 'agent.observe'))
                current = base | {'deadline_ms': fresh['captured_ms'] + 200,
                                  'observation': fresh['observation']}
                if change.get('observation', 'missing') is None:
                    peer = result(request_retry(other, other_in, 1100 + number, 'agent.observe'))
                    current['observation'] = peer['observation']
                    change = {'observation': peer['observation']}
                current.update(change)
                response = request_retry(client, client_in, number, 'agent.move', current)
                assert response['error']['message'] == message, (number, change, response)
            fresh = result(request_retry(client, client_in, 1200, 'agent.observe'))
            params = base | {'deadline_ms': fresh['captured_ms'] + 200,
                             'observation': fresh['observation']}
            assert request_retry(other, other_in, 20, 'agent.move', params)['error']['message'] == 'expired or invalid control'
            assert result(request_retry(client, client_in, 21, 'agent.move', params)) == {'action_id': params['action_id'], 'accepted': True}
            commands.append(params)

        for index, ((manual, manual_in), (client, client_in), (other, other_in)) in enumerate(instances):
            params = commands[index]
            for attempt in range(40):
                applied = result(request_retry(client, client_in, 100 + attempt, 'agent.applied'))['applied']
                if applied is not None and applied['action_id'] == params['action_id']:
                    break
                time.sleep(0.005)
            assert applied is not None
            applied_matches(applied, params)
            assert result(request_retry(other, other_in, 150, 'agent.applied'))['applied'] == applied
            # A plausible but wrong record must never satisfy the matching assertion.
            try:
                applied_matches(applied | {'action_id': 'wrong'}, params)
            except AssertionError:
                pass
            else:
                raise AssertionError('applied mismatch was not detected')

            stop = {'session': params['session'], 'lease': params['lease'], 'sequence': params['sequence'] + 1,
                    'deadline_ms': time.monotonic_ns() // 1_000_000 + 200, 'action_id': 'stop'}
            stop_response = request_retry(client, client_in, 151, 'agent.stop', stop)
            replacement = None
            if 'result' not in stop_response:
                # The one-second lease is absolute.  A slow emulator can spend
                # more than that between the applied poll and stop; an expired
                # old lease must force a re-acquire, not fail the whole test.
                assert stop_response['error']['message'] == 'expired or invalid control', stop_response
                replacement = result(request_retry(client, client_in, 1511, 'agent.acquire'))
                stop = {'session': replacement['session'], 'lease': replacement['lease'],
                        'sequence': 1, 'deadline_ms': time.monotonic_ns() // 1_000_000 + 200,
                        'action_id': 'stop'}
                assert result(request_retry(client, client_in, 1512, 'agent.stop', stop)) == {
                    'action_id': 'stop', 'accepted': True}
            else:
                assert result(stop_response) == {'action_id': 'stop', 'accepted': True}
            if replacement is None:
                replacement = result(request_retry(client, client_in, 152, 'agent.acquire'))
            assert replacement['lease'] != params['lease']
            assert request_retry(client, client_in, 153, 'agent.move', params)['error']['message'] == 'expired or invalid control'
            manual.sendall(b'{"jsonrpc":"2.0","method":"robot.move","params":{"vx":0.0,"vy":0.0,"vyaw":0.0}}\n')
            result(request_retry(manual, manual_in, 154, 'robot.health'))
            wait_manual(client, client_in, 200 + index * 100)
            assert request_retry(client, client_in, 155, 'agent.acquire')['error']['message'] == 'control unavailable'
            stale = stop | {'lease': replacement['lease'], 'sequence': 1,
                            'deadline_ms': time.monotonic_ns() // 1_000_000 + 200}
            assert request_retry(client, client_in, 158, 'agent.stop', stale)['error']['message'] == 'expired or invalid control'
            if index == 0:
                peer, peer_in = instances[1][1]
                peer_observation = result(request_retry(peer, peer_in, 159, 'agent.observe'))
                peer_params = commands[1] | {'sequence': 2, 'action_id': f'{seed}-peer',
                                             'observation': peer_observation['observation'],
                                             'deadline_ms': peer_observation['captured_ms'] + 200}
                assert result(request_retry(peer, peer_in, 160, 'agent.move', peer_params)) == {'action_id': peer_params['action_id'], 'accepted': True}
                commands[1] = peer_params
            assert result(request_retry(manual, manual_in, 156, 'agent.release_manual')) == {'released': True}
            assert result(request_retry(manual, manual_in, 157, 'robot.stop'))['accepted'] is True
        print(f'API 47 FakeIo seed {seed} passed', flush=True)


if __name__ == '__main__':
    for seed in (47, 4701, 4702):
        run(sys.argv[1], seed)
