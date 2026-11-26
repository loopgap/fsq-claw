//! `$ORIGIN` 相对 RUNPATH → 包内库子目录推导。
//!
//! 复刻 `deploy-bundle.sh:259-274` 的语义（2026-11-18 RUNPATH 子目录修复）：
//! 缺省 `lib`；从 RUNPATH/RPATH 字符串按 `:` 分隔逐 token 扫描，命中第一个
//! 以 `$ORIGIN/` 开头的 token 后，剥掉 `$ORIGIN/` 前缀，再循环剥掉全部前导
//! `../`，剩余非空即返回（剩余为空也停止扫描）；无一命中时保持缺省 `lib`。
//! 真实 linux-embedded 产物为 `$ORIGIN/../lib/claw`，故私有 SQLite 落在
//! `lib/claw/`；把库摊平到 `lib/` 会让上板运行因找不到 `lib/claw/libsqlite3.so.0`
//! 而退出 127。

/// 从 RUNPATH/RPATH 原始字符串推导包内库子目录。
///
/// 输入传 [`crate::elf::runpath_or_rpath`] 的结果（脚本先 RUNPATH 后 RPATH）。
/// 返回相对包根的子目录路径（如 `lib`、`lib/claw`）。
#[must_use]
pub fn derive_lib_subdir(runpath: Option<&str>) -> String {
    const DEFAULT_SUBDIR: &str = "lib";
    let Some(raw) = runpath else {
        return DEFAULT_SUBDIR.to_string();
    };
    for token in raw.split(':') {
        if let Some(stripped) = token.strip_prefix("$ORIGIN/") {
            let mut rel = stripped;
            while let Some(after) = rel.strip_prefix("../") {
                rel = after;
            }
            // 与脚本一致：剩余非空才替换缺省；为空（如 "$ORIGIN/../.."）也停止扫描。
            if !rel.is_empty() {
                return rel.to_string();
            }
            return DEFAULT_SUBDIR.to_string();
        }
        // token 恰为 "$ORIGIN"（不带斜杠）或绝对路径都不命中，继续下一个 token。
    }
    DEFAULT_SUBDIR.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn origin_parent_lib_claw_yields_lib_claw() {
        // 真实 linux-embedded 产物的 RUNPATH（deploy-bundle.sh:12）。
        assert_eq!(derive_lib_subdir(Some("$ORIGIN/../lib/claw")), "lib/claw");
    }

    #[test]
    fn origin_lib_yields_lib() {
        assert_eq!(derive_lib_subdir(Some("$ORIGIN/lib")), "lib");
    }

    #[test]
    fn no_runpath_keeps_default_lib() {
        assert_eq!(derive_lib_subdir(None), "lib");
        assert_eq!(derive_lib_subdir(Some("")), "lib");
    }

    #[test]
    fn absolute_path_token_keeps_default_lib() {
        // 绝对路径 token 不命中 $ORIGIN 前缀，全部扫描完保持缺省。
        assert_eq!(derive_lib_subdir(Some("/usr/aarch64-linux-gnu/lib")), "lib");
    }

    #[test]
    fn first_origin_token_wins_over_later_tokens() {
        assert_eq!(
            derive_lib_subdir(Some("$ORIGIN/../lib/claw:/usr/lib")),
            "lib/claw"
        );
    }

    #[test]
    fn later_origin_token_found_after_skipping_absolute_tokens() {
        assert_eq!(
            derive_lib_subdir(Some("/usr/lib:$ORIGIN/lib/claw")),
            "lib/claw"
        );
    }

    #[test]
    fn origin_only_token_is_not_matched() {
        // "$ORIGIN" 不带斜杠不匹配脚本 glob '$ORIGIN'/*。
        assert_eq!(derive_lib_subdir(Some("$ORIGIN")), "lib");
    }

    #[test]
    fn origin_dots_only_token_sets_dotdot_and_stops() {
        // 脚本 while 只剥完整 "../"（三字符）："$ORIGIN/../.." 剥一个 "../" 后剩
        // ".." 非空 → LIB_SUBDIR=".." 且 break（不再扫描后续 token）。
        assert_eq!(derive_lib_subdir(Some("$ORIGIN/../..:/fallback/lib")), "..");
    }

    #[test]
    fn origin_all_levels_stripped_keeps_default() {
        // "$ORIGIN/../../" 剥完 "../" 后为空 → 保持缺省 "lib"（脚本空不设置）。
        assert_eq!(derive_lib_subdir(Some("$ORIGIN/../../")), "lib");
    }

    #[test]
    fn mixed_level_dots_are_stripped_then_kept() {
        // 只剥前导 ../：中间的 ../ 属于路径本体。
        assert_eq!(
            derive_lib_subdir(Some("$ORIGIN/../lib/../lib/claw")),
            "lib/../lib/claw"
        );
    }
}
