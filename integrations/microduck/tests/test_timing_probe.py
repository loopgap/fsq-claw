"""Checks for timing sample accounting and reported intervals."""
from pathlib import Path
import sys
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / 'probes'))
from analyze_timing import analyze

MISSING = (1 << 64) - 1
SUMMARY_FIELDS = (
    'pid', 'origin_ns', 'period_ns', 'planned_ticks', 'started_ticks', 'completed_ticks',
    'scheduled_skipped_ticks', 'stored_ticks', 'dropped_ticks', 'apply_skipped_ticks',
    'late_completed_ticks', 'over_100ms_ticks', 'max_elapsed_ns', 'max_consecutive_unmet',
    'first_planned_ns', 'last_planned_ns', 'clock_valid', 'stats_bytes', 'sample_size_bytes',
    'sample_slots', 'sample_buffer_bytes', 'probe_bytes', 'export_bytes', 'total_bytes',
)


def summary(**changes):
    values = dict(zip(SUMMARY_FIELDS, (
        88, 1_000, 20_000_000, 4, 3, 3, 1, 2, 1, 1, 2, 1, 110_000_000, 3,
        0, 60_000_000, 1, 192, 104, 2, 208, 320, 8_256, 8_784,
    )))
    values.update(changes)
    return 'microduck_timing_v2_summary,' + ','.join(str(values[name]) for name in SUMMARY_FIELDS) + '\n'


def sample(sample_index, **changes):
    values = {
        'pid': 88, 'origin_ns': 1_000, 'index': sample_index,
        'planned': 0, 'started': 1_000_000, 'read_start': 2_000_000,
        'read_end': 3_000_000, 'lock_start': 4_000_000, 'lock_end': 5_000_000,
        'write_start': 6_000_000, 'write_end': 7_000_000, 'missed': 8_000_000,
        'slow_start': MISSING, 'slow_end': MISSING, 'finished': 10_000_000,
        'apply_skipped': 0,
    }
    if sample_index == 2:
        values.update(planned=20_000_000, started=21_000_000, read_start=22_000_000,
                      read_end=23_000_000, lock_start=24_000_000, lock_end=MISSING,
                      write_start=MISSING, write_end=MISSING, missed=MISSING,
                      finished=45_000_000, apply_skipped=1)
    values.update(changes)
    return 'microduck_timing_v2,' + ','.join(str(value) for value in values.values()) + '\n'


class TimingAnalysisTests(unittest.TestCase):
    def test_reports_only_retained_complete_samples(self):
        lines = [
            'microduck_timing_summary,4,3,1,851968\n',
            'microduck_timing,100,120,130,150,160,170,180,200,220,230,240,300,0\n',
            'microduck_timing,400,420,430,450,460,470,0,0,0,0,0,500,1\n',
            'microduck_timing,700,720,730,0,0,0,0,0,0,0,0,0,0\n',
        ]
        result = analyze(lines)
        self.assertEqual((result['total_ticks'], result['stored_ticks'], result['dropped_ticks']), (4, 3, 1))
        self.assertEqual((result['complete_ticks'], result['retained_skipped_ticks']), (2, 1))
        self.assertEqual(result['coverage_status'], 'unverified')
        self.assertIsNone(result['coverage']['planned_periods'])
        self.assertEqual(result['metrics']['body']['samples'], 1)
        self.assertEqual(result['metrics']['body']['percentiles']['max_ms'], .0001)
        self.assertEqual(result['metrics']['start_interval']['percentiles']['max_ms'], .0003)

    def test_rejects_missing_or_inconsistent_accounting(self):
        for lines in ([], ['microduck_timing_summary,2,0,1,851968\n'],
                      ['microduck_timing_summary,0,0,0,1048577\n'],
                      ['microduck_timing_summary,0,0,0,851968\n'] * 2):
            with self.subTest(lines=lines), self.assertRaises(ValueError):
                analyze(lines)

    def test_counts_skipped_and_unsaved_periods_in_the_deadline_denominator(self):
        result = analyze([summary(), sample(1), sample(2)])
        coverage = result['coverage']
        self.assertEqual(result['coverage_status'], 'counts_available')
        self.assertEqual(coverage['planned_periods'], 4)
        self.assertEqual(coverage['started_periods'], 3)
        self.assertEqual(coverage['scheduled_skipped_periods'], 1)
        self.assertEqual(coverage['completed_periods'], 3)
        self.assertEqual(coverage['late_completed_periods'], 2)
        self.assertEqual(coverage['over_100ms_periods'], 1)
        self.assertEqual(coverage['on_time_periods'], 1)
        self.assertEqual(coverage['deadline_unmet_periods'], 3)
        self.assertEqual(coverage['on_time_ratio'], .25)
        self.assertEqual(coverage['max_consecutive_unmet'], 3)
        self.assertEqual(result['stored_ticks'], 2)
        self.assertEqual(result['dropped_ticks'], 1)
        self.assertEqual(result['metrics']['total_work']['samples'], 2)

    def test_rejects_false_denominators_and_inconsistent_full_counts(self):
        for changed in (
            {'planned_ticks': 3},
            {'scheduled_skipped_ticks': 0},
            {'dropped_ticks': 0},
            {'completed_ticks': 2},
            {'last_planned_ns': 40_000_000},
            {'late_completed_ticks': 0},
            {'max_elapsed_ns': 20_000_000},
            {'max_consecutive_unmet': 0},
            {'sample_buffer_bytes': 207},
            {'stats_bytes': 65_537},
            {'total_bytes': 1_048_577},
        ):
            with self.subTest(changed=changed), self.assertRaises(ValueError):
                analyze([summary(**changed), sample(1), sample(2)])

    def test_rejects_missing_fields_mixed_instances_and_clock_errors(self):
        lines = [summary(), sample(1), sample(2)]
        broken_summary = ','.join(lines[0].strip().split(',')[:-1]) + '\n'
        cases = (
            [broken_summary, *lines[1:]],
            [summary(), ','.join(sample(1).strip().split(',')[:-1]) + '\n', sample(2)],
            [summary(), sample(1, read_end=MISSING), sample(2)],
            [summary(), sample(1, planned=MISSING, started=MISSING), sample(2)],
            [summary(), sample(1, origin_ns=1_001), sample(2)],
            [summary(), sample(1, pid=89), sample(2)],
            [summary(), sample(1, index=2), sample(2)],
            [summary(), sample(1, started=0, planned=1), sample(2)],
            [summary(), sample(1, finished=500_000), sample(2)],
            [summary(), sample(1, read_end=1_500_000), sample(2)],
            [summary(), sample(1, finished=MISSING), sample(2)],
            [summary(), sample(1), sample(2), 'microduck_timing_summary,0,0,0,1\n'],
        )
        for value in cases:
            with self.subTest(lines=value), self.assertRaises(ValueError):
                analyze(value)

    def test_incomplete_cycle_or_untrusted_clock_is_unverified(self):
        unfinished = sample(2, finished=MISSING, apply_skipped=0)
        result = analyze([summary(planned_ticks=2, started_ticks=2, completed_ticks=1,
                                  scheduled_skipped_ticks=0, dropped_ticks=0,
                                  apply_skipped_ticks=0, late_completed_ticks=0,
                                  over_100ms_ticks=0, max_elapsed_ns=10_000_000,
                                  max_consecutive_unmet=0, last_planned_ns=20_000_000),
                          sample(1), unfinished])
        self.assertEqual(result['coverage_status'], 'unverified')
        self.assertEqual(result['coverage']['uncompleted_started_periods'], 1)
        self.assertIsNone(result['coverage']['on_time_ratio'])
        invalid_clock = analyze([summary(clock_valid=0), sample(1), sample(2)])
        self.assertEqual(invalid_clock['coverage_status'], 'unverified')
        self.assertIsNone(invalid_clock['coverage']['on_time_ratio'])


if __name__ == '__main__':
    unittest.main()
