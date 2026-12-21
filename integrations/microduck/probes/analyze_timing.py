"""Summarize the optional FakeIo timing build without inventing missing periods."""
import argparse
import json
import math


FIELDS = ('planned', 'started', 'read_start', 'read_end', 'lock_start', 'lock_end',
          'write_start', 'write_end', 'missed', 'slow_start', 'slow_end', 'finished', 'skipped')
SUMMARY_FIELDS = (
    'pid', 'origin_ns', 'period_ns', 'planned_ticks', 'started_ticks', 'completed_ticks',
    'scheduled_skipped_ticks', 'stored_ticks', 'dropped_ticks', 'apply_skipped_ticks',
    'late_completed_ticks', 'over_100ms_ticks', 'max_elapsed_ns', 'max_consecutive_unmet',
    'first_planned_ns', 'last_planned_ns', 'clock_valid', 'stats_bytes', 'sample_size_bytes',
    'sample_slots', 'sample_buffer_bytes', 'probe_bytes', 'export_bytes', 'total_bytes',
)
MAX_BYTES = 1024 * 1024
MAX_SAMPLES = 8192  # Older logs may contain 8192 samples.
MISSING = (1 << 64) - 1
DEADLINE_NS = 20_000_000


def _percentiles(values):
    if not values:
        return None
    values.sort()
    return {name: values[math.ceil(fraction * len(values)) - 1] / 1_000_000
            for name, fraction in (('p50_ms', .5), ('p95_ms', .95), ('p99_ms', .99), ('max_ms', 1.0))}


def _metrics(samples, missing):
    metrics = {name: [] for name in ('wake_late', 'start_interval', 'read', 'lock_wait',
                                     'write', 'body', 'tail', 'slow', 'total_work')}
    complete = [sample for sample in samples if sample['finished'] != missing]
    previous = None
    for sample in complete:
        started, finished = sample['started'], sample['finished']
        if sample['planned'] > started or finished < started:
            raise ValueError('invalid local clock order')
        metrics['wake_late'].append(started - sample['planned'])
        metrics['total_work'].append(finished - started)
        if previous is not None:
            if started < previous:
                raise ValueError('samples out of order')
            metrics['start_interval'].append(started - previous)
        previous = started
        for name, first, last in (('read', 'read_start', 'read_end'),
                                  ('lock_wait', 'lock_start', 'lock_end'),
                                  ('write', 'write_start', 'write_end'),
                                  ('body', 'started', 'missed'),
                                  ('tail', 'missed', 'finished'),
                                  ('slow', 'slow_start', 'slow_end')):
            begin, end = sample[first], sample[last]
            if begin != missing and end != missing:
                if end < begin:
                    raise ValueError(f'{name} timestamps out of order')
                metrics[name].append(end - begin)
    return complete, {name: {'samples': len(values), 'percentiles': _percentiles(values)}
                      for name, values in metrics.items()}


def _legacy(summary, samples):
    total, stored, dropped, buffer_bytes = summary
    if (total != stored + dropped or stored != len(samples)
            or not 0 < buffer_bytes <= MAX_BYTES):
        raise ValueError('timing counts or buffer bound mismatch')
    complete, metrics = _metrics(samples, 0)
    return {
        'total_ticks': total, 'stored_ticks': stored, 'dropped_ticks': dropped,
        'buffer_bytes': buffer_bytes, 'complete_ticks': len(complete),
        'retained_skipped_ticks': sum(sample['skipped'] for sample in complete),
        'coverage_status': 'unverified',
        'coverage': {'planned_periods': None, 'on_time_ratio': None,
                     'reason': 'legacy counts do not include scheduler-skipped periods'},
        'metrics': metrics,
    }


def _v2(summary, samples):
    s = dict(zip(SUMMARY_FIELDS, summary))
    started, completed = s['started_ticks'], s['completed_ticks']
    stored, dropped = s['stored_ticks'], s['dropped_ticks']
    skipped, late = s['scheduled_skipped_ticks'], s['late_completed_ticks']
    if (not s['pid'] or not s['origin_ns'] or not s['period_ns']
            or s['clock_valid'] not in (0, 1) or started != stored + dropped
            or s['planned_ticks'] != started + skipped or completed > started
            or s['apply_skipped_ticks'] > completed or late > completed
            or s['over_100ms_ticks'] > late or s['max_consecutive_unmet'] > late + skipped
            or stored != len(samples) or not 0 < s['sample_slots'] <= 4096
            or stored > s['sample_slots'] or (dropped and stored != s['sample_slots'])
            or not s['sample_size_bytes'] or s['sample_buffer_bytes'] < s['sample_slots'] * s['sample_size_bytes']
            or s['stats_bytes'] > 65536 or s['probe_bytes'] < s['stats_bytes']
            or s['total_bytes'] != s['sample_buffer_bytes'] + s['probe_bytes'] + s['export_bytes']
            or s['total_bytes'] > MAX_BYTES):
        raise ValueError('invalid timing counts or memory bounds')
    if s['clock_valid'] and (not started or s['first_planned_ns'] > s['last_planned_ns']
                             or s['last_planned_ns'] - s['first_planned_ns']
                             != (s['planned_ticks'] - 1) * s['period_ns']):
        raise ValueError('invalid planned time window')

    previous = None
    saved_scheduler_skips = 0
    saved_streak = 0
    saved_max_streak = 0
    for index, sample in enumerate(samples, 1):
        if ((sample.pop('pid'), sample.pop('origin_ns')) != (s['pid'], s['origin_ns'])
                or sample.pop('index') != index or sample['skipped'] not in (0, 1)):
            raise ValueError('sample belongs to another process or is out of order')
        if sample['planned'] == MISSING or sample['started'] == MISSING:
            raise ValueError('sample is missing planned or start time')
        if previous is not None:
            gap = sample['planned'] - previous['planned']
            if (gap <= 0 or gap % s['period_ns']
                    or (previous['finished'] != MISSING and previous['finished'] > sample['started'])):
                raise ValueError('invalid sample clock or period order')
            skipped_gap = gap // s['period_ns'] - 1
            saved_scheduler_skips += skipped_gap
            saved_streak += skipped_gap
            saved_max_streak = max(saved_max_streak, saved_streak)
        if sample['planned'] > sample['started']:
            raise ValueError('sample started before it was scheduled')
        stamps = [sample[field] for field in FIELDS[:-1] if sample[field] != MISSING]
        if any(left > right for left, right in zip(stamps, stamps[1:])):
            raise ValueError('invalid sample timestamp order')
        if sample['finished'] != MISSING:
            required = ('read_start', 'read_end', 'lock_start')
            if not sample['skipped']:
                required += ('lock_end', 'write_start', 'write_end', 'missed')
            if any(sample[field] == MISSING for field in required):
                raise ValueError('completed sample is missing required timestamps')
            if (sample['slow_start'] == MISSING) != (sample['slow_end'] == MISSING):
                raise ValueError('incomplete slow-sensor interval')
            if sample['finished'] - sample['planned'] > DEADLINE_NS:
                saved_streak += 1
                saved_max_streak = max(saved_max_streak, saved_streak)
            else:
                saved_streak = 0
        elif index != stored or dropped or sample['skipped']:
            raise ValueError('unfinished sample must be the last started period')
        previous = sample
    if (saved_scheduler_skips > skipped or (not dropped and saved_scheduler_skips != skipped)
            or (samples and (samples[0]['planned'] != s['first_planned_ns']
                             or samples[-1]['planned'] > s['last_planned_ns']
                             or (not dropped and samples[-1]['planned'] != s['last_planned_ns'])))):
        raise ValueError('samples outside the reported window')
    complete, metrics = _metrics(samples, MISSING)
    elapsed = [sample['finished'] - sample['planned'] for sample in complete]
    saved_late = sum(value > DEADLINE_NS for value in elapsed)
    saved_over_100 = sum(value > 100_000_000 for value in elapsed)
    saved_skips = sum(sample['skipped'] for sample in complete)
    unrecorded_complete = completed - len(complete)
    if (not len(complete) <= completed <= len(complete) + dropped
            or not saved_late <= late <= saved_late + unrecorded_complete
            or not saved_over_100 <= s['over_100ms_ticks'] <= saved_over_100 + unrecorded_complete
            or not saved_skips <= s['apply_skipped_ticks'] <= saved_skips + unrecorded_complete
            or max(elapsed, default=0) > s['max_elapsed_ns'] or saved_max_streak > s['max_consecutive_unmet']):
        raise ValueError('aggregate counts disagree with retained samples')
    if not dropped and (len(complete) != completed or saved_late != late
                        or saved_over_100 != s['over_100ms_ticks'] or saved_skips != s['apply_skipped_ticks']
                        or max(elapsed, default=0) != s['max_elapsed_ns']
                        or saved_max_streak != s['max_consecutive_unmet']):
        raise ValueError('complete sample set disagrees with aggregate counts')
    verified = bool(s['clock_valid'] and completed == started)
    on_time = completed - late if verified else None
    coverage = {
        'planned_periods': s['planned_ticks'] if s['clock_valid'] else None,
        'started_periods': started, 'completed_periods': completed,
        'uncompleted_started_periods': started - completed,
        'scheduled_skipped_periods': skipped, 'apply_skipped_periods': s['apply_skipped_ticks'],
        'late_completed_periods': late, 'over_100ms_periods': s['over_100ms_ticks'],
        'on_time_periods': on_time, 'deadline_unmet_periods': late + skipped if verified else None,
        'on_time_ratio': on_time / s['planned_ticks'] if verified and s['planned_ticks'] else None,
        'max_consecutive_unmet': s['max_consecutive_unmet'] if verified else None,
        'max_planned_to_finish_ns': s['max_elapsed_ns'],
        'first_planned_ns': s['first_planned_ns'], 'last_planned_ns': s['last_planned_ns'],
        'trailing_periods': 'not_observed',
    }
    return {'total_ticks': started, 'stored_ticks': stored, 'dropped_ticks': dropped,
            'buffer_bytes': s['sample_buffer_bytes'], 'memory_bytes': s['total_bytes'],
            'complete_ticks': len(complete), 'retained_skipped_ticks': saved_skips,
            'coverage_status': 'counts_available' if verified else 'unverified',
            'coverage': coverage, 'metrics': metrics}


def analyze(lines):
    samples, summary, version = [], None, None
    for line in lines:
        fields = line.strip().split(',')
        kind = fields[0]
        versions = {'microduck_timing_summary': 1, 'microduck_timing': 1,
                    'microduck_timing_v2_summary': 2, 'microduck_timing_v2': 2}
        if kind not in versions:
            continue
        if version is not None and version != versions[kind]:
            raise ValueError('mixed timing versions or instances')
        version = versions[kind]
        values = tuple(map(int, fields[1:]))
        if any(value < 0 or value > MISSING for value in values):
            raise ValueError('invalid timing value')
        if kind.endswith('_summary'):
            expected = 4 if version == 1 else len(SUMMARY_FIELDS)
            if summary is not None or len(values) != expected:
                raise ValueError('invalid or duplicate timing summary')
            summary = values
        else:
            names = FIELDS if version == 1 else ('pid', 'origin_ns', 'index') + FIELDS
            if len(values) != len(names) or len(samples) >= MAX_SAMPLES or values[-1] not in (0, 1):
                raise ValueError('invalid timing sample')
            samples.append(dict(zip(names, values)))
    if summary is None:
        raise ValueError('timing summary missing')
    return _legacy(summary, samples) if version == 1 else _v2(summary, samples)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('log', help='stderr captured after the diagnostic control loop exits')
    args = parser.parse_args()
    with open(args.log, encoding='utf-8') as stream:
        print(json.dumps(analyze(stream), indent=2))


if __name__ == '__main__':
    main()
