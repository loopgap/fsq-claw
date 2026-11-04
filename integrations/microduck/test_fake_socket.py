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


def main(binary):
    with tempfile.TemporaryDirectory(prefix='robotd-agent-fake-') as directory:
        robot = Path(directory) / 'robot.sock'
        agent = Path(directory) / 'agent.sock'
        proc = subprocess.Popen([binary, '--fake', '--no-policy', '--socket', str(robot), '--agent-socket', str(agent)], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        try:
            for _ in range(100):
                if robot.exists() and agent.exists():
                    break
                assert proc.poll() is None, f'robotd exited {proc.returncode}'
                time.sleep(0.05)
            manual, manual_in = connect(robot)
            client, client_in = connect(agent)
            observation = result(request(client, client_in, 1, 'agent.observe'))
            lease = result(request(client, client_in, 2, 'agent.acquire'))
            assert observation['session'] == lease['session']
            params = {'session':lease['session'], 'lease':lease['lease'], 'sequence':1, 'deadline_ms':observation['captured_ms'] + 200, 'observation':observation['observation'], 'action_id':'move-one', 'vx':0.1, 'vy':0.0, 'vyaw':0.0}
            assert result(request(client, client_in, 3, 'agent.move', params)) == {'action_id':'move-one', 'accepted':True}
            manual.sendall(b'{"jsonrpc":"2.0","method":"robot.move","params":{"vx":0.0,"vy":0.0,"vyaw":0.0}}\n')
            result(request(manual, manual_in, 4, 'robot.health'))
            params['sequence'] = 2
            assert 'error' in request(client, client_in, 5, 'agent.move', params)
            assert 'error' in request(client, client_in, 6, 'agent.acquire')
            assert result(request(manual, manual_in, 7, 'agent.release_manual'))['released']
            observation = result(request(client, client_in, 8, 'agent.observe'))
            new_lease = result(request(client, client_in, 9, 'agent.acquire'))
            assert new_lease['lease'] != lease['lease']
            assert 'error' in request(client, client_in, 10, 'agent.move', params)
            stop = {'session':new_lease['session'],'lease':new_lease['lease'],'sequence':1,'deadline_ms':observation['captured_ms']+200,'action_id':'stop-one'}
            assert result(request(client, client_in, 11, 'agent.stop', stop)) == {'action_id':'stop-one','accepted':True}
            assert 'error' in request(client, client_in, 12, 'agent.stop', stop)
            third_lease = result(request(client, client_in, 13, 'agent.acquire'))
            assert third_lease['lease'] != new_lease['lease']
            assert result(request(manual, manual_in, 14, 'robot.move', {'vx':0.0,'vy':0.0,'vyaw':0.0}))['accepted']
            assert 'error' in request(client, client_in, 15, 'agent.acquire')
            result(request(manual, manual_in, 16, 'robot.stop'))
            client.close(); manual.close()
            print('fake socket integration passed')
        finally:
            proc.terminate()
            try:
                proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                proc.kill(); proc.wait()


if __name__ == '__main__':
    main(os.path.abspath(sys.argv[1]))
