"""Check MuJoCo 4's native engine and a real headless contact simulation."""

import argparse
import hashlib
import json
import pathlib
import sys
import time
import uuid

import mujoco
import numpy as np


def write_contact_trace(model, path, lift):
    """Sample the same drop with or without a single disturbance at 500 ms."""
    data = mujoco.MjData(model)
    session = uuid.uuid4().hex
    header = {"schema": "claw.observations.v1", "source": "mujoco.sphere_plane", "slots": 100, "period_ms": 10}
    period_ns = header["period_ms"] * 1_000_000
    with path.open("x", encoding="utf-8") as trace:
        print(json.dumps(header), file=trace)
        origin = time.monotonic_ns()
        for slot in range(header["slots"]):
            target = origin + slot * period_ns
            delay = target - time.monotonic_ns()
            if delay > 0:
                time.sleep(delay / 1e9)
            started = time.monotonic_ns()
            if lift and slot == 50:
                assert data.ncon > 0 and abs(data.time - 0.5) < 1e-10, "expected contact before lift"
                data.qvel[2] = 1.0
            mujoco.mj_step(model, data, nstep=5)
            mujoco.mj_forward(model, data)  # Refresh contacts at the integrated position.
            if lift and slot == 50:
                assert data.ncon == 0, "sphere did not lift off"
            # Advance physics even when the host missed this observation slot.
            if not target <= started < target + period_ns:
                continue
            signals = {"position_m": data.qpos[:3].tolist(), "velocity_m_s": data.qvel[:3].tolist(),
                       "contacts": data.ncon}
            row = {
                "slot": slot, "started_us": (started - origin) // 1000,
                "latency_us": (time.monotonic_ns() - started) // 1000,
                "session": session, "sequence": (slot + 1) * 5,
                "captured_ms": round(data.time * 1000), "signals": signals,
            }
            print(json.dumps(row, allow_nan=False), file=trace)
        assert data.ncon > 0 and abs(data.time - 1.0) < 1e-10, "expected contact after landing"
        print(json.dumps({"end": True}), file=trace)
    return {"session": session, "lift_at_ms": 500 if lift else None,
            "sha256": hashlib.sha256(path.read_bytes()).hexdigest()}


parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("model", nargs="?", type=pathlib.Path, help="optional robot MJCF to load")
parser.add_argument("--contact-trace", type=pathlib.Path, help="new NDJSON file for the sphere drop")
parser.add_argument("--lift", action="store_true", help="set upward velocity to 1 m/s at 500 ms in the trace")
args = parser.parse_args()
if args.lift and not args.contact_trace:
    parser.error("--lift requires --contact-trace")

assert sys.version_info >= (3, 11), "MuJoCo 4 requires Python 3.11 or newer"
assert mujoco.__version__ == "4.0.0", mujoco.__version__
assert mujoco.mj_versionString() == "4.0.0", mujoco.mj_versionString()

model = mujoco.MjModel.from_xml_string("""
<mujoco>
  <option timestep="0.002" jacobian="sparse" solver="Newton"/>
  <worldbody>
    <geom type="plane" size="2 2 0.1"/>
    <body pos="0 0 0.12">
      <freejoint/>
      <geom type="sphere" size="0.05" mass="1"/>
    </body>
  </worldbody>
</mujoco>
""")
data = mujoco.MjData(model)
max_contacts = 0
started = time.perf_counter()
for _ in range(500):
    mujoco.mj_step(model, data)
    assert np.isfinite(data.qpos).all(), "non-finite position"
    assert np.isfinite(data.qvel).all(), "non-finite velocity"
    max_contacts = max(max_contacts, data.ncon)
elapsed_ms = (time.perf_counter() - started) * 1000
assert max_contacts > 0, "the contact solver was never exercised"
assert data.qpos[2] > 0, "the sphere fell through the plane"
assert abs(data.time - 1.0) < 1e-10, data.time

result = {
    "python": sys.version.split()[0],
    "python_executable": sys.executable,
    "mujoco": mujoco.__version__,
    "native_engine": mujoco.mj_versionString(),
    "module": mujoco.__file__,
    "steps": 500,
    "simulation_seconds": data.time,
    "max_contacts": max_contacts,
    "wall_ms": elapsed_ms,
    "solver": "Newton",
    "jacobian": "sparse",
}
if args.model:
    robot = mujoco.MjModel.from_xml_path(str(args.model.resolve()))
    result["robot_model"] = {
        "path": str(args.model.resolve()),
        "sha256": hashlib.sha256(args.model.read_bytes()).hexdigest(),
        "joints": robot.njnt,
        "sites": robot.nsite,
        "positions": robot.nq,
        "velocities": robot.nv,
    }
if args.contact_trace:
    try:
        result["contact_trace"] = write_contact_trace(model, args.contact_trace, args.lift)
    except OSError as error:
        parser.error(str(error))
print(json.dumps(result, sort_keys=True))
