# CPU ONNX assets

These are build-time inputs, extracted into the image; they are not downloaded
on the board.

| Asset | Source | SHA-256 |
| --- | --- | --- |
| onnxruntime-1.32.0-cp311-cp311-manylinux_2_28_aarch64.whl | PyPI onnxruntime 1.32.0, MIT; local input, excluded from Git | `../SHA256SUMS` |
| pickup_detector.onnx | Microduck `duck-control/models/pickup_detector.onnx` | `../SHA256SUMS` |
| pickup_windows.json | Microduck `duck-control/tests/fixtures/pickup_windows.json` | `../SHA256SUMS` |
| pet_detect.onnx | Microduck `pet-detect/models/pet_detect.onnx` | `../SHA256SUMS` |

The three Microduck files match commit
`d13be2c1a2f4b1e0b0e499b08b92f870518b1384` of
`https://github.com/pollen-robotics/microduck.git`. The upstream root license is
preserved in [LICENSE.microduck](LICENSE.microduck) (Apache-2.0); no separate
asset license was found at that commit. Keep these small model and fixture
inputs in Git.

The wheel stays at this exact local path so the existing image build can use
it offline. From the repository root, obtain only the pinned distribution:

```sh
python3 -m pip download --index-url https://pypi.org/simple \
  --only-binary=:all: --no-deps --implementation cp --python-version 311 \
  --abi cp311 --platform manylinux_2_28_aarch64 \
  --dest deploy/radxa-zero3w/assets onnxruntime==1.32.0
cd deploy/radxa-zero3w
sha256sum --check SHA256SUMS
```

On 2026-12-06, this wheel matched both local historical image manifests;
ZIP CRC and all 322 hashed RECORD entries validated. The official PyPI
metadata request failed TLS authentication, so registry hash verification
remains unverified. The retrieval command above does not replace that check.
Its archive includes `onnxruntime/LICENSE` and
`onnxruntime/ThirdPartyNotices.txt`; preserve these when extracting it.
Do not update the version or checksum to accept a different file silently.

The runtime is aarch64 CPU-only. It is used by test_onnx_models.py and is
pointed to by robotd's ORT_DYLIB_PATH. The optional YOLO duck_detect.onnx /
duck_detect.rknn, RKNN vendor runtime and camera/mediad path are not staged.
