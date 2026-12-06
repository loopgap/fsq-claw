# Historical NPU overlay input (2026-11-23)

`rk3568-npu.dts` and `../overlay/boot/dtbo/rk3568-npu.dtbo` preserve the
repository's 2026-11-23 test overlay. The source SHA-256 is
`f48901b887bf6d4881bcca57625dedb8e060eb2a8579249f7db861eac85debc2`;
the fixed boot input is listed in `../../SHA256SUMS`.

Both match the original `rk3568-npu-test.dts` / `rk3568-npu-test.dtbo` in the
local `.sisyphus/evidence/npu-20261123/` receipt directory. The original source
metadata is retained, including the “test” title. The file name follows the
RK3568 NPU block; this board uses RK3566. The reserved pool size is 128 MiB.

This is an existing repository customization. No separate imported license
declaration was identified. Keeping this source and fixed binary does not
prove a new compilation, boot, device compatibility, or physical safety.
Future overlay changes require matching rebuilt bytes and applicable device
verification before replacing this boot input.
