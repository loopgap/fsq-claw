# 发布与产物

本文定义源码仓库与发布产物的边界。仓库只保存源码、配置、文档与必要的部署输入资产；二进制、安装包、归档、SBOM、第三方许可清单和校验和统一放进 **GitHub Releases**，不提交进 git，也不放进源码目录。

## 当前状态

- 版本：`0.0.1-beta.1`（`Cargo.toml` 的 `[workspace.package] version` 为唯一版本源）。
- 真实 CI 与合规工具链已执行，但当前候选尚未取得同一干净源码、锁文件和产物绑定的完整通过证据，发布资格仍为 `UNVERIFIED`。局部 SBOM/许可证工具输出及本地检查不等于完整候选验收或外部发布资格。
- `.github/workflows/release-candidate.yml` 目前只生成 **未发布的 workflow artifact**（`release-candidate-<quality_run_id>-<sha>`），并保持 `contents: read` 最小权限；它不直接创建 GitHub Release。

## 产物如何进入 GitHub Release

1. 在 `main` 上确认 `Cargo.toml` 版本与目标标签一致（例如 `v0.0.1-beta.1`），完成质量门禁并取得同一提交的 CI `quality_run_id`。
2. 手动触发 `Release Candidate Promotion` workflow，填入该 `quality_run_id`。它在校验质量证据、CLI 二进制证据和提交绑定后，构建 `claw-gpui` 并组装未发布的 CLI 包、SBOM/许可证材料与严格 manifest。
3. 下载并人工核验 workflow artifact：manifest、SHA-256、SBOM、第三方许可证与 `LICENSE`（MITNC-1.0）必须齐全且与提交绑定。
4. 由维护者创建 GitHub Release（beta 标记为 pre-release），把核验后的包与校验和作为 Release assets 上传。示例：

   ```bash
   gh release create v0.0.1-beta.1 \
     --prerelease \
     --title "fsq-claw v0.0.1-beta.1" \
     --notes-file <release-notes.md> \
     <bundle-dir>/claw-*.tar.gz <bundle-dir>/claw-*.zip \
     <bundle-dir>/SHA256SUMS <bundle-dir>/sbom.cdx.json \
     <bundle-dir>/THIRD_PARTY_LICENSES.html <bundle-dir>/license-manifest.json
   ```

5. 任何构建/暂存都放在仓库外或 `.tmp/`；不要用 `git add -f` 把 `dist/`、`release/`、压缩包、安装器或二进制对象带入源码树。`.gitignore` 已排除 `/dist/`、`/release/`、`/release-artifacts/` 以及常见安装包/归档扩展名。

## 后续自动化边界

如果以后要把上传步骤自动化，应新增一个独立的手动 `workflow_dispatch` workflow，只负责把**已批准运行**的候选 artifact 附加到指定 tag 的 Release；该 workflow 才申请 `contents: write`。不要放宽 `release-candidate.yml` 现有的最小权限，也不要把未经验证的构建输出直接发布。发布流程仍受 `docs/QUALITY_GATES.md` 与仓库治理门禁约束。

## 构建依赖与复现

依赖的预计支持范围、推荐版本与复现 pin 见[开发工具链](DEV.md#开发工具链)。发布候选固定 Rust 1.100.1、Python 3.15.3；合规工具固定 cargo-cyclonedx 0.5.9 与 cargo-about 0.9.1。推荐的本机 stable 或依赖声明中的兼容版本范围不能替代这些 pin。Rust 依赖按 `Cargo.lock` 复现，Microduck 上游锁与 Linux 私有部署 SDK 独立管理；升级须重新取得匹配证据。

## 许可材料

- 项目许可：`MIT + NO CLAUDE License (MITNC-1.0)`，见根目录 [`LICENSE`](../LICENSE) 与 <https://github.com/the-shop/mitnc>。
- 第三方依赖保留各自许可；发布包必须附带由 `scripts/generate-release-compliance.py` 生成的第三方许可清单与 SBOM。