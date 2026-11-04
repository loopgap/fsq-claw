#!/usr/bin/env bash
# AST Deduplication Scanner
# Detects duplicate code patterns to prevent code duplication issues
# Usage: bash scripts/ast_dedup_check.sh

set -euo pipefail

# Colors
RED='\033[0;31m'
GREEN='\033[0;32m'
YELLOW='\033[1;33m'
CYAN='\033[0;36m'
NC='\033[0m'

# Project root
PROJECT_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

# Counters
DUPLICATE_COUNT=0
ERRORS=()

print_error() { echo -e "${RED}ERROR: $1${NC}"; }
print_ok() { echo -e "${GREEN}OK: $1${NC}"; }
print_warn() { echo -e "${YELLOW}WARN: $1${NC}"; }
print_info() { echo -e "${CYAN}INFO: $1${NC}"; }

# 1. Check for duplicate test function names inside the same file.
check_duplicate_test_names() {
    print_info "Checking for duplicate test function names..."
    
    local test_entries
    test_entries=$(find "$PROJECT_ROOT" \
        \( -path "$PROJECT_ROOT/target" -o -path "$PROJECT_ROOT/vendor" \) -prune -o \
        -name "*.rs" -path "*/src/*" -type f -print 2>/dev/null \
        | xargs grep -nH -E 'fn[[:space:]]+test_[A-Za-z0-9_]+' 2>/dev/null || true)

    if [ -z "$test_entries" ]; then
        print_ok "No test functions found"
        return
    fi
    
    local duplicates
    duplicates=$(echo "$test_entries" | awk -F: '
        match($0, /fn[[:space:]]+(test_[A-Za-z0-9_]+)/, m) {
            key = $1 SUBSEP m[1]
            count[key]++
            lines[key] = lines[key] sprintf("    %s:%s\n", $1, $2)
            names[key] = m[1]
            files[key] = $1
        }
        END {
            for (key in count) {
                if (count[key] > 1) {
                    printf "  - %s in %s:\n%s\n", names[key], files[key], lines[key]
                    found = 1
                }
            }
            exit found ? 0 : 1
        }
    ' || true)
    
    if [ -n "$duplicates" ]; then
        print_error "Found duplicate test function names:"
        echo "$duplicates" | sed "s|$PROJECT_ROOT/||g"
        DUPLICATE_COUNT=$((DUPLICATE_COUNT + 1))
        ERRORS+=("Duplicate test function names")
    else
        print_ok "No duplicate test function names found"
    fi
}

# 2. Check for duplicate code blocks (consecutive identical lines)
check_duplicate_code_blocks() {
    print_info "Checking for duplicate code blocks..."
    
    local found_duplicates=false
    
    while IFS= read -r file; do
        if [ ! -f "$file" ]; then
            continue
        fi
        
        # Find consecutive 10+ identical non-empty, non-comment lines
        local duplicate_blocks
        duplicate_blocks=$(awk '
            /^[[:space:]]*$/ || /^[[:space:]]*\/\// || /^[[:space:]]*\/\*/ || /^[[:space:]]*\*/ { next }
            {
                code = $0
                gsub(/^[[:space:]]+|[[:space:]]+$/, "", code)
                if (code == prev_code) {
                    count++
                    if (count == 10) {
                        printf "  Line %d: %s\n", NR, code
                        found = 1
                    }
                } else {
                    count = 1
                }
                prev_code = code
            }
            END { exit !found }
        ' "$file" 2>/dev/null || true)
        
        if [ -n "$duplicate_blocks" ]; then
            local relative_path="${file#$PROJECT_ROOT/}"
            print_warn "Found consecutive repeated code lines in ${relative_path}:"
            echo "$duplicate_blocks"
            found_duplicates=true
        fi
    done < <(find "$PROJECT_ROOT" \
        \( -path "$PROJECT_ROOT/target" -o -path "$PROJECT_ROOT/vendor" \) -prune -o \
        -name "*.rs" -path "*/src/*" -type f -print 2>/dev/null || true)
    
    if [ "$found_duplicates" = false ]; then
        print_ok "No duplicate code blocks found"
    fi
}

# 3. Check for similar test patterns (frequently occurring assert macros)
check_similar_test_patterns() {
    print_info "Checking for similar test patterns..."
    
    local assert_patterns
    assert_patterns=$(find "$PROJECT_ROOT" \
        \( -path "$PROJECT_ROOT/target" -o -path "$PROJECT_ROOT/vendor" \) -prune -o \
        -name "*.rs" -path "*/src/*" -type f -print 2>/dev/null \
        | xargs grep -n "assert_eq!\|assert_ne!\|assert!(" 2>/dev/null \
        | sed 's/[^"]*"[^"]*"/"<string>"/g' \
        | sed 's/[0-9]\+/<num>/g' \
        | cut -d: -f3- \
        | sort || true)
    
    if [ -z "$assert_patterns" ]; then
        print_ok "No assert patterns found"
        return
    fi
    
    local frequent_patterns
    frequent_patterns=$(echo "$assert_patterns" \
        | uniq -c \
        | awk '$1 >= 10 {print $0}' \
        | sort -rn || true)
    
    if [ -n "$frequent_patterns" ]; then
        print_warn "Found frequently occurring assert patterns (consider parameterized tests):"
        echo "$frequent_patterns" | head -5 | while read -r count pattern; do
            echo "  - Occurs ${count} times:"
            echo "    ${pattern}"
        done
    else
        print_ok "No frequently occurring test patterns found"
    fi
}

# Main
main() {
    echo "=========================================="
    echo "  AST Deduplication Scanner"
    echo "=========================================="
    echo ""
    
    check_duplicate_test_names
    echo ""
    check_duplicate_code_blocks
    echo ""
    check_similar_test_patterns
    echo ""
    
    echo "=========================================="
    echo "  Scan Complete"
    echo "=========================================="
    
    if [ "$DUPLICATE_COUNT" -gt 0 ]; then
        print_error "Found ${DUPLICATE_COUNT} deduplication issues:"
        for error in "${ERRORS[@]}"; do
            echo "  - $error"
        done
        echo ""
        print_error "Please fix the above issues and retry"
        exit 1
    else
        print_ok "No deduplication issues found, code quality is good!"
        exit 0
    fi
}

main "$@"
