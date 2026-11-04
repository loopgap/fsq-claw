# Ollama Integration Tests

本目录包含使用 Ollama 进行集成测试的脚本和配置。

## 前提条件

1. 安装 Ollama: https://ollama.ai
2. 确保 Ollama 服务运行: `ollama serve`

## 使用方法

### PowerShell (Windows)

```powershell
# 下载模型并运行测试
.\run_tests.ps1

# 仅下载模型
.\run_tests.ps1 -DownloadOnly

# 运行特定测试
.\run_tests.ps1 -TestName "test_basic_chat"
```

### Bash (Linux/macOS)

```bash
# 下载模型并运行测试
./run_tests.sh

# 仅下载模型
./run_tests.sh --download-only

# 运行特定测试
./run_tests.sh --test-name "test_basic_chat"
```

## 测试内容

1. **基本聊天测试** - 验证基本对话功能
2. **工具调用测试** - 验证工具调用功能
3. **上下文压缩测试** - 验证 token-based 上下文管理
4. **流式响应测试** - 验证流式输出功能

## NPU 支持

如果您的硬件支持 NPU（如 Intel Meteor Lake 或 Qualcomm Snapdragon X Elite），Ollama 会自动使用 NPU 加速。

## 模型选择

默认使用 `qwen2.5:0.5b`（约 400MB），适合快速测试。可在脚本中修改 `MODEL_NAME` 变量使用其他模型。

## 注意事项

- 测试脚本、配置和本说明受版本控制；模型下载、临时输出和本机服务状态不进入仓库
- 模型文件存储在 Ollama 默认目录（通常在 `~/.ollama/models`）
- 首次运行需要下载模型，请确保网络连接正常
