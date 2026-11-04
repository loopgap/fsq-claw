# Ollama Integration Test Script for Claw
# 使用 Ollama 进行集成测试

param(
    [string]$ModelName = "qwen2.5:0.5b",
    [string]$OllamaUrl = "http://localhost:11434",
    [switch]$DownloadOnly,
    [string]$TestName = ""
)

# 设置错误处理
$ErrorActionPreference = "Stop"

# 颜色输出函数
function Write-ColorOutput {
    param(
        [string]$Message,
        [string]$Color = "White"
    )
    Write-Host $Message -ForegroundColor $Color
}

# 检查 Ollama 是否安装
function Test-OllamaInstalled {
    try {
        $null = Get-Command ollama -ErrorAction Stop
        return $true
    } catch {
        return $false
    }
}

# 检查 Ollama 服务是否运行
function Test-OllamaRunning {
    try {
        $response = Invoke-WebRequest -Uri "$OllamaUrl/api/tags" -Method Get -UseBasicParsing -TimeoutSec 5
        return $response.StatusCode -eq 200
    } catch {
        return $false
    }
}

# 下载模型
function Download-Model {
    Write-ColorOutput "正在下载模型: $ModelName" "Yellow"
    
    try {
        # 检查模型是否已存在
        $response = Invoke-WebRequest -Uri "$OllamaUrl/api/show" -Method Post -Body (@{name=$ModelName} | ConvertTo-Json) -ContentType "application/json" -UseBasicParsing -TimeoutSec 10
        Write-ColorOutput "模型已存在: $ModelName" "Green"
        return $true
    } catch {
        # 模型不存在，下载它
        Write-ColorOutput "模型不存在，开始下载..." "Yellow"
        
        try {
            # 使用 ollama pull 命令下载
            $process = Start-Process -FilePath "ollama" -ArgumentList "pull", $ModelName -Wait -PassThru -NoNewWindow
            if ($process.ExitCode -eq 0) {
                Write-ColorOutput "模型下载完成: $ModelName" "Green"
                return $true
            } else {
                Write-ColorOutput "模型下载失败" "Red"
                return $false
            }
        } catch {
            Write-ColorOutput "下载模型时出错: $_" "Red"
            return $false
        }
    }
}

# 测试基本聊天
function Test-BasicChat {
    Write-ColorOutput "测试基本聊天功能..." "Cyan"
    
    $testPrompt = "你好，请用一句话介绍自己。"
    
    try {
        $body = @{
            model = $ModelName
            prompt = $testPrompt
            stream = $false
        } | ConvertTo-Json
        
        $response = Invoke-WebRequest -Uri "$OllamaUrl/api/generate" -Method Post -Body $body -ContentType "application/json" -UseBasicParsing -TimeoutSec 30
        $result = $response.Content | ConvertFrom-Json
        
        if ($result.response) {
            Write-ColorOutput "✓ 基本聊天测试通过" "Green"
            Write-ColorOutput "  响应: $($result.response)" "Gray"
            return $true
        } else {
            Write-ColorOutput "✗ 基本聊天测试失败: 无响应" "Red"
            return $false
        }
    } catch {
        Write-ColorOutput "✗ 基本聊天测试失败: $_" "Red"
        return $false
    }
}

# 测试流式响应
function Test-StreamingResponse {
    Write-ColorOutput "测试流式响应功能..." "Cyan"
    
    $testPrompt = "请用三个词描述 Rust 语言。"
    
    try {
        $body = @{
            model = $ModelName
            prompt = $testPrompt
            stream = $true
        } | ConvertTo-Json
        
        $response = Invoke-WebRequest -Uri "$OllamaUrl/api/generate" -Method Post -Body $body -ContentType "application/json" -UseBasicParsing -TimeoutSec 30
        $lines = $response.Content -split "`n"
        
        $tokenCount = 0
        foreach ($line in $lines) {
            if ($line.Trim() -ne "") {
                try {
                    $json = $line | ConvertFrom-Json
                    if ($json.response) {
                        $tokenCount++
                    }
                } catch {
                    # 忽略解析错误
                }
            }
        }
        
        if ($tokenCount -gt 0) {
            Write-ColorOutput "✓ 流式响应测试通过 (收到 $tokenCount 个 token)" "Green"
            return $true
        } else {
            Write-ColorOutput "✗ 流式响应测试失败: 无 token" "Red"
            return $false
        }
    } catch {
        Write-ColorOutput "✗ 流式响应测试失败: $_" "Red"
        return $false
    }
}

# 测试上下文窗口
function Test-ContextWindow {
    Write-ColorOutput "测试上下文窗口功能..." "Cyan"
    
    # 发送多条消息测试上下文
    $messages = @(
        "我的名字是 Claw。",
        "我是一个 AI 助手。",
        "请记住我的名字。"
    )
    
    $context = @()
    $success = $true
    
    foreach ($msg in $messages) {
        try {
            $body = @{
                model = $ModelName
                prompt = $msg
                context = $context
                stream = $false
            } | ConvertTo-Json
            
            $response = Invoke-WebRequest -Uri "$OllamaUrl/api/generate" -Method Post -Body $body -ContentType "application/json" -UseBasicParsing -TimeoutSec 30
            $result = $response.Content | ConvertFrom-Json
            
            if ($result.context) {
                $context = $result.context
            }
            
            Write-ColorOutput "  发送: $msg" "Gray"
            Write-ColorOutput "  响应: $($result.response)" "Gray"
        } catch {
            Write-ColorOutput "✗ 上下文窗口测试失败: $_" "Red"
            $success = $false
            break
        }
    }
    
    if ($success) {
        Write-ColorOutput "✓ 上下文窗口测试通过 (上下文大小: $($context.Count))" "Green"
        return $true
    }
    
    return $false
}

# 测试工具调用（模拟）
function Test-ToolCalling {
    Write-ColorOutput "测试工具调用功能..." "Cyan"
    
    $testPrompt = "请用 JSON 格式返回一个包含 'name' 和 'value' 字段的对象。"
    
    try {
        $body = @{
            model = $ModelName
            prompt = $testPrompt
            stream = $false
            format = "json"
        } | ConvertTo-Json
        
        $response = Invoke-WebRequest -Uri "$OllamaUrl/api/generate" -Method Post -Body $body -ContentType "application/json" -UseBasicParsing -TimeoutSec 30
        $result = $response.Content | ConvertFrom-Json
        
        # 尝试解析 JSON 响应
        try {
            $jsonResponse = $result.response | ConvertFrom-Json
            if ($jsonResponse.name -and $jsonResponse.value) {
                Write-ColorOutput "✓ 工具调用测试通过" "Green"
                Write-ColorOutput "  响应: $($result.response)" "Gray"
                return $true
            } else {
                Write-ColorOutput "✗ 工具调用测试失败: JSON 格式不正确" "Red"
                return $false
            }
        } catch {
            Write-ColorOutput "✗ 工具调用测试失败: 无法解析 JSON 响应" "Red"
            return $false
        }
    } catch {
        Write-ColorOutput "✗ 工具调用测试失败: $_" "Red"
        return $false
    }
}

# 运行所有测试
function Run-AllTests {
    $results = @{}
    
    $results["basic_chat"] = Test-BasicChat
    $results["streaming"] = Test-StreamingResponse
    $results["context"] = Test-ContextWindow
    $results["tool_calling"] = Test-ToolCalling
    
    return $results
}

# 主函数
function Main {
    Write-ColorOutput "=== Claw Ollama 集成测试 ===" "Magenta"
    Write-ColorOutput "模型: $ModelName" "White"
    Write-ColorOutput "Ollama URL: $OllamaUrl" "White"
    Write-ColorOutput ""
    
    # 检查 Ollama 安装
    if (-not (Test-OllamaInstalled)) {
        Write-ColorOutput "错误: 未找到 Ollama，请先安装 Ollama" "Red"
        Write-ColorOutput "安装指南: https://ollama.ai" "Yellow"
        exit 1
    }
    
    # 检查 Ollama 服务
    if (-not (Test-OllamaRunning)) {
        Write-ColorOutput "错误: Ollama 服务未运行" "Red"
        Write-ColorOutput "请运行: ollama serve" "Yellow"
        exit 1
    }
    
    Write-ColorOutput "✓ Ollama 服务已连接" "Green"
    
    # 下载模型
    if (-not (Download-Model)) {
        Write-ColorOutput "错误: 模型下载失败" "Red"
        exit 1
    }
    
    # 如果仅下载模式，退出
    if ($DownloadOnly) {
        Write-ColorOutput "模型下载完成，退出" "Green"
        exit 0
    }
    
    Write-ColorOutput ""
    Write-ColorOutput "开始运行测试..." "Yellow"
    Write-ColorOutput ""
    
    # 运行测试
    if ($TestName) {
        # 运行特定测试
        switch ($TestName) {
            "test_basic_chat" { Test-BasicChat }
            "test_streaming" { Test-StreamingResponse }
            "test_context" { Test-ContextWindow }
            "test_tool_calling" { Test-ToolCalling }
            default { Write-ColorOutput "未知测试: $TestName" "Red" }
        }
    } else {
        # 运行所有测试
        $results = Run-AllTests
        
        # 显示结果摘要
        Write-ColorOutput ""
        Write-ColorOutput "=== 测试结果摘要 ===" "Magenta"
        
        $passed = ($results.Values | Where-Object { $_ -eq $true }).Count
        $failed = ($results.Values | Where-Object { $_ -eq $false }).Count
        $total = $results.Count
        
        foreach ($test in $results.GetEnumerator()) {
            $status = if ($test.Value) { "✓ 通过" } else { "✗ 失败" }
            $color = if ($test.Value) { "Green" } else { "Red" }
            Write-ColorOutput "  $($test.Key): $status" $color
        }
        
        Write-ColorOutput ""
        Write-ColorOutput "总计: $total, 通过: $passed, 失败: $failed" $(if ($failed -eq 0) { "Green" } else { "Red" })
        
        # 返回退出码
        if ($failed -gt 0) {
            exit 1
        }
    }
}

# 运行主函数
Main
