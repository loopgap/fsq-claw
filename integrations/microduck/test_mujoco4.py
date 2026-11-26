"""Check MuJoCo 4's native engine and a real headless contact simulation."""

import argparse
import hashlib
import json
import pathlib
import sys
import time

import mujoco
import numpy as np


parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("model", nargs="?", type=pathlib.Path, help="optional robot MJCF to load")
args = parser.parse_args()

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
print(json.dumps(result, sort_keys=True))
