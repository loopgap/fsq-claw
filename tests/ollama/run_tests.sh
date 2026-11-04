#!/bin/bash
# Ollama Integration Test Script for Claw
# 使用 Ollama 进行集成测试

set -e

# 默认配置
MODEL_NAME="${MODEL_NAME:-qwen2.5:0.5b}"
OLLAMA_URL="${OLLAMA_URL:-http://localhost:11434}"
DOWNLOAD_ONLY=false
TEST_NAME=""

# 颜色定义
RED='\033[0;31m'
GREEN='\033[0;32m'
YELLOW='\033[1;33m'
CYAN='\033[0;36m'
MAGENTA='\033[0;35m'
GRAY='\033[0;90m'
NC='\033[0m' # No Color

# 打印带颜色的消息
print_color() {
    local color=$1
    local message=$2
    echo -e "${color}${message}${NC}"
}

# 显示帮助信息
show_help() {
    echo "用法: $0 [选项]"
    echo ""
    echo "选项:"
    echo "  -m, --model MODEL      模型名称 (默认: qwen2.5:0.5b)"
    echo "  -u, --url URL          Ollama URL (默认: http://localhost:11434)"
    echo "  -d, --download-only    仅下载模型"
    echo "  -t, --test-name TEST   运行特定测试"
    echo "  -h, --help             显示帮助信息"
    echo ""
    echo "示例:"
    echo "  $0                              # 运行所有测试"
    echo "  $0 -m llama3:8b                 # 使用 llama3:8b 模型"
    echo "  $0 -d                           # 仅下载模型"
    echo "  $0 -t test_basic_chat           # 运行特定测试"
}

# 解析命令行参数
while [[ $# -gt 0 ]]; do
    case $1 in
        -m|--model)
            MODEL_NAME="$2"
            shift 2
            ;;
        -u|--url)
            OLLAMA_URL="$2"
            shift 2
            ;;
        -d|--download-only)
            DOWNLOAD_ONLY=true
            shift
            ;;
        -t|--test-name)
            TEST_NAME="$2"
            shift 2
            ;;
        -h|--help)
            show_help
            exit 0
            ;;
        *)
            echo "未知选项: $1"
            show_help
            exit 1
            ;;
    esac
done

# 检查 Ollama 是否安装
check_ollama_installed() {
    if ! command -v ollama &> /dev/null; then
        print_color $RED "错误: 未找到 Ollama，请先安装 Ollama"
        print_color $YELLOW "安装指南: https://ollama.ai"
        exit 1
    fi
}

# 检查 Ollama 服务是否运行
check_ollama_running() {
    if ! curl -s "$OLLAMA_URL/api/tags" > /dev/null 2>&1; then
        print_color $RED "错误: Ollama 服务未运行"
        print_color $YELLOW "请运行: ollama serve"
        exit 1
    fi
}

# 下载模型
download_model() {
    print_color $YELLOW "正在检查模型: $MODEL_NAME"
    
    # 检查模型是否已存在
    if curl -s -X POST "$OLLAMA_URL/api/show" -H "Content-Type: application/json" -d "{\"name\":\"$MODEL_NAME\"}" > /dev/null 2>&1; then
        print_color $GREEN "✓ 模型已存在: $MODEL_NAME"
        return 0
    fi
    
    # 模型不存在，下载它
    print_color $YELLOW "模型不存在，开始下载..."
    
    if ollama pull "$MODEL_NAME"; then
        print_color $GREEN "✓ 模型下载完成: $MODEL_NAME"
        return 0
    else
        print_color $RED "✗ 模型下载失败"
        return 1
    fi
}

# 测试基本聊天
test_basic_chat() {
    print_color $CYAN "测试基本聊天功能..."
    
    local test_prompt="你好，请用一句话介绍自己。"
    
    local response
    if response=$(curl -s -X POST "$OLLAMA_URL/api/generate" \
        -H "Content-Type: application/json" \
        -d "{\"model\":\"$MODEL_NAME\",\"prompt\":\"$test_prompt\",\"stream\":false}" \
        --max-time 30); then
        
        local response_text
        response_text=$(echo "$response" | jq -r '.response // empty')
        
        if [ -n "$response_text" ]; then
            print_color $GREEN "✓ 基本聊天测试通过"
            print_color $GRAY "  响应: $response_text"
            return 0
        else
            print_color $RED "✗ 基本聊天测试失败: 无响应"
            return 1
        fi
    else
        print_color $RED "✗ 基本聊天测试失败: 请求失败"
        return 1
    fi
}

# 测试流式响应
test_streaming_response() {
    print_color $CYAN "测试流式响应功能..."
    
    local test_prompt="请用三个词描述 Rust 语言。"
    
    local response
    if response=$(curl -s -X POST "$OLLAMA_URL/api/generate" \
        -H "Content-Type: application/json" \
        -d "{\"model\":\"$MODEL_NAME\",\"prompt\":\"$test_prompt\",\"stream\":true}" \
        --max-time 30); then
        
        local token_count
        token_count=$(echo "$response" | jq -r 'select(.response != null) | .response' | wc -w)
        
        if [ "$token_count" -gt 0 ]; then
            print_color $GREEN "✓ 流式响应测试通过 (收到 $token_count 个 token)"
            return 0
        else
            print_color $RED "✗ 流式响应测试失败: 无 token"
            return 1
        fi
    else
        print_color $RED "✗ 流式响应测试失败: 请求失败"
        return 1
    fi
}

# 测试上下文窗口
test_context_window() {
    print_color $CYAN "测试上下文窗口功能..."
    
    local messages=("我的名字是 Claw。" "我是一个 AI 助手。" "请记住我的名字。")
    local context="[]"
    local success=true
    
    for msg in "${messages[@]}"; do
        local response
        if response=$(curl -s -X POST "$OLLAMA_URL/api/generate" \
            -H "Content-Type: application/json" \
            -d "{\"model\":\"$MODEL_NAME\",\"prompt\":\"$msg\",\"context\":$context,\"stream\":false}" \
            --max-time 30); then
            
            local response_text
            response_text=$(echo "$response" | jq -r '.response // empty')
            local new_context
            new_context=$(echo "$response" | jq -r '.context // []')
            
            if [ -n "$new_context" ] && [ "$new_context" != "null" ]; then
                context="$new_context"
            fi
            
            print_color $GRAY "  发送: $msg"
            print_color $GRAY "  响应: $response_text"
        else
            print_color $RED "✗ 上下文窗口测试失败: 请求失败"
            success=false
            break
        fi
    done
    
    if [ "$success" = true ]; then
        local context_size
        context_size=$(echo "$context" | jq 'length')
        print_color $GREEN "✓ 上下文窗口测试通过 (上下文大小: $context_size)"
        return 0
    fi
    
    return 1
}

# 测试工具调用（模拟）
test_tool_calling() {
    print_color $CYAN "测试工具调用功能..."
    
    local test_prompt="请用 JSON 格式返回一个包含 'name' 和 'value' 字段的对象。"
    
    local response
    if response=$(curl -s -X POST "$OLLAMA_URL/api/generate" \
        -H "Content-Type: application/json" \
        -d "{\"model\":\"$MODEL_NAME\",\"prompt\":\"$test_prompt\",\"stream\":false,\"format\":\"json\"}" \
        --max-time 30); then
        
        local response_text
        response_text=$(echo "$response" | jq -r '.response // empty')
        
        # 尝试解析 JSON 响应
        local name value
        name=$(echo "$response_text" | jq -r '.name // empty')
        value=$(echo "$response_text" | jq -r '.value // empty')
        
        if [ -n "$name" ] && [ -n "$value" ]; then
            print_color $GREEN "✓ 工具调用测试通过"
            print_color $GRAY "  响应: $response_text"
            return 0
        else
            print_color $RED "✗ 工具调用测试失败: JSON 格式不正确"
            return 1
        fi
    else
        print_color $RED "✗ 工具调用测试失败: 请求失败"
        return 1
    fi
}

# 运行所有测试
run_all_tests() {
    local tests=("basic_chat" "streaming" "context" "tool_calling")
    local results=()
    local passed=0
    local failed=0
    
    for test in "${tests[@]}"; do
        case $test in
            "basic_chat")
                if test_basic_chat; then
                    results+=("basic_chat:pass")
                    ((passed++))
                else
                    results+=("basic_chat:fail")
                    ((failed++))
                fi
                ;;
            "streaming")
                if test_streaming_response; then
                    results+=("streaming:pass")
                    ((passed++))
                else
                    results+=("streaming:fail")
                    ((failed++))
                fi
                ;;
            "context")
                if test_context_window; then
                    results+=("context:pass")
                    ((passed++))
                else
                    results+=("context:fail")
                    ((failed++))
                fi
                ;;
            "tool_calling")
                if test_tool_calling; then
                    results+=("tool_calling:pass")
                    ((passed++))
                else
                    results+=("tool_calling:fail")
                    ((failed++))
                fi
                ;;
        esac
    done
    
    # 显示结果摘要
    echo ""
    print_color $MAGENTA "=== 测试结果摘要 ==="
    
    for result in "${results[@]}"; do
        local test_name="${result%%:*}"
        local status="${result##*:}"
        
        if [ "$status" = "pass" ]; then
            print_color $GREEN "  $test_name: ✓ 通过"
        else
            print_color $RED "  $test_name: ✗ 失败"
        fi
    done
    
    local total=$((passed + failed))
    echo ""
    if [ "$failed" -eq 0 ]; then
        print_color $GREEN "总计: $total, 通过: $passed, 失败: $failed"
    else
        print_color $RED "总计: $total, 通过: $passed, 失败: $failed"
    fi
    
    # 返回退出码
    if [ "$failed" -gt 0 ]; then
        return 1
    fi
    return 0
}

# 主函数
main() {
    print_color $MAGENTA "=== Claw Ollama 集成测试 ==="
    print_color $NC "模型: $MODEL_NAME"
    print_color $NC "Ollama URL: $OLLAMA_URL"
    echo ""
    
    # 检查 Ollama 安装
    check_ollama_installed
    
    # 检查 Ollama 服务
    check_ollama_running
    
    print_color $GREEN "✓ Ollama 服务已连接"
    
    # 下载模型
    if ! download_model; then
        print_color $RED "错误: 模型下载失败"
        exit 1
    fi
    
    # 如果仅下载模式，退出
    if [ "$DOWNLOAD_ONLY" = true ]; then
        print_color $GREEN "模型下载完成，退出"
        exit 0
    fi
    
    echo ""
    print_color $YELLOW "开始运行测试..."
    echo ""
    
    # 运行测试
    if [ -n "$TEST_NAME" ]; then
        # 运行特定测试
        case $TEST_NAME in
            "test_basic_chat")
                test_basic_chat
                ;;
            "test_streaming")
                test_streaming_response
                ;;
            "test_context")
                test_context_window
                ;;
            "test_tool_calling")
                test_tool_calling
                ;;
            *)
                print_color $RED "未知测试: $TEST_NAME"
                exit 1
                ;;
        esac
    else
        # 运行所有测试
        if run_all_tests; then
            exit 0
        else
            exit 1
        fi
    fi
}

# 运行主函数
main
