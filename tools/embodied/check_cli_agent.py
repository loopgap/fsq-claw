import argparse
import hashlib
import json
import os
import pathlib
import subprocess
import sys
import threading
import time
import uuid
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

parser = argparse.ArgumentParser(description='Exercise the real CLI Agent against an isolated local OpenAI-compatible model.')
parser.add_argument('binary', type=pathlib.Path)
parser.add_argument('output', type=pathlib.Path, help='new fixture/evidence directory under the repository .tmp')
args = parser.parse_args()
repo = pathlib.Path(__file__).resolve().parents[2]
evidence = args.output.resolve()
if not evidence.is_relative_to(repo / '.tmp'):
    parser.error('output must stay under this repository .tmp')
evidence.mkdir(parents=True, exist_ok=False)
root = evidence / 'fixture'
root.mkdir()
environment = dict(os.environ)
if sys.platform == 'win32':
    environment['APPDATA'] = str(evidence / 'config-home')
    pathlib.Path(environment['APPDATA']).mkdir()
else:
    environment['XDG_CONFIG_HOME'] = str(evidence / 'config-home')
    pathlib.Path(environment['XDG_CONFIG_HOME']).mkdir()
(root / 'input.txt').write_text('blackbox input payload')
output_file = root / 'output.txt'
calls = []
first_calls = []

class Model(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_POST(self):
        assert self.path == '/v1/chat/completions', self.path
        body = json.loads(self.rfile.read(int(self.headers['Content-Length'])))
        last = body['messages'][-1]
        calls.append(last['role'])
        content = last.get('content') or ''
        if last['role'] == 'user':
            assert content in ('exercise file read', 'exercise file write'), content
            first_calls.append(content)
            action = 'read' if content.endswith('read') else 'write'
            args = {'action': action, 'path': str(root / ('input.txt' if action == 'read' else 'output.txt'))}
            if action == 'write':
                args['content'] = 'one confirmed side effect'
            message = {'role':'assistant','content':None,'tool_calls':[{'id':'call-'+uuid.uuid4().hex,'type':'function','function':{'name':'file','arguments':json.dumps(args)}}]}
            reason = 'tool_calls'
        else:
            assert last['role'] == 'tool', last
            if 'blackbox input payload' in content:
                text = 'file read verified'
            elif output_file.exists():
                text = 'file write verified'
            else:
                text = 'file write denied'
            message = {'role':'assistant','content':text}
            reason = 'stop'
        result = json.dumps({'id':'chat-'+uuid.uuid4().hex,'object':'chat.completion','created':int(time.time()),'model':'gpt-4o','choices':[{'index':0,'message':message,'finish_reason':reason}],'usage':{'prompt_tokens':1,'completion_tokens':1,'total_tokens':2}}).encode()
        self.send_response(200)
        self.send_header('Content-Type','application/json')
        self.send_header('Content-Length',str(len(result)))
        self.end_headers()
        self.wfile.write(result)

server = ThreadingHTTPServer(('127.0.0.1',0), Model)
thread = threading.Thread(target=server.serve_forever,daemon=True)
thread.start()
def quote(value):
    return json.dumps(str(value))
(root / 'config.toml').write_text(
    '[agent]\nmodel="gpt-4o"\nstream=false\nmax_tokens=256\ncontext_window=32768\n'
    + '[workspace]\nroot='+quote(root)+'\nmemory_dir='+quote(root/'runtime')+'\nlogs_dir='+quote(root/'logs')+'\ntemp_dir='+quote(root/'tmp')
    + '\n[memory]\npath='+quote(root/'runtime/memory.db')
    + '\n[providers.openai]\nenabled=true\napi_key="local-blackbox-fixture"\nmodel="gpt-4o"\nbase_url='+quote('http://127.0.0.1:'+str(server.server_port)+'/v1')
    + '\n[security]\nallowed_paths=['+quote(root/'input.txt')+']\n'
)
binary = args.binary.resolve()
results=[]
try:
    for name, transcript in [('read','exercise file read\nexit\n'),('refuse-write','exercise file write\nn\nexit\n'),('confirm-write','exercise file write\ny\nexit\n')]:
        before = len(first_calls)
        with subprocess.Popen([str(binary),'chat'],cwd=root,env=environment,stdin=subprocess.PIPE,stdout=subprocess.PIPE,stderr=subprocess.STDOUT) as process:
            chunks = []
            captured_bytes = [0]
            overflow = threading.Event()
            def capture():
                while chunk := process.stdout.read(4096):
                    captured_bytes[0] += len(chunk)
                    if captured_bytes[0] > 4*1024*1024:
                        overflow.set()
                        process.kill()
                        return
                    chunks.append(chunk)
            reader = threading.Thread(target=capture,daemon=True)
            reader.start()
            process.stdin.write(transcript.encode())
            process.stdin.close()
            try:
                process.wait(timeout=90)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait(timeout=10)
                raise
            reader.join(timeout=10)
            assert not reader.is_alive(), 'CLI output reader did not stop'
            log = b''.join(chunks).decode('utf-8','replace')
            command_exit = process.returncode
        (evidence / (name+'-cli.log')).write_text(log)
        assert not overflow.is_set(), 'CLI proof exceeded byte limit'
        assert command_exit == 0, log
        assert len(first_calls) == before+1, ('original request repeated',first_calls,log)
        if name == 'read':
            assert 'file read verified' in log, log
            assert not output_file.exists()
        elif name == 'refuse-write':
            assert "Allow AI tool 'file'?" in log, log
            assert not output_file.exists(), 'write happened despite refusal'
        else:
            assert "Allow AI tool 'file'?" in log, log
            assert 'file write verified' in log, log
            assert output_file.read_text() == 'one confirmed side effect'
        results.append({'case':name,'exit':command_exit,'first_provider_requests':len(first_calls)-before})
    summary = {'cli_blackbox':'passed','python':sys.version.split()[0],'binary_sha256':hashlib.sha256(binary.read_bytes()).hexdigest(),'cases':results,'model_http_requests':len(calls),'effect_sha256':hashlib.sha256(output_file.read_bytes()).hexdigest(),'fixture':str(root)}
    (evidence / 'summary.json').write_text(json.dumps(summary, indent=2)+'\n')
    print(json.dumps(summary))
finally:
    server.shutdown()
    server.server_close()
