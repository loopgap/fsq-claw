#!/usr/bin/env python3
"""板端参数矩阵复测脚本（在 Radxa Zero 3W 上以 radxa 用户运行）。

用途：板卡恢复后一次性复测新构建（2026-11-29 HEAD 38ceb4c / 构建树 777c4bf，以及
2026-11-30 优化批次 a3bc0245…）的参数行为，输出 JSON 证据与 PASS/PARTIAL/FAIL
判定。只读 + 提交 health 运行，不修改 /opt/fsq-claw 与 /var/lib/claw-agent*。

注意：burst 检查必须是并发提交（连续 POST 不等待完成再收敛），顺序提交会因
上一 run 完成释放名额而出现 429 数量时序抖动（历史见 TEST-REPORT §18.1）。

示例：
  sudo python3 board_matrix.py --base http://127.0.0.1:8080 \
      --claw /opt/fsq-claw/bin/claw --data-dir /var/lib/claw-agent-v5/runtime \
      --out /tmp/param-matrix-board.json
"""
import argparse, json, subprocess, time, urllib.error, urllib.request, uuid

def token_from_env(path):
    return subprocess.check_output(['sudo', 'sed', '-n', 's/^FSQ_GATEWAY_TOKEN=//p', path], text=True).strip()

def http(base, path, token, body=None, timeout=30):
    data = None if body is None else json.dumps(body).encode()
    req = urllib.request.Request(base + path, data=data, method='POST' if body is not None else 'GET',
                                 headers={'Authorization': 'Bearer ' + token, 'Content-Type': 'application/json'})
    try:
        with urllib.request.urlopen(req, timeout=timeout) as r:
            return r.status, {k.lower(): v for k, v in r.headers.items()}, json.loads(r.read().decode() or 'null')
    except urllib.error.HTTPError as e:
        raw = e.read().decode('utf-8', 'replace')
        try: parsed = json.loads(raw or 'null')
        except json.JSONDecodeError: parsed = raw[:300]
        return e.code, {k.lower(): v for k, v in e.headers.items()}, parsed

TERMINAL = ('completed', 'completed_pending_ack', 'failed', 'cancelled', 'stopped')

def wait_run(base, token, run_id, deadline_s):
    deadline = time.monotonic() + deadline_s
    snap = None
    while time.monotonic() < deadline:
        st, _, snap = http(base, '/v1/runs/' + run_id, token)
        if st == 200 and (snap or {}).get('state') in TERMINAL:
            return snap
        time.sleep(0.2)
    return snap

def one_run(base, token, rt, message, ack, deadline_s):
    started = time.monotonic()
    st, hdr, acc = http(base, '/v1/runs', token, {'thread_id': rt['thread_id'], 'request_id': 'bm-' + uuid.uuid4().hex[:12],
                                                  'user_message': message, 'snapshot_fingerprint': rt['snapshot_fingerprint']})
    entry = {'submit_status': st, 'retry_after': hdr.get('retry-after'), 'body': acc}
    if st != 200:
        entry['elapsed_s'] = round(time.monotonic() - started, 3)
        return entry
    run_id = acc['run_id']
    entry['run_id'] = run_id
    snap = wait_run(base, token, run_id, deadline_s) or {}
    entry['state'] = snap.get('state')
    entry['messages'] = len(snap.get('messages') or [])
    entry['error'] = snap.get('error')
    entry['ack_required'] = snap.get('ack_required')
    if ack and snap.get('ack_required'):
        st_ack, _, body = http(base, '/v1/runs/' + run_id + '/ack', token, {})
        entry['ack_status'] = st_ack
        entry['ack_body'] = body
    entry['elapsed_s'] = round(time.monotonic() - started, 3)
    return entry

def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('--base', default='http://127.0.0.1:8080')
    ap.add_argument('--token', default=None, help='缺省从 /etc/fsq-claw/gateway.env 读取')
    ap.add_argument('--env-file', default='/etc/fsq-claw/gateway.env')
    ap.add_argument('--claw', default='/opt/fsq-claw/bin/claw')
    ap.add_argument('--data-dir', default='/var/lib/claw-agent-v5/runtime')
    ap.add_argument('--seq-runs', type=int, default=20)
    ap.add_argument('--burst', type=int, default=3)
    ap.add_argument('--deadline', type=float, default=90.0)
    ap.add_argument('--out', default='/tmp/param-matrix-board.json')
    args = ap.parse_args()
    token = args.token or token_from_env(args.env_file)
    report = {'base': args.base, 'claw': args.claw, 'data_dir': args.data_dir, 'checks': {}, 'verdicts': {}}

    st, _, rt = http(args.base, '/v1/runtime', token)
    report['runtime_status'] = st
    report['runtime'] = rt
    checks = report['checks']
    checks['runtime_200'] = st == 200
    if st == 200:
        mc = rt.get('model_context') or {}
        cfg = (rt.get('configuration') or {}).get('agent') or {}
        checks['runtime_has_admission'] = all(k in (rt.get('admission') or {}) for k in ('diagnostic', 'ordinary', 'stop'))
        checks['runtime_has_model_context'] = all(k in mc for k in ('context_window', 'output_reserve', 'headroom', 'tool_schema_tokens', 'input_budget_tokens'))
        checks['config_vs_effective_reported'] = 'context_window' in cfg and 'max_tokens' in cfg
        checks['effective_window_is_4096'] = mc.get('context_window') == 4096
        checks['max_tokens_configured'] = cfg.get('max_tokens')
        checks['output_reserve_effective'] = mc.get('output_reserve')
        checks['input_budget'] = mc.get('input_budget_tokens')

    checks['health_ack_required'] = (rt or {}).get('snapshot_fingerprint') is not None

    seq = []
    for i in range(args.seq_runs):
        seq.append(one_run(args.base, token, rt, 'microduck health', True, args.deadline))
        if seq[-1].get('submit_status') == 429:
            time.sleep(float(seq[-1].get('retry_after') or 1))
    report['sequential'] = seq

    # 连续提交：先连续提交 burst 个请求（不等待完成），再逐个收敛；单线程 Python，非线程并发。
    # 逐个“提交后立即等待”会因为上一个 run 完成而释放名额，429 数量取决于时序（历史抖动：
    # 200/429/429 与 200/200/429 都出现过）；连续提交不等待完成可稳定验证 1 个受理 + 其余 429。
    burst = []
    for i in range(args.burst):
        started = time.monotonic()
        st, hdr, acc = http(args.base, '/v1/runs', token, {'thread_id': rt['thread_id'], 'request_id': 'bm-burst-' + uuid.uuid4().hex[:12],
                                                          'user_message': 'microduck health', 'snapshot_fingerprint': rt['snapshot_fingerprint']})
        burst.append({'submit_status': st, 'retry_after': hdr.get('retry-after'), 'body': acc,
                      'submit_elapsed_s': round(time.monotonic() - started, 3), 'run_id': acc.get('run_id') if isinstance(acc, dict) else None})
    report['burst'] = burst
    for entry in burst:
        rid = entry.get('run_id')
        if rid:
            snap = wait_run(args.base, token, rid, args.deadline) or {}
            entry['state'] = snap.get('state')
            entry['ack_required'] = snap.get('ack_required')
            if snap.get('ack_required'):
                st_ack, _, ack_body = http(args.base, '/v1/runs/' + rid + '/ack', token, {})
                entry['ack_status'] = st_ack
                entry['ack_body'] = ack_body
    post = one_run(args.base, token, rt, 'microduck health', True, args.deadline)
    report['after_release'] = post

    try:
        rs = subprocess.check_output(['sudo', args.claw, 'restart-state', '--data-dir', args.data_dir], text=True)
        report['restart_state'] = json.loads(rs)
    except Exception as exc:
        report['restart_state_error'] = repr(exc)

    probes = []
    for only in ('storage_ledger', 'wal_db_sizes'):
        try:
            proc = subprocess.run(['sudo', args.claw, 'probe', '--json', '--only', only, '--data-root', args.data_dir],
                                  capture_output=True, text=True, timeout=60)
            lines = [json.loads(l) for l in proc.stdout.splitlines() if l.strip().startswith('{')]
            probes.append({'only': only, 'rc': proc.returncode, 'lines': lines})
        except Exception as exc:
            probes.append({'only': only, 'error': repr(exc)})
    report['probes'] = probes

    seq_ok = [e for e in seq if e.get('submit_status') == 200 and e.get('state') == 'completed_pending_ack' and e.get('ack_status') == 200]
    checks['sequential_all_completed_pending_ack_acked'] = len(seq_ok) == len(seq) and len(seq) > 0
    checks['burst_429_count'] = sum(1 for e in burst if e.get('submit_status') == 429)
    checks['burst_retry_after_present'] = any(e.get('retry_after') for e in burst if e.get('submit_status') == 429)
    checks['after_release_200'] = post.get('submit_status') == 200
    checks['probe_storage_ledger_status'] = (probes[0].get('lines') or [{}])[0].get('status') if probes and probes[0].get('lines') else None
    checks['probe_wal_db_sizes_status'] = (probes[1].get('lines') or [{}])[0].get('status') if len(probes) > 1 and probes[1].get('lines') else None

    verdicts = report['verdicts']
    def verdict(name, ok):
        verdicts[name] = 'PASS' if ok else 'FAIL'
    verdict('runtime_contract', all(checks.get(k) for k in ('runtime_200', 'runtime_has_admission', 'runtime_has_model_context', 'config_vs_effective_reported')))
    verdict('clamp_visible', checks.get('effective_window_is_4096'))
    verdict('health_ack_loop', checks.get('sequential_all_completed_pending_ack_acked'))
    verdict('admission_busy_429', checks.get('burst_429_count') == args.burst - 1)
    verdict('retry_after_header', checks.get('burst_retry_after_present'))
    verdict('ack_releases_slot', checks.get('after_release_200'))
    verdict('probe_storage_ledger', checks.get('probe_storage_ledger_status') == 'pass')
    verdict('probe_wal_db_sizes', checks.get('probe_wal_db_sizes_status') == 'pass')

    json.dump(report, open(args.out, 'w'), ensure_ascii=False, indent=1)
    print(json.dumps({'out': args.out, 'verdicts': verdicts, 'checks': {k: v for k, v in checks.items() if not isinstance(v, (list, dict))}}, ensure_ascii=False, indent=1))
    return 0 if all(v == 'PASS' for v in verdicts.values()) else 1

if __name__ == '__main__':
    raise SystemExit(main())
