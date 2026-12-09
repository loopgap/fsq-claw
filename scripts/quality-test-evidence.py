"""Shared test-output proof; importing this module executes no commands.

Single-summary counts retain migration parity. ``Passed`` is the strict
contract-test proof; ordinary quality steps retain their own verdict.
"""

import re


ANSI = re.compile(r'\x1B\[[0-?]*[ -/]*[@-~]')


class TestExecutionEvidence:
    """Count Cargo, unittest or Vitest summaries without retaining output."""

    def __init__(self, framework):
        if framework not in ('Cargo', 'Unittest', 'Vitest'):
            raise ValueError('unsupported test framework: ' + str(framework))
        self.framework = framework
        self.running_tests = 0
        self.executed_tests = 0
        self._unittest_pending = False

    def add_line(self, line):
        """Consume one output line using the existing framework-specific rules."""
        normalized = ANSI.sub('', line).strip()
        if self.framework == 'Unittest':
            ran = re.fullmatch(r'Ran\s+([0-9]+)\s+tests?\s+in\s+[0-9.]+s', normalized, re.I)
            summary = re.fullmatch(r'(?:OK|FAILED)(?:\s+\(([^)]*)\))?', normalized, re.I)
            if ran:
                # One command owns one runner; nested fixture summaries precede its final tally.
                self.running_tests = int(ran[1])
                self.executed_tests = 0
                self._unittest_pending = True
            elif summary and self._unittest_pending:
                skipped = re.search(r'(?:^|,\s*)skipped=([0-9]+)(?:,|$)', summary[1] or '', re.I)
                self.executed_tests = max(0, self.running_tests - (int(skipped[1]) if skipped else 0))
                self._unittest_pending = False
            return
        if self.framework == 'Vitest':
            summary = re.fullmatch(
                r'Tests\s+((?:[0-9]+\s+(?:passed|failed|skipped|todo)\s+\|\s+)*'
                r'[0-9]+\s+(?:passed|failed|skipped|todo))\s+\(([0-9]+)\)', normalized, re.I)
            if summary:
                counts = re.findall(r'([0-9]+)\s+(passed|failed|skipped|todo)', summary[1], re.I)
                total = int(summary[2])
                if sum(int(count) for count, _ in counts) == total:
                    self.running_tests += total
                    self.executed_tests += sum(int(count) for count, status in counts
                                               if status.lower() in ('passed', 'failed'))
            return
        running = re.fullmatch(r'running\s+([0-9]+)\s+tests?', normalized, re.I)
        if running:
            self.running_tests += int(running[1])
            return
        summary = re.match(r'^test result:\s+(?:ok|FAILED)\.\s+([0-9]+)\s+passed;\s+'
                           r'([0-9]+)\s+failed;', normalized, re.I)
        if summary:
            self.executed_tests += int(summary[1]) + int(summary[2])

    def result(self, process_exit_code, log_truncated=False):
        """Return strict Invoke-ContractTest proof, separate from step verdicts."""
        return dict(Passed=(process_exit_code == 0 and not log_truncated and
                            self.running_tests > 0 and self.executed_tests > 0),
                    ExitCode=process_exit_code, RunningTests=self.running_tests,
                    ExecutedTests=self.executed_tests, LogTruncated=log_truncated)


def test_execution_evidence(framework, lines, process_exit_code, log_truncated=False):
    """Parse an iterable of output lines and return strict contract-test proof."""
    evidence = TestExecutionEvidence(framework)
    for line in lines:
        evidence.add_line(line)
    return evidence.result(process_exit_code, log_truncated)


def test_section_evidence(lines, section_kind, section_bin, filter=None, required_tests=()):
    """Prove one Cargo parent section and its named results from captured output.

    A nested child tally cannot establish the enclosing test's completion.
    This mirrors Get-TestSectionEvidence, including delayed stderr boundaries.
    """
    wanted_kind = section_kind.replace('\\', '/')
    wanted_bin = section_bin.replace('-', '_')
    section_lines = None
    section_header = None
    after_next_header = False
    for raw_line in lines:
        line = ANSI.sub('', raw_line)
        if re.match(r'^\s*Doc-tests\s+', line, re.I) and section_lines is not None:
            break
        header = re.fullmatch(r'\s*Running\s+(?P<kind>\S.*?)\s+\((?P<bin>[^)]+)\)\s*', line, re.I)
        if header:
            current_kind = header['kind'].replace('\\', '/')
            artifact = header['bin'].replace('\\', '/').split('/')[-1]
            artifact_name = re.fullmatch(r'(?P<name>.+)-[^-]+', artifact)
            if (section_lines is None and current_kind.lower() == wanted_kind.lower() and
                    artifact_name and artifact_name['name'].replace('-', '_') == wanted_bin):
                section_lines = []
                section_header = line.strip()
            elif section_lines is not None:
                after_next_header = True
            continue
        if section_lines is not None:
            if after_next_header and re.fullmatch(r'\s*running\s+[0-9]+\s+tests?', line, re.I):
                break
            section_lines.append(line)
    if section_lines is None:
        return None

    running_tests = 0
    executed_tests = 0
    announced = False
    pending_runs = []
    parent_results = []
    pending_parent = None
    split_ambiguous = False
    complete = True
    for line in section_lines:
        normalized = line.strip()
        if len(pending_runs) == 1 and re.fullmatch(r'test\s+\S+\s+\.\.\.\s+(?:ok|FAILED)\s*', normalized, re.I):
            parent_results.append(normalized)
            pending_parent = None
        elif len(pending_runs) == 1:
            prefix = re.fullmatch(r'test\s+(\S+)\s+\.\.\.(?:\s+(.*))?', normalized, re.I)
            if prefix:
                if pending_parent:
                    split_ambiguous = True
                pending_parent = None
                if not split_ambiguous and not re.match(r'^(?:ignored(?:\s|,|$)|bench:)', prefix[2] or '', re.I):
                    pending_parent = prefix[1]
            elif pending_parent and re.fullmatch(r'(?:ok|FAILED)', normalized, re.I):
                parent_results.append(f'test {pending_parent} ... {normalized}')
                pending_parent = None
        running = re.fullmatch(r'running\s+([0-9]+)\s+tests?', normalized, re.I)
        if running:
            pending_parent = None
            if not announced:
                running_tests = int(running[1])
                announced = True
            elif not pending_runs:
                complete = False
                break
            pending_runs.append(int(running[1]))
        summary = re.match(r'^test result:\s+(?:ok|FAILED)\.\s+([0-9]+)\s+passed;\s+'
                           r'([0-9]+)\s+failed;\s+([0-9]+)\s+ignored;\s+'
                           r'(?:([0-9]+)\s+measured;)?', normalized, re.I)
        if announced and summary:
            total = sum(int(value or 0) for value in summary.groups())
            if pending_runs and total == running_tests and pending_runs[-1] != total:
                pending_runs.clear()
            elif not pending_runs or total != pending_runs.pop():
                complete = False
                break
            if not pending_runs:
                executed_tests = int(summary[1]) + int(summary[2])
    if not complete or pending_runs:
        executed_tests = 0
    filter_matches = None
    if filter and filter.strip():
        pattern = re.compile(r'^test\s+\S*' + re.escape(filter) + r'\S*\s', re.I)
        filter_matches = sum(bool(pattern.search(line)) for line in parent_results)
    missing = [name for name in required_tests if not any(re.fullmatch(
        r'test\s+' + re.escape(name) + r'\s+\.\.\.\s+ok\s*', line, re.I)
        for line in parent_results)]
    return dict(SectionHeader=section_header, RunningTests=running_tests,
                ExecutedTests=executed_tests, FilterMatches=filter_matches,
                MissingTests=missing)
