#!/bin/bash
# =============================================================================
# 复杂度标注审查脚本 — 检测性能陷阱
# =============================================================================
# 用途：扫描 Rust 代码中的高复杂度模式，防止 O(n²) 或更高复杂度操作
#
# 检测项：
#   1. 嵌套循环 (O(n²) 或更高)
#   2. 无限制的 collect/Vec 分配
#   3. 阻塞操作 (thread::sleep, Condvar::wait)
#
# 用法：
#   ./scripts/complexity_check.sh [--strict] [--verbose]
#
# 退出码：
#   0 - 未发现高复杂度问题
#   1 - 发现高复杂度问题
#   2 - 脚本执行错误
# =============================================================================

set -euo pipefail

# 颜色输出
RED='\033[0;31m'
GREEN='\033[0;32m'
YELLOW='\033[1;33m'
BLUE='\033[0;34m'
NC='\033[0m' # No Color

# 配置
STRICT_MODE=false
VERBOSE_MODE=false
SCAN_DIRS=("crates" "src")
EXIT_CODE=0
ISSUES_FOUND=0

# 解析参数
while [[ $# -gt 0 ]]; do
    case $1 in
        --strict)
            STRICT_MODE=true
            shift
            ;;
        --verbose)
            VERBOSE_MODE=true
            shift
            ;;
        -h|--help)
            echo "用法: $0 [--strict] [--verbose]"
            echo ""
            echo "选项:"
            echo "  --strict    严格模式，警告也视为错误"
            echo "  --verbose   显示详细扫描信息"
            echo "  -h, --help  显示帮助信息"
            exit 0
            ;;
        *)
            echo -e "${RED}未知参数: $1${NC}"
            exit 2
            ;;
    esac
done

# 打印工具函数
print_header() {
    echo -e "${BLUE}========================================${NC}"
    echo -e "${BLUE}  复杂度标注审查 — 性能陷阱检测${NC}"
    echo -e "${BLUE}========================================${NC}"
    echo ""
}

print_section() {
    echo -e "${YELLOW}▸ $1${NC}"
}

print_issue() {
    local file=$1
    local line=$2
    local type=$3
    local desc=$4
    local severity=$5

    if [[ "$severity" == "error" ]]; then
        echo -e "  ${RED}✗ ${file}:${line}${NC} - ${RED}[${type}]${NC} ${desc}"
    else
        echo -e "  ${YELLOW}⚠ ${file}:${line}${NC} - ${YELLOW}[${type}]${NC} ${desc}"
    fi
}

register_issue() {
    local file=$1
    local line=$2
    local type=$3
    local desc=$4
    local severity="warning"

    if [[ "$STRICT_MODE" == "true" ]]; then
        severity="error"
        EXIT_CODE=1
    fi

    print_issue "$file" "$line" "$type" "$desc" "$severity"
    ISSUES_FOUND=$((ISSUES_FOUND + 1))
}

print_success() {
    echo -e "  ${GREEN}✓ $1${NC}"
}

# 检查文件是否存在
check_rust_files() {
    local has_files=false
    for dir in "${SCAN_DIRS[@]}"; do
        if [[ -d "$dir" ]]; then
            if find "$dir" -name "*.rs" -type f 2>/dev/null | head -1 | grep -q .; then
                has_files=true
                break
            fi
        fi
    done

    if [[ "$has_files" == "false" ]]; then
        echo -e "${YELLOW}警告: 未找到 Rust 源文件${NC}"
        exit 0
    fi
}

# =============================================================================
# 检测 1: 嵌套循环 (O(n²) 或更高)
# =============================================================================
check_nested_loops() {
    print_section "检测嵌套循环 (O(n²) 或更高)..."

    local found_issues=false

    for dir in "${SCAN_DIRS[@]}"; do
        if [[ ! -d "$dir" ]]; then
            continue
        fi

        # 查找嵌套 for 循环
        # 策略：查找包含内层 for 循环的代码块
        while IFS= read -r file; do
            if [[ -z "$file" ]]; then
                continue
            fi

            # 使用 awk 检测嵌套循环
            (sed "/#\s*\[\s*cfg\s*(\s*test\s*)\s*\]/,\$d" "$file" | awk '
            BEGIN { depth=0; in_loop=0; loop_start=0 }
            /for\s+.*\s+in\s+/ {
                if (in_loop > 0) {
                    # 发现嵌套循环
                    printf "%d:%s\n", NR, $0
                    depth++
                }
                in_loop++
                loop_start=NR
            }
            /\{/ { if (in_loop > 0) depth++ }
            /\}/ {
                if (in_loop > 0) {
                    depth--
                    if (depth <= 0) {
                        in_loop=0
                        depth=0
                    }
                }
            }
            ' 2>/dev/null || true) | while IFS=: read -r line_num content; do
                # 清理内容
                content=$(echo "$content" | sed 's/^[[:space:]]*//' | cut -c1-80)
                register_issue "$file" "$line_num" "O(n²)" "嵌套 for 循环: ${content}"
                found_issues=true
            done

            # 检查 while 循环中的嵌套
            (sed "/#\s*\[\s*cfg\s*(\s*test\s*)\s*\]/,\$d" "$file" | awk '
            BEGIN { while_depth=0 }
            /while\s+/ {
                if (while_depth > 0) {
                    printf "%d:%s\n", NR, $0
                }
                while_depth++
            }
            /\{/ { }
            /\}/ { if (while_depth > 0) while_depth-- }
            ' 2>/dev/null || true) | while IFS=: read -r line_num content; do
                content=$(echo "$content" | sed 's/^[[:space:]]*//' | cut -c1-80)
                print_issue "$file" "$line_num" "O(n²)" "嵌套 while 循环: ${content}" "warning"
                if [[ "$STRICT_MODE" == "true" ]]; then
                    EXIT_CODE=1
                fi
            done

        done < <(find "$dir" -name "*.rs" -type f \
            ! -path "*/target/*" ! -path "*/vendor/*" ! -path "*/tests/*" ! -path "*/benches/*" 2>/dev/null)
    done

    if [[ "$found_issues" == "false" ]]; then
        print_success "未发现嵌套循环"
    fi
}

# =============================================================================
# 检测 2: 无限制的 collect/Vec 分配
# =============================================================================
check_unbounded_collect() {
    print_section "检测无限制的 collect/Vec 分配..."

    local found_issues=false

    for dir in "${SCAN_DIRS[@]}"; do
        if [[ ! -d "$dir" ]]; then
            continue
        fi

        # 检测 .collect::<Vec<_>>() 没有前置 .take() 或 .limit()
        while IFS= read -r file; do
            if [[ -z "$file" ]]; then
                continue
            fi

            # 查找 collect 调用
            (sed "/#\s*\[\s*cfg\s*(\s*test\s*)\s*\]/,\$d" "$file" | grep -n "\.collect::<.*Vec.*>()" 2>/dev/null || true) | while IFS=: read -r line_num content; do
                # 检查前面几行是否有 take/limit 限制
                local has_limit=false
                local start_line=$((line_num - 5))
                if [[ $start_line -lt 1 ]]; then
                    start_line=1
                fi

                # 读取前5行检查是否有 take/limit
                for check_line in $(seq $start_line $line_num); do
                    local prev_content=$(sed -n "${check_line}p" "$file" 2>/dev/null)
                    if echo "$prev_content" | grep -qE '\.take\(|\.limit\(|\.max\(.*\)|\.truncat'; then
                        has_limit=true
                        break
                    fi
                done

                if [[ "$has_limit" == "false" ]]; then
                    content=$(echo "$content" | sed 's/^[[:space:]]*//' | cut -c1-80)
                    register_issue "$file" "$line_num" "无限制分配" "collect 到 Vec 无大小限制: ${content}"
                    found_issues=true
                fi
            done

            # 检测 Vec::new() 后无限 push
            (grep -n "Vec::new()" "$file" 2>/dev/null || true) | while IFS=: read -r line_num content; do
                # 检查后续是否有循环 push
                local end_line=$((line_num + 20))
                local total_lines=$(wc -l < "$file" 2>/dev/null || echo 0)
                if [[ $end_line -gt $total_lines ]]; then
                    end_line=$total_lines
                fi

                local in_loop=false
                for check_line in $(seq $line_num $end_line); do
                    local check_content=$(sed -n "${check_line}p" "$file" 2>/dev/null)
                    if echo "$check_content" | grep -qE 'for\s+.*\s+in\s+|while\s+'; then
                        in_loop=true
                    fi
                    if [[ "$in_loop" == "true" ]] && echo "$check_content" | grep -qE '\.push\('; then
                        content=$(echo "$content" | sed 's/^[[:space:]]*//' | cut -c1-80)
                        print_issue "$file" "$line_num" "无限制分配" "Vec 在循环中无限 push: ${content}" "warning"
                        if [[ "$STRICT_MODE" == "true" ]]; then
                            EXIT_CODE=1
                        fi
                        break
                    fi
                done
            done

        done < <(find "$dir" -name "*.rs" -type f \
            ! -path "*/target/*" ! -path "*/vendor/*" ! -path "*/tests/*" ! -path "*/benches/*" 2>/dev/null)
    done

    if [[ "$found_issues" == "false" ]]; then
        print_success "未发现无限制的 collect/Vec 分配"
    fi
}

# =============================================================================
# 检测 3: 阻塞操作
# =============================================================================
check_blocking_operations() {
    print_section "检测阻塞操作..."

    local found_issues=false

    for dir in "${SCAN_DIRS[@]}"; do
        if [[ ! -d "$dir" ]]; then
            continue
        fi

        # 检测 std::thread::sleep
        while IFS= read -r file; do
            if [[ -z "$file" ]]; then
                continue
            fi

            # 排除测试文件
            if echo "$file" | grep -qE '_test\.rs$|tests/|benches/'; then
                continue
            fi

            # 检测 thread::sleep
            (sed "/#\s*\[\s*cfg\s*(\s*test\s*)\s*\]/,\$d" "$file" | grep -n "thread::sleep\|std::thread::sleep" 2>/dev/null || true) | while IFS=: read -r line_num content; do
                content=$(echo "$content" | sed 's/^[[:space:]]*//' | cut -c1-80)
                register_issue "$file" "$line_num" "阻塞操作" "thread::sleep 阻塞线程: ${content}"
                found_issues=true
            done

            # 检测 Condvar::wait (非 async)
            (grep -n "Condvar::new\|\.wait(" "$file" 2>/dev/null || true) | while IFS=: read -r line_num content; do
                # 排除 tokio::sync::Condvar
                if ! echo "$content" | grep -q "tokio"; then
                    content=$(echo "$content" | sed 's/^[[:space:]]*//' | cut -c1-80)
                    print_issue "$file" "$line_num" "阻塞操作" "Condvar::wait 阻塞操作: ${content}" "warning"
                    if [[ "$STRICT_MODE" == "true" ]]; then
                        EXIT_CODE=1
                    fi
                fi
            done

            # 检测 std::sync::Mutex (应该用 tokio::sync::Mutex)
            (grep -n "std::sync::Mutex\|Mutex::new" "$file" 2>/dev/null || true) | while IFS=: read -r line_num content; do
                # 排除已使用 tokio 的情况
                if ! echo "$content" | grep -q "tokio"; then
                    content=$(echo "$content" | sed 's/^[[:space:]]*//' | cut -c1-80)
                    print_issue "$file" "$line_num" "潜在阻塞" "std::sync::Mutex 可能阻塞异步上下文: ${content}" "warning"
                    if [[ "$STRICT_MODE" == "true" ]]; then
                        EXIT_CODE=1
                    fi
                fi
            done

        done < <(find "$dir" -name "*.rs" -type f \
            ! -path "*/target/*" ! -path "*/vendor/*" ! -path "*/tests/*" ! -path "*/benches/*" 2>/dev/null)
    done

    if [[ "$found_issues" == "false" ]]; then
        print_success "未发现阻塞操作"
    fi
}

# =============================================================================
# 检测 4: 其他性能陷阱
# =============================================================================
check_other_patterns() {
    print_section "检测其他性能陷阱..."

    for dir in "${SCAN_DIRS[@]}"; do
        if [[ ! -d "$dir" ]]; then
            continue
        fi

        while IFS= read -r file; do
            if [[ -z "$file" ]]; then
                continue
            fi

            # 排除测试文件
            if echo "$file" | grep -qE '_test\.rs$|tests/|benches/'; then
                continue
            fi

            # 检测 clone() 在循环中
            (grep -n "\.clone()" "$file" 2>/dev/null || true) | while IFS=: read -r line_num content; do
                # 简单检查是否在循环上下文中
                local start_line=$((line_num - 3))
                if [[ $start_line -lt 1 ]]; then
                    start_line=1
                fi

                for check_line in $(seq $start_line $line_num); do
                    local prev_content=$(sed -n "${check_line}p" "$file" 2>/dev/null)
                    if echo "$prev_content" | grep -qE 'for\s+.*\s+in\s+|while\s+'; then
                        content=$(echo "$content" | sed 's/^[[:space:]]*//' | cut -c1-80)
                        print_issue "$file" "$line_num" "性能警告" "循环中使用 clone(): ${content}" "warning"
                        break
                    fi
                done
            done

            # 检测 format! 在热路径
            if [[ "$VERBOSE_MODE" == "true" ]]; then
                (grep -n "format!" "$file" 2>/dev/null || true) | head -5 | while IFS=: read -r line_num content; do
                    content=$(echo "$content" | sed 's/^[[:space:]]*//' | cut -c1-80)
                    print_issue "$file" "$line_num" "信息" "format! 宏调用 (检查是否在热路径): ${content}" "info"
                done
            fi

        done < <(find "$dir" -name "*.rs" -type f 2>/dev/null)
    done
}

# =============================================================================
# 生成报告
# =============================================================================
generate_report() {
    echo ""
    echo -e "${BLUE}========================================${NC}"
    echo -e "${BLUE}  扫描完成${NC}"
    echo -e "${BLUE}========================================${NC}"
    echo ""

    if [[ $ISSUES_FOUND -eq 0 ]]; then
        echo -e "${GREEN}✓ 未发现高复杂度问题${NC}"
    elif [[ $EXIT_CODE -eq 0 ]]; then
        echo -e "${YELLOW}⚠ 发现 $ISSUES_FOUND 个复杂度提示${NC}"
        echo ""
        echo "请审查上述提示；使用 --strict 可将其作为失败门禁。"
    else
        echo -e "${RED}✗ 发现 $ISSUES_FOUND 个高复杂度问题${NC}"
        echo ""
        echo "请修复上述问题后重新运行检查。"
        echo "使用 --strict 参数可将警告也视为错误。"
    fi

    return $EXIT_CODE
}

# =============================================================================
# 主函数
# =============================================================================
main() {
    print_header

    # 检查是否有 Rust 文件
    check_rust_files

    # 运行所有检查
    check_nested_loops
    check_unbounded_collect
    check_blocking_operations
    check_other_patterns

    # 生成报告
    generate_report
}

# 运行主函数
main
