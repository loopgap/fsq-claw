"""Execute one catalog gate with bounded logs and the existing schema-2 row."""

import argparse
from collections import deque
import datetime as dt
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import re
import shutil
import signal
import subprocess
import sys
import threading
import time


_SPEC = importlib.util.spec_from_file_location(
    'quality_test_evidence', Path(__file__).with_name('quality-test-evidence.py'))
_EVIDENCE = importlib.util.module_from_spec(_SPEC)
_SPEC.loader.exec_module(_EVIDENCE)


def format_command(command):
    """Keep the existing human-readable display, separate from execution argv."""
    return ' '.join('"' + value.replace('"', '\\"') + '"' if re.search(r'\s', value)
                    else value for value in command)


def _console_print(message):
    """Escape characters the current terminal encoding cannot represent."""
    encoding = getattr(sys.stdout, 'encoding', None)
    if encoding:
        message = message.encode(encoding, errors='backslashreplace').decode(encoding)
    print(message, flush=True)


class BoundedLog:
    """Publish accepted UTF-8 records immediately, reserving the truncation marker."""

    def __init__(self, stream, maximum):
        if not isinstance(maximum, int) or maximum <= 0:
            raise ValueError('maxLogBytes must be a positive integer')
        self.stream, self.maximum = stream, maximum
        self.bytes_written, self.truncated = 0, False

    def add_line(self, line):
        if self.truncated:
            return
        marker = f'[truncated] step log exceeded {self.maximum} bytes{os.linesep}'.encode('utf-8')
        record = (line + os.linesep).encode('utf-8')
        available = self.maximum - self.bytes_written
        payload = available - len(marker)
        if len(record) <= payload:
            self.stream.write(record)
            self.bytes_written += len(record)
        else:
            if payload > 0:
                self.stream.write(record[:payload])
                self.bytes_written += min(payload, len(record))
            if self.maximum - self.bytes_written >= len(marker):
                self.stream.write(marker)
                self.bytes_written += len(marker)
            self.truncated = True
        self.stream.flush()


class CargoObservation:
    """Observe opt-in Cargo events without granting cache-deletion authority."""

    def __init__(self, command):
        self.original_command, self.actual_command = list(command), list(command)
        self.reasons = []
        self.counts = dict.fromkeys(('compiler-artifact', 'build-script-executed',
                                    'compiler-message', 'build-finished'), 0)
        self.fresh_artifacts, self.line_count, self.build_succeeded = 0, 0, False
        separator = command.index('--') if '--' in command else len(command)
        cargo = 3 if Path(command[0]).stem == 'rustup' else 0
        self.observing = not any(value == '--message-format' or value.startswith('--message-format=')
                                 for value in command[cargo + 2:separator])
        if self.observing:
            self.actual_command.insert(separator, '--message-format=json-render-diagnostics')
        else:
            self.reasons.append('existing-message-format-not-rewritten')

    @classmethod
    def create(cls, command):
        if os.environ.get('CLAW_VERIFY_OBSERVE_CARGO') != '1':
            return None
        cargo = 0 if Path(command[0]).stem == 'cargo' else -1
        if (Path(command[0]).stem == 'rustup' and len(command) >= 5 and
                command[1] == 'run' and command[3] == 'cargo'):
            cargo = 3
        if cargo < 0 or len(command) <= cargo + 1 or command[cargo + 1] not in (
                'check', 'test', 'build', 'clippy'):
            return None
        return cls(command)

    def add_line(self, line):
        if not self.observing:
            return
        self.line_count += 1
        if not line.lstrip().startswith('{'):
            return
        try:
            event = json.loads(line)
            if not isinstance(event, dict) or 'reason' not in event:
                return
            reason = event['reason']
            if reason not in self.counts or self.counts['build-finished']:
                raise ValueError('unknown or late event')
            if reason == 'compiler-artifact':
                if type(event.get('fresh')) is not bool or not all(
                        key in event for key in ('filenames', 'package_id', 'target')):
                    raise ValueError('invalid artifact')
                self.fresh_artifacts += int(event['fresh'])
            elif reason == 'build-script-executed':
                if not all(key in event for key in ('out_dir', 'package_id')):
                    raise ValueError('invalid build script')
            elif reason == 'build-finished':
                if type(event.get('success')) is not bool:
                    raise ValueError('invalid completion')
                self.build_succeeded = event['success']
            self.counts[reason] += 1
        except (ValueError, TypeError):
            if len(self.reasons) < 8:
                self.reasons.append('unrecognized-or-malformed-event')

    def result(self, child_exit_code, truncated):
        reasons = list(self.reasons)
        if truncated:
            reasons.append('raw-log-truncated')
        if child_exit_code != 0:
            reasons.append('child-not-successful')
        if self.counts['build-finished'] != 1 or not self.build_succeeded:
            reasons.append('missing-successful-build-finished')
        if not self.counts['compiler-artifact']:
            reasons.append('no-artifact-observed')
        return dict(Status='Incomplete' if reasons else 'Observed',
                    Scope='single-command-merged-output', ClosureComplete=False,
                    CanAuthorizeGc=False, OriginalCommand=self.original_command,
                    ActualCommand=self.actual_command, ChildExitCode=child_exit_code,
                    Reasons=reasons, EventCounts=self.counts,
                    FreshArtifacts=self.fresh_artifacts, LineCount=self.line_count,
                    Payload='parent LogPath and LogSha256; no duplicate event log')


def execution_command(command):
    """Resolve executable entry points without passing arguments through a shell."""
    raw = Path(command[0])
    if raw.suffix.lower() == '.ps1' or raw.stem.lower() in ('pwsh', 'powershell'):
        raise ValueError('PowerShell execution is retired; use the registered Python/native gate')
    executable = str(raw) if raw.is_file() else shutil.which(command[0])
    if executable is None:
        raise FileNotFoundError('command is unavailable: ' + command[0])
    path = Path(executable)
    if os.name == 'nt' and path.suffix.lower() in ('.cmd', '.bat'):
        if path.name.lower() != 'npm.cmd':
            raise ValueError('unsupported batch entry point: ' + executable)
        node = path.with_name('node.exe')
        node_path = str(node) if node.is_file() else shutil.which('node')
        npm = path.parent / 'node_modules/npm/bin/npm-cli.js'
        if node_path is None or not npm.is_file():
            raise FileNotFoundError('npm.cmd requires its official Node/npm installation layout')
        return [node_path, str(npm), *command[1:]]
    return [executable, *command[1:]]


class Interrupted(Exception):
    def __init__(self, number):
        self.number = number
        super().__init__('gate interrupted by signal ' + str(number))


def stop_process_tree(process):
    """Stop only the process group/tree started for this gate, then reap its child."""
    if os.name == 'nt':
        try:
            stopped = subprocess.run(['taskkill', '/PID', str(process.pid), '/T', '/F'],
                                     stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                                     timeout=10, check=False)
        except (OSError, subprocess.TimeoutExpired):
            stopped = None
        if (stopped is None or stopped.returncode != 0) and process.poll() is None:
            process.kill()
        if process.poll() is None:
            try:
                process.wait(timeout=10)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait(timeout=10)
                # Reap the direct child when this host denies taskkill /T.
    else:
        try:
            os.killpg(process.pid, signal.SIGTERM)
        except ProcessLookupError:
            pass
        try:
            process.wait(timeout=5)
        except subprocess.TimeoutExpired:
            pass
        try:
            os.killpg(process.pid, signal.SIGKILL)
        except ProcessLookupError:
            pass
    process.wait(timeout=10)


def run_step(step, log_path, max_log_bytes=4 * 1024 * 1024, quiet=False,
             log_tail_lines=80, cwd=None):
    """Run one gate; the caller supplies the independent repository snapshot."""
    command = step['Command']
    if not command or not all(isinstance(value, str) for value in command):
        raise ValueError('gate Command must be a nonempty string array')
    display = format_command(command)
    _console_print(f"\n[{step['Stage']}] {step['Name']}\n{display}")
    if step.get('Note'):
        _console_print(step['Note'])
    observation = CargoObservation.create(command)
    actual = observation.actual_command if observation else command
    evidence = _EVIDENCE.TestExecutionEvidence(step.get('TestFramework', 'Cargo'))
    started = dt.datetime.now(dt.timezone.utc).isoformat()
    clock, exit_code, child_exit_code, error_note = time.monotonic(), None, None, None
    process, handlers, interruption = None, {}, None
    log_path = Path(log_path)
    tail = deque(maxlen=max(0, log_tail_lines))

    def interrupt(number, frame):
        raise Interrupted(number)

    if threading.current_thread() is threading.main_thread():
        for name in ('SIGINT', 'SIGTERM', 'SIGBREAK'):
            number = getattr(signal, name, None)
            if number is not None:
                handlers[number] = signal.signal(number, interrupt)
    try:
        with log_path.open('wb') as stream:
            log = BoundedLog(stream, max_log_bytes)
            try:
                options = (dict(creationflags=subprocess.CREATE_NEW_PROCESS_GROUP)
                           if os.name == 'nt' else dict(start_new_session=True))
                process = subprocess.Popen(execution_command(actual), stdout=subprocess.PIPE,
                    stderr=subprocess.STDOUT, text=True, encoding='utf-8', errors='replace',
                    bufsize=1, cwd=cwd, **options)
                for raw_line in process.stdout:
                    line = raw_line.rstrip('\r\n')
                    log.add_line(line)
                    evidence.add_line(line)
                    if observation:
                        observation.add_line(line)
                    tail.append(line)
                    if not quiet:
                        _console_print(line)
                exit_code = child_exit_code = process.wait()
                counts = evidence.result(child_exit_code)
                if (step.get('RequireTestExecution') and exit_code == 0 and
                        (counts['RunningTests'] <= 0 or counts['ExecutedTests'] <= 0)):
                    error_note = (f"required test gate did not report an executed {evidence.framework} "
                                  f"test (running={counts['RunningTests']}, "
                                  f"executed={counts['ExecutedTests']})")
                    log.add_line(error_note)
                    exit_code = 1
            except (KeyboardInterrupt, Interrupted) as error:
                interruption = error.number if isinstance(error, Interrupted) else signal.SIGINT
                exit_code = 128 + int(interruption)
                error_note = 'gate interrupted by signal ' + str(interruption)
                log.add_line(error_note)
            except (OSError, ValueError, subprocess.SubprocessError) as error:
                error_note = str(error)
                log.add_line(error_note)
            finally:
                if process is not None:
                    if process.poll() is None or interruption:
                        for number in handlers:
                            signal.signal(number, signal.SIG_IGN)
                        try:
                            stop_process_tree(process)
                            child_exit_code = process.returncode
                        except (OSError, RuntimeError, subprocess.SubprocessError) as error:
                            error_note = (error_note + '; ' if error_note else '') + str(error)
                            log.add_line(str(error))
                            exit_code = exit_code or 1
                    process.stdout.close()
    finally:
        for number, handler in handlers.items():
            signal.signal(number, handler)
    duration = int((time.monotonic() - clock) * 1000)
    status = 'Pass' if exit_code == 0 else 'Fail'
    if status == 'Fail':
        detail = 'process did not start' if exit_code is None else 'exit code ' + str(exit_code)
        _console_print(f"Gate '{step['Name']}' failed: {detail}.")
        if quiet:
            for line in tail:
                _console_print(line)
    log_note = f'step log truncated at {max_log_bytes} bytes' if log.truncated else None
    note = '; '.join(value for value in (error_note or step.get('Note'), log_note) if value)
    with log_path.open('rb') as logged:
        log_sha = hashlib.file_digest(logged, 'sha256').hexdigest()
    return dict(Stage=step['Stage'], Category=step['Category'], Name=step['Name'],
                Command=display, Required=step['Required'], Status=status, ExitCode=exit_code,
                DurationMs=duration, StartedUtc=started,
                CompletedUtc=dt.datetime.now(dt.timezone.utc).isoformat(),
                LogPath=str(log_path), LogSha256=log_sha,
                LogBytes=log.bytes_written, LogTruncated=log.truncated,
                CargoObservation=observation.result(child_exit_code, log.truncated) if observation else None,
                postRepository=None, Note=note)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--request', required=True, type=Path)
    parser.add_argument('--result', required=True, type=Path)
    args = parser.parse_args(argv)
    request = json.loads(args.request.read_text(encoding='utf-8-sig'))
    result = run_step(request['step'], request['logPath'], request.get('maxLogBytes', 4 * 1024 * 1024),
                      request.get('quiet', False), request.get('logTailLines', 80))
    with args.result.open('x', encoding='utf-8') as output:
        json.dump(result, output, ensure_ascii=False, indent=2)
        output.write('\n')
    return result['ExitCode'] if result['ExitCode'] in (130, 143, 149) else 0


if __name__ == '__main__':
    raise SystemExit(main())
