"""Exercise the patched robotd with FakeIo only; no hardware or network access."""
import json
import os
from pathlib import Path
import socket
import subprocess
import sys
import tempfile
import time


def connect(path):
    connection = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    connection.settimeout(3)
    connection.connect(str(path))
    return connection, connection.makefile('rb')


def request(connection, stream, request_id, method, params=None):
    obj = {'jsonrpc': '2.0', 'id': request_id, 'method': method, 'params': params or {}}
    connection.sendall((json.dumps(obj) + '\n').encode())
    response = json.loads(stream.readline())
    assert response['id'] == request_id, response
    return response


def result(response):
    assert 'result' in response, response
    return response['result']


def result_busy(connection, stream, request_id, method, params=None, attempts=40):
    """Wait out the documented transient control-lock busy response."""
    for attempt in range(attempts):
        response = request(connection, stream, request_id + attempt, method, params)
        if response.get('error', {}).get('message') == 'busy':
            time.sleep(0.005)
            continue
        return result(response)
    raise AssertionError(f'persistent busy for {method}')


def wait_manual(connection, stream, request_id):
    for attempt in range(100):
        control = result(request(connection, stream, request_id + attempt, 'agent.control'))
        assert {'session', 'pending', 'in_flight', 'manual'} <= control.keys(), control
        if not control['pending'] and control['manual']:
            return control
        time.sleep(0.01)
    raise AssertionError(f'manual takeover did not finish: {control}')


def main(binary):
    with tempfile.TemporaryDirectory(prefix='robotd-agent-fake-') as directory:
        robot = Path(directory) / 'robot.sock'
        agent = Path(directory) / 'agent.sock'
        proc = subprocess.Popen([binary, '--fake', '--no-policy', '--socket', str(robot), '--agent-socket', str(agent)], stdout=subprocess.DEVNULL)
        try:
            for _ in range(100):
                if robot.exists() and agent.exists():
                    break
                assert proc.poll() is None, f'robotd exited {proc.returncode}'
                time.sleep(0.05)
            manual, manual_in = connect(robot)
            client, client_in = connect(agent)
            observer, observer_in = connect(agent)
            assert result_busy(client, client_in, 19, 'agent.applied') == {'applied': None}
            observation = result_busy(client, client_in, 1, 'agent.observe')
            lease = result(request(client, client_in, 2, 'agent.acquire'))
            assert observation['session'] == lease['session']
            params = {'session':lease['session'], 'lease':lease['lease'], 'sequence':1, 'deadline_ms':observation['captured_ms'] + 200, 'observation':observation['observation'], 'action_id':'move-one', 'vx':0.1, 'vy':0.0, 'vyaw':0.0}
            passive = result_busy(observer, observer_in, 20, 'agent.observe')
            assert passive['observation'] != observation['observation']
            assert result(request(client, client_in, 3, 'agent.move', params)) == {'action_id':'move-one', 'accepted':True}
            contender = request(observer, observer_in, 22, 'agent.acquire')
            assert 'error' in contender, contender
            foreign_stop = {key: params[key] for key in ('session', 'lease', 'deadline_ms')}
            foreign_stop.update(sequence=2, action_id='stop-from-observer')
            refused = request(observer, observer_in, 23, 'agent.stop', foreign_stop)
            assert refused['error']['message'] == 'expired or invalid control', refused
            for attempt in range(40):
                applied = result_busy(client, client_in, 200 + attempt * 8, 'agent.applied')['applied']
                if applied is not None:
                    break
                time.sleep(0.005)
            assert applied is not None
            for key in ('session', 'lease', 'sequence', 'observation', 'action_id'):
                assert applied[key] == params[key], (key, applied, params)
            assert isinstance(applied['applied_ms'], int)
            print('active controller keeps its lease; another connection cannot acquire or send stop')
            latest = result(request(client, client_in, 21, 'agent.observe'))
            params['sequence'] = 2
            assert 'error' in request(client, client_in, 22, 'agent.move', params)
            params.update(observation=latest['observation'], deadline_ms=latest['captured_ms'] + 200, action_id='move-two')
            assert result(request(client, client_in, 23, 'agent.move', params))['accepted']
            for attempt in range(40):
                applied = result_busy(client, client_in, 300 + attempt * 8, 'agent.applied')['applied']
                if applied is not None and applied['sequence'] == 2:
                    break
                time.sleep(0.005)
            assert applied['sequence'] == 2 and applied['action_id'] == 'move-two'
            stop = {'session':lease['session'], 'lease':lease['lease'], 'sequence':3,
                    'deadline_ms':time.monotonic_ns() // 1_000_000 + 200, 'action_id':'stop-before-expiry'}
            assert result(request(client, client_in, 28, 'agent.stop', stop))['accepted']
            idle_lease = result(request(client, client_in, 29, 'agent.acquire'))
            params.update(lease=idle_lease['lease'], sequence=1)
            time.sleep(0.3)
            params['deadline_ms'] = time.monotonic_ns() // 1_000_000 + 200
            assert request(client, client_in, 24, 'agent.move', params)['error']['message'] == 'observation or velocity invalid'
            manual.sendall(b'{"jsonrpc":"2.0","method":"robot.move","params":{"vx":0.0,"vy":0.0,"vyaw":0.0}}\n')
            result(request(manual, manual_in, 4, 'robot.health'))
            wait_manual(client, client_in, 400)
            params['deadline_ms'] = time.monotonic_ns() // 1_000_000 + 200
            assert request(client, client_in, 5, 'agent.move', params)['error']['message'] == 'expired or invalid control'
            assert 'error' in request(client, client_in, 6, 'agent.acquire')
            assert result(request(manual, manual_in, 7, 'agent.release_manual'))['released']
            observe_started_ms = time.monotonic_ns() // 1_000_000
            observation = result_busy(client, client_in, 100, 'agent.observe')
            assert observation['captured_ms'] >= observe_started_ms, observation
            new_lease = result(request(client, client_in, 9, 'agent.acquire'))
            assert new_lease['lease'] != idle_lease['lease']
            params.update(sequence=1, deadline_ms=time.monotonic_ns() // 1_000_000 + 200,
                          observation=observation['observation'])
            assert request(client, client_in, 10, 'agent.move', params)['error']['message'] == 'expired or invalid control'
            stop = {'session':new_lease['session'],'lease':new_lease['lease'],'sequence':1,'deadline_ms':time.monotonic_ns() // 1_000_000 + 200,'action_id':'stop-one'}
            assert result(request(client, client_in, 11, 'agent.stop', stop)) == {'action_id':'stop-one','accepted':True}
            assert 'error' in request(client, client_in, 12, 'agent.stop', stop)
            third_lease = result(request(client, client_in, 13, 'agent.acquire'))
            assert third_lease['lease'] != new_lease['lease']
            observation = result(request(client, client_in, 25, 'agent.observe'))
            params.update(session=third_lease['session'], lease=third_lease['lease'], sequence=1,
                          deadline_ms=time.monotonic_ns() // 1_000_000 + 200, observation=observation['observation'])
            response = request(manual, manual_in, 14, 'robot.move', {'vx':0.0,'vy':0.0,'vyaw':0.0})
            assert response['error']['message'] == 'busy', response
            wait_manual(client, client_in, 600)
            for attempt in range(40):
                response = request(manual, manual_in, 700 + attempt, 'robot.move', {'vx':0.0,'vy':0.0,'vyaw':0.0})
                if 'result' in response:
                    break
                assert response['error']['message'] == 'busy', response
                time.sleep(0.005)
            assert result(response)['accepted']
            assert 'error' in request(client, client_in, 26, 'agent.move', params)
            assert 'error' in request(client, client_in, 15, 'agent.acquire')
            result(request(manual, manual_in, 16, 'robot.stop'))
            wait_manual(client, client_in, 1000)
            assert result_busy(manual, manual_in, 800, 'agent.release_manual')['released']
            expiring_lease = result(request(client, client_in, 801, 'agent.acquire'))
            remaining_ms = expiring_lease['expires_ms'] - time.monotonic_ns() // 1_000_000
            time.sleep(max(0, remaining_ms) / 1000 + 0.02)
            observe_started_ms = time.monotonic_ns() // 1_000_000
            fresh = result_busy(client, client_in, 802, 'agent.observe')
            assert fresh['captured_ms'] >= observe_started_ms, fresh
            assert fresh['session'] == expiring_lease['session'], fresh
            expired_move = dict(params, session=expiring_lease['session'],
                                lease=expiring_lease['lease'], sequence=1,
                                deadline_ms=fresh['captured_ms'] + 200,
                                observation=fresh['observation'], action_id='move-expired-lease')
            rejected = request(client, client_in, 850, 'agent.move', expired_move)
            assert rejected['error']['message'] == 'expired or invalid control', rejected
            expired_stop = {key: expired_move[key] for key in ('session', 'lease', 'sequence', 'deadline_ms')}
            expired_stop['action_id'] = 'stop-expired-lease'
            rejected = request(client, client_in, 851, 'agent.stop', expired_stop)
            assert rejected['error']['message'] == 'expired or invalid control', rejected
            recovered_lease = result(request(client, client_in, 852, 'agent.acquire'))
            assert recovered_lease['lease'] != expiring_lease['lease'], recovered_lease
            fresh = result_busy(client, client_in, 853, 'agent.observe')
            recovered_stop = dict(expired_stop, session=recovered_lease['session'],
                                  lease=recovered_lease['lease'], deadline_ms=fresh['captured_ms'] + 200,
                                  action_id='stop-fresh-lease')
            assert result(request(client, client_in, 900, 'agent.stop', recovered_stop)) == {
                'action_id': 'stop-fresh-lease', 'accepted': True}
            print('natural lease expiry rejects move/stop; explicit fresh-lease stop accepted')
            observer.close(); client.close(); manual.close()
            print('fake socket integration passed')
        finally:
            proc.terminate()
            try:
                proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                proc.kill(); proc.wait()


if __name__ == '__main__':
    main(os.path.abspath(sys.argv[1]))
