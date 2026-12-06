#!/usr/bin/env python3
"""CPU ONNX Runtime smoke test for the staged Microduck model assets.

This is not a camera, NPU, or robot test.  It runs the real ONNX Runtime with
the same model files and the same 50x63 pickup-detector layout used by
duck-control.  Synthetic/serialized rows exercise the ring buffer and the
model's input/output contract; no hardware is required.
"""
from __future__ import annotations

import json
import math
import sys
from pathlib import Path

import numpy as np
import onnxruntime as ort

ROOT = Path("/opt/fsq-claw")
MODELS = ROOT / "models"
FIXTURES = ROOT / "tests" / "fixtures"
MIN_ORT = (1, 23)
FEAT_LEN = 63
WINDOW = 50


def fail(message: str) -> None:
    print(f"onnx smoke: FAIL: {message}", file=sys.stderr)
    raise SystemExit(1)


def session(path: Path) -> ort.InferenceSession:
    if not path.is_file():
        fail(f"missing model: {path}")
    options = ort.SessionOptions()
    options.intra_op_num_threads = 1
    options.inter_op_num_threads = 1
    options.log_severity_level = 3
    try:
        return ort.InferenceSession(
            str(path), sess_options=options, providers=["CPUExecutionProvider"]
        )
    except Exception as error:  # pragma: no cover - diagnostic path
        fail(f"cannot load {path}: {error}")


class PickupRing:
    """Oldest-first window, matching duck-control's pickup detector."""

    def __init__(self) -> None:
        self.rows = np.zeros((WINDOW, FEAT_LEN), dtype=np.float32)
        self.next = 0
        self.filled = 0

    def observe(self, row: np.ndarray) -> np.ndarray | None:
        if row.shape != (FEAT_LEN,):
            fail(f"pickup row shape {row.shape}, expected ({FEAT_LEN},)")
        self.rows[self.next] = row
        self.next = (self.next + 1) % WINDOW
        self.filled = min(self.filled + 1, WINDOW)
        if self.filled < WINDOW:
            return None
        return np.concatenate((self.rows[self.next :], self.rows[: self.next]), axis=0)


def pickup(raw: dict, case: str) -> None:
    window = raw.get(case)
    if not isinstance(window, dict):
        fail(f"fixture is missing case {case!r}")
    rows = np.asarray(window["window"], dtype=np.float32)
    if rows.shape != (WINDOW, FEAT_LEN):
        fail(f"{case}: fixture shape {rows.shape}, expected {(WINDOW, FEAT_LEN)}")
    want = float(window["p_held"])

    model = session(MODELS / "pickup_detector.onnx")
    inputs = model.get_inputs()
    if len(inputs) != 1 or inputs[0].name != "features":
        fail(f"pickup inputs are not the expected 'features' tensor: {[i.name for i in inputs]}")
    if inputs[0].shape != [1, WINDOW, FEAT_LEN]:
        fail(f"pickup input shape {inputs[0].shape}, expected [1, {WINDOW}, {FEAT_LEN}]")

    ring = PickupRing()
    score = None
    for row in rows:
        score = ring.observe(row)
    if score is None:
        fail(f"{case}: model was never shown a complete window")
    output = model.run(None, {"features": score.reshape(1, WINDOW, FEAT_LEN)})[0]
    value = float(np.asarray(output).reshape(-1)[0])
    if not math.isfinite(value):
        fail(f"{case}: non-finite score {value}")
    if abs(value - want) > 2e-3:
        fail(f"{case}: score {value}, expected {want} +/- 2e-3")
    print(f"onnx pickup {case}: p_held={value:.6f} (fixture {want:.6f}) PASS")


def pet_smoke() -> None:
    model = session(MODELS / "pet_detect.onnx")
    feeds = {}
    for item in model.get_inputs():
        shape = []
        for dim in item.shape:
            shape.append(1 if not isinstance(dim, int) or dim <= 0 else dim)
        feeds[item.name] = np.zeros(shape, dtype=np.float32)
    outputs = model.run(None, feeds)
    if not outputs:
        fail("pet detector returned no outputs")
    for index, output in enumerate(outputs):
        array = np.asarray(output)
        if array.size == 0 or not np.isfinite(array).all():
            fail(f"pet detector output {index} is empty or non-finite")
    print(f"onnx pet_detect load/run: {len(outputs)} finite output(s) PASS")


def yolo_optional() -> None:
    model_path = MODELS / "duck_detect.onnx"
    if not model_path.is_file():
        print("onnx yolo duck_detect: SKIP (optional model asset not staged)")
        return
    model = session(model_path)
    inputs = model.get_inputs()
    if len(inputs) != 1:
        fail(f"YOLO inputs: expected one image tensor, got {[i.name for i in inputs]}")
    shape = inputs[0].shape
    if len(shape) == 4:
        feeds = {inputs[0].name: np.zeros([1, shape[1], shape[2], shape[3]], dtype=np.float32)}
    else:
        fail(f"YOLO input shape is not NCHW: {shape}")
    outputs = model.run(None, feeds)
    if not outputs or not np.isfinite(np.asarray(outputs[0])).all():
        fail("YOLO returned no finite output")
    print(f"onnx yolo duck_detect: input={shape} output={np.asarray(outputs[0]).shape} PASS")


def main() -> None:
    version = tuple(int(part) for part in ort.__version__.split(".")[:2])
    if version < MIN_ORT:
        fail(f"onnxruntime {ort.__version__} is below {MIN_ORT[0]}.{MIN_ORT[1]}")
    print(f"onnxruntime {ort.__version__}; numpy {np.__version__}")

    raw = json.loads((FIXTURES / "pickup_windows.json").read_text())
    pickup(raw, "walking")
    pickup(raw, "held")

    # Walking rows followed by a full held window: this is the wrapped-window
    # path in duck-control, not a fresh buffer.
    walking = np.asarray(raw["walking"]["window"], dtype=np.float32)
    held = np.asarray(raw["held"]["window"], dtype=np.float32)
    ring = PickupRing()
    for row in walking[:17]:
        ring.observe(row)
    score = None
    for row in held:
        score = ring.observe(row)
    if score is None:
        fail("wrapped window never filled")
    model = session(MODELS / "pickup_detector.onnx")
    value = float(np.asarray(model.run(None, {"features": score.reshape(1, WINDOW, FEAT_LEN)})[0]).reshape(-1)[0])
    want = float(raw["held"]["p_held"])
    if abs(value - want) > 2e-3:
        fail(f"wrapped window score {value}, expected {want} +/- 2e-3")
    print(f"onnx pickup wrapped window: p_held={value:.6f} PASS")

    pet_smoke()
    yolo_optional()
    print("onnx model smoke PASS")


if __name__ == "__main__":
    main()
