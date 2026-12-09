"""Manual Ollama API smoke tests; these do not qualify Claw tools or HIL."""
import argparse
import json
import os
import subprocess
import urllib.error
import urllib.request


def request(base, route, body=None, streaming=False):
    payload = None if body is None else json.dumps(body).encode('utf-8')
    req = urllib.request.Request(base.rstrip('/') + route, data=payload,
                                 headers={'Content-Type': 'application/json'})
    with urllib.request.urlopen(req, timeout=30) as response:
        if streaming:
            return [json.loads(line) for line in response if line.strip()]
        return json.load(response)


def run_case(name, base, model):
    if name == 'test_basic_chat':
        result = request(base, '/api/generate', dict(model=model, prompt='你好，请用一句话介绍自己。', stream=False))
        return bool(result.get('response'))
    if name == 'test_streaming':
        rows = request(base, '/api/generate', dict(model=model, prompt='请用三个词描述 Rust 语言。', stream=True), streaming=True)
        return bool(rows) and rows[-1].get('done') is True and any(row.get('response') for row in rows)
    if name == 'test_context':
        context = []
        for prompt in ('我的名字是 Claw。', '我是一个 AI 助手。', '请记住我的名字。'):
            result = request(base, '/api/generate', dict(model=model, prompt=prompt, context=context, stream=False))
            if not result.get('response') or not isinstance(result.get('context'), list) or not result['context']:
                return False
            context = result['context']
        return True
    if name == 'test_tool_calling':
        # Retain the historical CLI selector, but describe what it really tests:
        # JSON generation alone does not prove provider tool calling.
        result = request(base, '/api/generate', dict(model=model, prompt="返回包含 name 和 value 字段的 JSON 对象。", stream=False, format='json'))
        value = json.loads(result['response'])
        return isinstance(value, dict) and 'name' in value and 'value' in value
    raise ValueError('unknown test: ' + name)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--model-name', default='qwen2.5:0.5b')
    parser.add_argument('--ollama-url', default='http://localhost:11434')
    parser.add_argument('--download-only', action='store_true')
    names = ('test_basic_chat', 'test_streaming', 'test_context', 'test_tool_calling')
    parser.add_argument('--test-name', choices=names)
    args = parser.parse_args(argv)
    request(args.ollama_url, '/api/tags')
    try:
        request(args.ollama_url, '/api/show', {'name': args.model_name})
    except urllib.error.HTTPError as error:
        if error.code != 404:
            raise
        # ollama pull has exactly the same endpoint as subsequent probes.
        subprocess.run(['ollama', 'pull', args.model_name],
                       env=dict(os.environ, OLLAMA_HOST=args.ollama_url), check=True)
    if args.download_only:
        return 0
    results = {}
    for name in (args.test_name,) if args.test_name else names:
        try:
            results[name] = run_case(name, args.ollama_url, args.model_name)
        except (OSError, ValueError, KeyError) as error:
            print(name + ':', error)
            results[name] = False
        print(name + ':', 'PASS' if results[name] else 'FAIL')
    return 0 if all(results.values()) else 1


if __name__ == '__main__':
    raise SystemExit(main())
