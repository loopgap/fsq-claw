# 发布与产物

[候选发布工作流](../.github/workflows/release-candidate.yml) 生成供维护者核验的 Actions artifact。它只有 `contents: read` 和 `actions: read` 权限，清单始终记录 `published: false`、`publicationEligible: false`。对外分发由维护者在独立验收后通过 GitHub Releases 执行。归档、校验和及合规材料放在 `.tmp/` 或仓库外。

## 选择主线运行

在仓库根目录用 Bash 和已登录的 `gh` 操作。选择 `main` 上目标提交的成功 CI，确认 `Quality Gate Evidence` 中 `status` 为 `VERIFIED`、`score` 为 `100`、`releaseEligible` 为 `true`。核对本地完整门禁、提交与锁文件记录，验收规则见[质量门禁](QUALITY_GATES.md)。

```bash
gh run list --workflow quality.yml --branch main --event push \
  --json databaseId,headSha,status,conclusion,url
```

将 `quality_run_id` 设为选中运行的 `databaseId`。在 `main` 仍指向该 SHA 时触发候选工作流。工作流会再次核对仓库、工作流、分支、提交、运行次数和结论。

```bash
commit=$(gh run view "$quality_run_id" --json headSha --jq .headSha)
gh workflow run release-candidate.yml --ref main -f quality_run_id="$quality_run_id"
gh run list --workflow release-candidate.yml --branch main --commit "$commit"
```

## 下载并核验候选

将 `rc_run_id` 设为上一步新触发的候选运行 ID。两个运行 ID 分别指向 CI 和候选打包。下载到新的空目录。

```bash
gh run watch "$rc_run_id" --exit-status && \
  gh run download "$rc_run_id" --name "release-candidate-$quality_run_id-$commit" \
    --dir ".tmp/rc-$rc_run_id"
```

以 `release-candidate-manifest.json` 为核验入口。先核对 `commit`、`checkedOutCommit`、`qualityRunId`、`lockfiles` 和来源信息，再逐项核对以下文件。

| 内容 | 核验项 |
|---|---|
| `claw-*.tar.gz` 和 `claw-*.zip` | Linux 与 Windows x86-64 各有 `pc-agent`、`minimal` 两包，另有 Linux AArch64 运行包。逐项比对 `artifacts` 中的 `packageFile`、`packageSizeBytes` 和 `packageSha256`。 |
| `quality-run-provenance.json`、`sbom-tool-versions.json` | 比对来源记录、工具版本、工具与文件摘要。 |
| `rust.cdx.json`、`sbom-index.json` | 核对 Rust CycloneDX SBOM、索引中的源码和依赖输入及清单 `metadata` 中的 SHA-256。 |
| `LICENSE`、`THIRD_PARTY_LICENSES.html`、`license-manifest.json` | 核对项目许可、第三方许可清单及对应摘要。 |

按[各平台包体上限](QUALITY_GATES.md#binary-size-budgets)核对宿主二进制。AArch64 运行包还包含网关和私有 SQLite 库，清单另记整包大小与 SHA-256。

工作流单独构建 Windows `claw-gpui`。候选包覆盖上表所列的 CLI 和运行时，安装器、签名、原生启动和适用的硬件验收需另行取得证据。

## 人工发布

维护者核准候选后，按 [`Cargo.toml`](../Cargo.toml) 的 `[workspace.package].version` 核对远端标签 `v<version>` 指向目标提交，将标签名存入 `tag`，将发布说明文件的绝对路径存入 `notes`。以下示例适用于 beta 版本，使用 GNU `sha256sum`。

在新的下载目录中确认五个归档文件和五份合规文件与候选清单一致，然后为这些公开附件生成 `SHA256SUMS`。留存原始候选清单与来源证据备查。

```bash
cd ".tmp/rc-$rc_run_id" &&
assets=(claw-*.tar.gz claw-*.zip LICENSE rust.cdx.json sbom-index.json
        THIRD_PARTY_LICENSES.html license-manifest.json) &&
sha256sum -- "${assets[@]}" > SHA256SUMS && sha256sum --check --strict SHA256SUMS
```

校验通过后，在同一 Bash 会话中发布到已核对的标签。

```bash
gh release create "$tag" --repo loopgap/fsq-claw --verify-tag --prerelease \
  --title "fsq-claw $tag" --notes-file "$notes" "${assets[@]}" SHA256SUMS
```

## 构建依赖与复现

依赖的预计支持范围、推荐版本与复现 pin 见[开发工具链](DEV.md#开发工具链)。发布候选固定 Rust 1.100.1、Python 3.15.3；合规工具固定 cargo-cyclonedx 0.5.9 与 cargo-about 0.9.1。工作流在校验质量证据后使用 `cargo fetch --locked` 准备依赖，再由生成器离线组装合规材料。Microduck 上游锁与 Linux 私有部署 SDK 独立管理。升级依赖后需重新取得匹配证据。

## 许可材料

- 项目许可：`MIT + NO CLAUDE License (MITNC-1.0)`，见根目录 [`LICENSE`](../LICENSE) 与 <https://github.com/the-shop/mitnc>。
- 第三方依赖保留各自许可；发布包必须附带由 `scripts/generate-release-compliance.py` 生成的第三方许可清单与 SBOM。
