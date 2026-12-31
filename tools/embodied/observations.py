"""Analyze observation or native monitor NDJSON streams without device access."""
import argparse
import json
import math
import sys
from pathlib import Path


MAX_LINE = 16 * 1024
TIMING = {"slot", "started_us", "latency_us"}


def unique_fields(pairs):
    row = dict(pairs)
    if len(row) != len(pairs):
        raise ValueError("duplicate JSON field")
    return row


def records(stream, digest=None):
    while raw := stream.readline(MAX_LINE + 1):
        if len(raw) > MAX_LINE:
            raise ValueError("record exceeds 16 KiB")
        if digest is not None:
            digest.update(raw)
        row = json.loads(raw.decode("utf-8"), object_pairs_hook=unique_fields)
        if not isinstance(row, dict):
            raise ValueError("expected a JSON object")
        yield row


def integer(row, key, low=0, high=2**64 - 1):
    value = row.get(key)
    if type(value) is not int or not low <= value <= high:
        raise ValueError(f"invalid {key}, expected integer in [{low}, {high}]")
    return value


def label(value, field, limit=128):
    if not isinstance(value, str) or not value.strip() or len(value) > limit:
        raise ValueError(f"invalid {field}")
    return value


def update_signals(summary, shapes, signals, fresh, source):
    if not isinstance(signals, dict) or len(summary.keys() | signals.keys()) > 64:
        raise ValueError("expected at most 64 named signals per capture")
    for name, value in signals.items():
        label(name, "signal name", 64)
        stat = summary.setdefault(name, {"samples": 0, "min": None, "max": None})
        if value is None or value == []:
            continue
        vector = isinstance(value, list)
        axes = value if vector else [value]
        if len(axes) > 128 or any(type(v) not in (int, float) or not math.isfinite(v) for v in axes):
            raise ValueError(f"invalid measurement for {name!r}")
        # A repeated frame still declares the shape, but does not contribute extrema.
        shape = len(axes) if vector else 0
        if shapes.setdefault(name, shape) != shape:
            raise ValueError(f"shape changed for {name!r}")
        if not fresh:
            continue
        # FakeIo publishes zero until the first loop statistics window closes.
        if source == "microduck.fake_io" and name == "loop_hz" and value == 0 and not stat["samples"]:
            stat["warmup_samples"] = stat.get("warmup_samples", 0) + 1
            continue
        stat["samples"] += 1
        for key, bound in (("min", min), ("max", max)):
            if stat["samples"] == 1:
                stat[key] = value
            elif vector:
                stat[key] = list(map(bound, stat[key], axes))
            else:
                stat[key] = bound(stat[key], value)


def percentiles(values):
    if not values:
        return None
    values.sort()
    result = {f"p{p}": values[math.ceil(len(values) * p / 100) - 1] for p in (50, 95, 99)}
    return {**result, "max": values[-1]}


def analyze_monitor(stream, *, digest=None):
    """Summarize a bounded claw.monitor.v1 trace, separate from observations."""
    rows = records(stream, digest)
    header = next(rows, {})
    if header.get("schema") != "claw.monitor.v1" or header.keys() != {"schema", "frames"}:
        raise ValueError("expected claw.monitor.v1 header")
    frames = integer(header, "frames", 1, 4096)
    receive_delays, ready_delays, total_delays, intervals, rates = [], [], [], [], []
    captured = ready = 0
    first_missed = last_missed = None
    ended = False
    for row in rows:
        if ended:
            raise ValueError("unexpected data after end marker")
        if row.get("end") is True and len(row) == 1:
            if len(rates) != frames:
                raise ValueError("end marker does not match planned frame count")
            ended = True
            continue
        if (len(rates) == frames
                or row.keys() != {"captured_ns", "received_ns", "ready_ns", "loop_hz", "loop_missed"}):
            raise ValueError("invalid monitor frame")
        stamp = integer(row, "captured_ns", captured + 1)
        received = integer(row, "received_ns", max(stamp, ready))
        ready = integer(row, "ready_ns", received)
        rate = row["loop_hz"]
        if type(rate) not in (int, float) or not 0 <= rate <= sys.float_info.max:
            raise ValueError("expected finite nonnegative loop_hz")
        last_missed = integer(row, "loop_missed", last_missed or 0)
        if first_missed is None:
            first_missed = last_missed
        if captured:
            intervals.append(stamp - captured)
        captured = stamp
        rates.append(rate)
        receive_delays.append(received - stamp)
        ready_delays.append(ready - received)
        total_delays.append(ready - stamp)
    return {
        **header, "status": "complete" if ended else "interrupted",
        "samples": len(rates), "missing_frames": frames - len(rates),
        "captured_to_received_ns": percentiles(receive_delays),
        "received_to_ready_ns": percentiles(ready_delays),
        "captured_to_ready_ns": percentiles(total_delays),
        "capture_interval_ns": percentiles(intervals),
        "loop_hz": {"samples": len(rates), "min": min(rates, default=None), "max": max(rates, default=None)},
        "loop_missed": {"first": first_missed, "last": last_missed,
                        "increase": last_missed - first_missed if rates else None},
    }


class ThresholdWatch:
    """Confirm a scalar condition on two consecutive fresh, on-time observations."""

    def __init__(self, signal, minimum, emit):
        self.signal = label(signal, "signal name", 64)
        if type(minimum) not in (int, float) or not math.isfinite(minimum):
            raise ValueError("expected a finite numeric minimum")
        self.minimum = minimum
        self.emit = emit
        self.previous = None
        self.confirmed = None
        self.confirmed_slot = None
        self.losses = self.recoveries = 0

    def observe(self, row, header, *, usable):
        value = row["signals"].get(self.signal)
        if value is None or value == []:
            return
        if isinstance(value, list):
            raise ValueError(f"watch requires a scalar signal, got {self.signal!r}")
        if not usable:
            return
        slot, stamp = row["slot"], row["captured_ms"]
        met = value >= self.minimum
        previous = self.previous
        self.previous = (slot, stamp, met)
        if previous is None:
            return
        last_slot, last_stamp, last_met = previous
        if slot != last_slot + 1 or stamp - last_stamp >= 2 * header["period_ms"] or met != last_met:
            return
        self.confirmed_slot = slot
        if self.confirmed == met:
            return
        event = "met" if met else "unmet"
        if self.confirmed is True:
            self.losses += 1
            event = "lost"
        elif met and self.losses:
            self.recoveries += 1
            event = "restored"
        self.confirmed = met
        self.emit({
            "event": event, "signal": self.signal, "at_least": self.minimum, "value": value,
            "source": header["source"], "session": row["session"], "sequence": row["sequence"],
            "first_slot": last_slot, "first_captured_ms": last_stamp, "slot": slot, "captured_ms": stamp,
        })

    def result(self, ended, slots):
        state = "unknown"
        if ended and self.confirmed_slot == slots - 1:
            state = "met" if self.confirmed else "unmet"
        return {"signal": self.signal, "at_least": self.minimum, "state": state,
                "confirmed_slot": self.confirmed_slot, "losses": self.losses, "recoveries": self.recoveries}


def analyze(stream, watch=None, *, digest=None, progress_every=None):
    if progress_every is not None and (type(progress_every) is not int or not 1 <= progress_every <= 4096):
        raise ValueError("--progress-every expects an integer in [1, 4096]")
    rows = records(stream, digest)
    header = next(rows, {})
    if (header.get("schema") != "claw.observations.v1"
            or header.keys() != {"schema", "source", "period_ms", "slots"}):
        raise ValueError("expected claw.observations.v1 header")
    label(header["source"], "source")
    slots = integer(header, "slots", 1, 4096)
    period_us = integer(header, "period_ms", 1, 60000) * 1000
    latencies, start_offsets, intervals = [], [], []
    signals, shapes = {}, {}
    session = captured = None
    last_slot = sequence = -1
    errors = repeated = late = late_rpc = finished = 0
    ended = False
    last_progress = 0

    def counts(processed):
        attempts = len(latencies)
        return {
            "attempts": attempts, "samples": attempts - errors - repeated, "missing_slots": processed - attempts,
            "rpc_errors": errors, "late_slots": late, "repeated_captures": repeated,
        }

    def progress(processed, *, final=False):
        nonlocal last_progress
        if progress_every is None or processed == last_progress:
            return
        # One late row can reveal several missed intervals. Emit only the current totals.
        if not final and processed // progress_every == last_progress // progress_every:
            return
        last_progress = processed
        emit({
            "event": "progress", "source": header["source"], "session": session,
            "processed_slots": processed, "slots": slots, **counts(processed),
            "slot_latency_us": latencies[-1] if processed == last_slot + 1 else None,
        })

    for row in rows:
        if ended:
            raise ValueError("unexpected data after end marker")
        if row.get("end") is True and len(row) == 1:
            ended = True
            continue
        slot = integer(row, "slot", last_slot + 1, slots - 1)
        started = integer(row, "started_us", finished)
        if started // period_us != slot:
            raise ValueError(f"start outside slot {slot}")
        latency = integer(row, "latency_us")
        latencies.append(latency)
        start_offsets.append(started - slot * period_us)
        finished = started + latency
        overdue = finished > (slot + 1) * period_us
        late += overdue
        late_rpc += latency > period_us
        last_slot = slot
        if row.keys() == TIMING | {"error"}:
            label(row["error"], "error", MAX_LINE)
            errors += 1
            progress(slot + 1)
            continue
        if row.keys() != TIMING | {"session", "sequence", "captured_ms", "signals"}:
            raise ValueError(f"invalid observation at slot {slot}")
        if session is not None and session != row["session"]:
            raise ValueError(f"session changed at slot {slot}")
        session = label(row["session"], "session")
        sequence = integer(row, "sequence", sequence + 1)
        stamp = integer(row, "captured_ms", captured or 0)
        # Observation IDs can skip when another client reads the same source.
        update_signals(signals, shapes, row["signals"], stamp != captured, header["source"])
        if watch is not None:
            measured = signals.get(watch.signal, {}).get("samples", 0) > 0
            watch.observe(row, header, usable=measured and not overdue and stamp != captured)
        if stamp == captured:
            repeated += 1
        elif captured is not None:
            intervals.append(stamp - captured)
        captured = stamp
        progress(slot + 1)

    progress(slots if ended else last_slot + 1, final=True)
    totals = counts(slots)
    status = "complete"
    if not ended:
        status = "interrupted"
    elif (totals["missing_slots"] or errors or repeated or late or not signals
          or any(s["samples"] + s.get("warmup_samples", 0) < totals["samples"] for s in signals.values())):
        status = "degraded"
    report = {
        **header, "session": session, "status": status, **totals,
        "late_rpc_slots": late_rpc, "late_offset_slots": late - late_rpc,
        "latency_us": percentiles(latencies), "start_offset_us": percentiles(start_offsets),
        "capture_interval_ms": percentiles(intervals), "signals": signals,
    }
    if watch is not None:
        report["condition"] = watch.result(ended, slots)
    return report


def emit(row):
    print(json.dumps(row, allow_nan=False), flush=True)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("file", help="capture path, or - for standard input")
    parser.add_argument("--monitor", action="store_true", help="analyze a native claw.monitor.v1 timing trace")
    parser.add_argument("--watch", nargs=2, metavar=("SIGNAL", "MINIMUM"),
                        help="emit confirmed changes of SIGNAL >= MINIMUM before the final report")
    parser.add_argument("--progress-every", type=int, metavar="N",
                        help="emit cumulative counters every N scheduled slots (1–4096)")
    args = parser.parse_args(argv)
    if args.monitor and (args.watch or args.progress_every is not None):
        parser.error("--monitor does not support --watch or --progress-every")
    try:
        watch = None
        if args.watch:
            signal, minimum = args.watch
            watch = ThresholdWatch(signal, json.loads(minimum), emit)
        analyze_capture = analyze_monitor if args.monitor else analyze
        options = {} if args.monitor else {"watch": watch, "progress_every": args.progress_every}
        if args.file == "-":
            report = analyze_capture(sys.stdin.buffer, **options)
        else:
            with Path(args.file).open("rb") as stream:
                report = analyze_capture(stream, **options)
        emit(report)
    except (OSError, ValueError, OverflowError, RecursionError) as error:
        print(f"error: {error}", file=sys.stderr)
        return 2
    if watch is not None and report["condition"]["state"] != "met":
        return 1
    return 0 if report["status"] == "complete" else 1


if __name__ == "__main__":
    sys.exit(main())
