# payload —— 要部署到板上的全部产物（生成物，不入版本控制）

本目录是**唯一的交付物落点**：打包与板端脚本都归拢在这里，不再散落在 `.tmp/` 或别处。
目录内容由 `../stage-payload.sh` 生成，**不要手工编辑**。

    payload/
    ├── bundle/                 deploy-bundle.sh 的原样输出（bin/ lib/claw/ config/ docs/
    │                           FILE-COUNT.txt MANIFEST-sha256.txt）——MANIFEST 是它自己的权威清单
    ├── board/                  上板要用的脚本与单元（board.env、preflight-board.sh、
    │                           install-board.sh、systemd/、README.md）
    ├── SHA256-INDEX.txt        上面两者的整体校验清单（传输后先对这份）
    └── previous-<时间戳>-<pid>/ 最近一份上一次产物与原索引（用于本地回滚）

## 生成

    # 宿主机或构建镜像内，产物已构建完成时：
    bash deploy/radxa-zero3w/stage-payload.sh \
      --bin-dir .tmp/microduck-linux-build/aarch64-unknown-linux-gnu/bin \
      --lib-src .tmp/microduck-linux-build/aarch64-unknown-linux-gnu

打包过程包含 ELF 身份校验、RUNPATH 布局校验与启动检查，任一失败都会保留当前 payload。提交新版本前，脚本要求现有 `bundle/`、`board/` 与 `SHA256-INDEX.txt` 完整匹配；随后复制三者到唯一命名的 `previous-<时间戳>-<pid>/`，校验副本并同步到存储，再使当前索引失效、替换内容，最后发布新索引。索引是当前 payload 的提交标记：缺失或校验失败时不得传输或安装。提交被中断后，先在 previous 目录中校验原索引，再用该目录的完整三件套恢复；若顶层有不完整的新文件，先移到单独恢复目录保留现场。
`stage-payload.sh` 不自动清理 previous。为保持交付目录 fresh，只保留最近一份 previous；更旧版本由维护者按单一已确认路径移到 `.tmp/deploy-payload-archive-<时间戳>/`，不要在 staging 尚未结束时清理。

## 上板

    scp -r deploy/radxa-zero3w/payload/bundle  radxa:/tmp/fsq-claw-bundle
    scp -r deploy/radxa-zero3w/payload/board   radxa:/tmp/fsq-claw-board
    ssh radxa 'cd /tmp && sha256sum --check /tmp/fsq-claw-index.txt'   # 传过去时一并带 SHA256-INDEX.txt
    ssh radxa 'bash /tmp/fsq-claw-board/preflight-board.sh'
    ssh radxa 'bash /tmp/fsq-claw-board/install-board.sh --bundle /tmp/fsq-claw-bundle'          # dry-run
    ssh radxa 'sudo bash /tmp/fsq-claw-board/install-board.sh --bundle /tmp/fsq-claw-bundle --apply'

## 为什么不进版本控制

`bundle/` 与 `board/` 是构建产物（含 6 MB 级二进制），按仓库规范"生成物不入库"：
`.gitignore` 只放行本 README。可复现的是**生成命令**与**构建输入**（锁文件 + 镜像 + 脚本），
不是这几兆字节的二进制；SHA256-INDEX.txt 让每次交付可校验。
