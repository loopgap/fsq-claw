# Ollama API smoke tests

这是手动运行的 Ollama API 检查，不属于 Claw 执行器、真实工具调用、上下文压缩或设备/HIL 的验收证据。测试复用已经运行的 Ollama 服务；缺少模型时会显式调用其本地 CLI 下载模型。

```text
python -B tests/ollama/run_tests.py
python -B tests/ollama/run_tests.py --download-only
python -B tests/ollama/run_tests.py --test-name test_basic_chat
python -B tests/ollama/run_tests.py --model-name qwen2.5:0.5b --ollama-url http://localhost:11434
```

跨平台入口仅这一份 Python 实现。检查包括非空回复、完整流式终态、API context 传递和 JSON 生成；保留历史选择器 `test_tool_calling`，但它只检查 JSON 字段，不声称测试了工具执行。单测失败和未知选择器均返回非零退出码。模型、日志和本机服务数据不纳入版本控制。本轮迁移没有启动模型服务或下载模型。
