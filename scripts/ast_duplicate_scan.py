#!/usr/bin/env python3
"""
AST-based duplicate function detection for Rust codebases.

Scans all .rs files for duplicate function names within the same file.
Reports file path, line numbers, and function name for any duplicates found.

Exit codes:
  0 - No duplicates found
  1 - Duplicates found

Usage:
  python scripts/ast_duplicate_scan.py [--verbose]
"""

import re
import sys
from pathlib import Path
from collections import defaultdict

# Windows GBK console compatibility
if sys.platform == 'win32':
    import io
    sys.stdout = io.TextIOWrapper(sys.stdout.buffer, encoding='utf-8', errors='replace')
    sys.stderr = io.TextIOWrapper(sys.stderr.buffer, encoding='utf-8', errors='replace')

# Pattern: matches fn declarations, capturing the function name
# Handles: pub fn, pub(crate) fn, fn, async fn, pub async fn, unsafe fn, etc.
FN_PATTERN = re.compile(
    r"(?:pub(?:\([^)]*\))?\s+)?(?:async\s+)?(?:unsafe\s+)?(?:const\s+)?fn\s+([a-zA-Z_][a-zA-Z0-9_]*)",
    re.MULTILINE,
)

# Pattern to strip single-line comments (// ...) but preserve line structure
LINE_COMMENT_PATTERN = re.compile(r"//.*$")

# Pattern to detect block comments (/* ... */)
BLOCK_COMMENT_START = re.compile(r"/\*")
BLOCK_COMMENT_END = re.compile(r"\*/")

# Pattern to detect string literals (to avoid matching fn keywords inside strings)
STRING_LITERAL_PATTERN = re.compile(r'"(?:[^"\\]|\\.)*"')


def strip_comments_and_strings(content: str) -> str:
    """
    Remove comments and string literals from Rust source to avoid false positives.
    Preserves line count and positions so line numbers remain accurate.
    """
    lines = content.split("\n")
    result_lines = []

    in_block_comment = False

    for line in lines:
        if in_block_comment:
            end_match = BLOCK_COMMENT_END.search(line)
            if end_match:
                # Replace block comment portion with spaces, keep the rest
                line = " " * end_match.end() + line[end_match.end():]
                in_block_comment = False
            else:
                # Entire line is inside block comment
                result_lines.append("")
                continue

        # Handle block comments that start on this line
        processed = ""
        i = 0
        while i < len(line):
            # Check for block comment start
            if line[i:].startswith("/*"):
                start = i
                # Look for end of block comment on same line
                end_match = BLOCK_COMMENT_END.search(line, i + 2)
                if end_match:
                    # Block comment ends on same line - replace with spaces
                    processed += " " * (end_match.end() - start)
                    i = end_match.end()
                else:
                    # Block comment continues to next line
                    processed += " " * (len(line) - start)
                    in_block_comment = True
                    i = len(line)
            elif line[i:].startswith('"'):
                # String literal - find its end
                str_match = STRING_LITERAL_PATTERN.match(line, i)
                if str_match:
                    processed += " " * (str_match.end() - i)
                    i = str_match.end()
                else:
                    processed += line[i]
                    i += 1
            elif line[i:].startswith("//"):
                # Line comment - rest of line is comment
                processed += " " * (len(line) - i)
                i = len(line)
            else:
                processed += line[i]
                i += 1

        result_lines.append(processed)

    return "\n".join(result_lines)


def find_duplicate_functions(filepath: Path) -> dict[str, list[int]]:
    """
    Find duplicate function names in a single Rust file.

    Returns dict mapping function name -> list of line numbers.
    Only includes entries with 2+ occurrences.
    """
    try:
        content = filepath.read_text(encoding="utf-8")
    except (UnicodeDecodeError, OSError) as e:
        print(f"WARNING: Could not read {filepath}: {e}", file=sys.stderr)
        return {}

    # Strip comments/strings to avoid false positives
    cleaned = strip_comments_and_strings(content)

    # Track function names and their line numbers
    func_locations: dict[str, list[int]] = defaultdict(list)

    for line_num, line in enumerate(cleaned.split("\n"), start=1):
        for match in FN_PATTERN.finditer(line):
            func_name = match.group(1)
            func_locations[func_name].append(line_num)

    # Filter to only duplicates (2+ occurrences)
    return {name: lines for name, lines in func_locations.items() if len(lines) >= 2}


def scan_directory(root: Path, verbose: bool = False) -> int:
    """
    Scan all .rs files under root for duplicate function names.

    Returns total number of duplicate instances found.
    """
    rs_files = sorted(root.rglob("*.rs"))

    if verbose:
        print(f"Scanning {len(rs_files)} .rs files under {root}\n")

    total_duplicates = 0

    for filepath in rs_files:
        duplicates = find_duplicate_functions(filepath)
        for func_name, line_numbers in sorted(duplicates.items()):
            lines_str = ", ".join(str(ln) for ln in line_numbers)
            rel_path = filepath.relative_to(root)
            print(f"DUPLICATE: {func_name} in {rel_path} at lines {lines_str}")
            total_duplicates += len(line_numbers)

    return total_duplicates


def main() -> int:
    """Main entry point. Returns exit code."""
    verbose = "--verbose" in sys.argv or "-v" in sys.argv

    # Determine project root (parent of scripts/ directory)
    script_dir = Path(__file__).resolve().parent
    project_root = script_dir.parent

    if verbose:
        print(f"Project root: {project_root}")
        print(f"Script: {Path(__file__).resolve()}\n")

    # Scan for duplicates
    total = scan_directory(project_root, verbose=verbose)

    if total == 0:
        if verbose:
            print("\n[OK] No duplicate function names found.")
        return 0
    else:
        print(f"\n[FAIL] Found {total} duplicate function occurrences.")
        return 1


if __name__ == "__main__":
    sys.exit(main())
