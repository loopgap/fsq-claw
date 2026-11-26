//! WAL 与数据库文件尺寸的四条停止线（严格大于语义）。
//!
//! 复刻 `health-probe.sh` 探测点 `wal_db_sizes`（:506-568）的判定与文案：
//! - 四条 WAL 停止线全部"严格大于判超、恰在线上不判"（与运行时
//!   `check_capacity` 的 `>` 比较符一致，storage_budget.rs:531/544/563/574）：
//!   单库软线、单库硬线、两库合计软线、两库合计硬线；
//! - 数据库主文件缺失 = 运行时尚未初始化 = 不可用(2)；WAL sidecar 缺失属
//!   正常（SQLite 干净关闭时可删除），按 0 字节计；
//! - 数据库主文件超 128 MiB 线只置 bad 不进 crossed 归因（脚本 :521 的历史
//!   行为，逐字节复刻）；
//! - 探针只上报不处置：越线时 `value` 给出越线归因与全部尺寸。

use crate::report::ProbeResult;
use std::path::Path;

/// 四条 WAL 停止线 + 数据库线（缺省值出处见 health-probe.sh 文件头与
/// docs/deploy/monitor-contract.md 第 3 节）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WalLimits {
    /// 数据库主文件上限（`CLAW_PROBE_MAX_DB_BYTES`，缺省 128 MiB）。
    pub max_db_bytes: u64,
    /// 单库 WAL 软线（`CLAW_PROBE_WAL_PER_DB_SOFT_BYTES`，缺省 24 MiB）。
    pub per_db_soft: u64,
    /// 单库 WAL 硬线（`CLAW_PROBE_MAX_WAL_BYTES`，缺省 32 MiB）。
    pub per_db_hard: u64,
    /// 两库合计 WAL 软线（`CLAW_PROBE_WAL_COMBINED_SOFT_BYTES`，缺省 32 MiB）。
    pub combined_soft: u64,
    /// 两库合计 WAL 硬线（`CLAW_PROBE_WAL_COMBINED_HARD_BYTES`，缺省 64 MiB）。
    pub combined_hard: u64,
}

impl Default for WalLimits {
    fn default() -> Self {
        Self {
            max_db_bytes: 134_217_728,
            per_db_soft: 25_165_824,
            per_db_hard: 33_554_432,
            combined_soft: 33_554_432,
            combined_hard: 67_108_864,
        }
    }
}

/// 四个文件的尺寸（`None` = 文件缺失；WAL 缺失按 0 字节计，db 缺失判不可用）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DbSizes {
    /// memory 数据库主文件尺寸。
    pub memory_db: Option<u64>,
    /// graph 数据库主文件尺寸。
    pub graph_db: Option<u64>,
    /// memory WAL sidecar 尺寸。
    pub memory_wal: Option<u64>,
    /// graph WAL sidecar 尺寸。
    pub graph_wal: Option<u64>,
}

/// 纯判定：给定尺寸与阈值，返回（是否越线，value 文案）。
///
/// summary/crossed 文案逐字节对齐脚本：summary 项形如
/// ` memory.db=123B`、` memory.db-wal=0B(缺失)`、` 两库合计=0B`；crossed 项形如
/// ` memory.db-wal=25165825B>单库软线25165824`、` 两库合计33554433B>合计软线33554432`。
#[must_use]
pub fn evaluate_sizes(sizes: &DbSizes, limits: &WalLimits) -> (bool, String) {
    let mut bad = false;
    let mut summary = String::new();
    let mut crossed = String::new();

    // 数据库主文件（缺失已在上层判不可用；此处 Some 才参与）。
    for (name, size) in [
        ("memory.db", sizes.memory_db),
        ("graph-checkpoints.db", sizes.graph_db),
    ] {
        if let Some(size) = size {
            summary.push_str(&format!(" {name}={size}B"));
            if size > limits.max_db_bytes {
                bad = true;
            }
        }
    }

    // WAL sidecar：缺失按 0B(缺失) 计。
    for (name, size, wal_of) in [
        (
            "memory.db-wal",
            sizes.memory_wal,
            sizes.memory_db.unwrap_or(0),
        ),
        (
            "graph-checkpoints.db-wal",
            sizes.graph_wal,
            sizes.graph_db.unwrap_or(0),
        ),
    ] {
        let _ = wal_of;
        match size {
            Some(size) => {
                summary.push_str(&format!(" {name}={size}B"));
                if size > limits.per_db_soft {
                    bad = true;
                    crossed.push_str(&format!(" {name}={size}B>单库软线{}", limits.per_db_soft));
                }
                if size > limits.per_db_hard {
                    bad = true;
                    crossed.push_str(&format!(" {name}={size}B>单库硬线{}", limits.per_db_hard));
                }
            }
            None => summary.push_str(&format!(" {name}=0B(缺失)")),
        }
    }

    let total_wal = sizes.memory_wal.unwrap_or(0) + sizes.graph_wal.unwrap_or(0);
    summary.push_str(&format!(" 两库合计={total_wal}B"));
    if total_wal > limits.combined_soft {
        bad = true;
        crossed.push_str(&format!(
            " 两库合计{total_wal}B>合计软线{}",
            limits.combined_soft
        ));
    }
    if total_wal > limits.combined_hard {
        bad = true;
        crossed.push_str(&format!(
            " 两库合计{total_wal}B>合计硬线{}",
            limits.combined_hard
        ));
    }

    if bad {
        (true, format!("超限:{crossed}（{summary}）"))
    } else {
        (false, summary)
    }
}

/// 探测点编排：读两数据库与两 WAL sidecar 尺寸 → 判定 → [`ProbeResult`]。
///
/// 数据库路径为生产布局：memory db 与 graph db 由调用方显式给出（显式
/// 环境变量优先于数据根派生，与脚本 :157-158 一致）；WAL sidecar = `<db>-wal`。
#[must_use]
pub fn probe_wal_db_sizes(memory_db: &Path, graph_db: &Path, limits: &WalLimits) -> ProbeResult {
    let expected = format!(
        "每个数据库文件 ≤ {} 字节；每个 WAL ≤ {} 字节（单库软线）且 ≤ {} 字节（单库硬线）；两库合计 ≤ {} 字节（合计软线）且 ≤ {} 字节（合计硬线）",
        limits.max_db_bytes,
        limits.per_db_soft,
        limits.per_db_hard,
        limits.combined_soft,
        limits.combined_hard
    );
    let mut missing = Vec::new();
    for path in [memory_db, graph_db] {
        if !path.is_file() {
            missing.push(path.display().to_string());
        }
    }
    if !missing.is_empty() {
        let mut value = "数据库文件缺失:".to_string();
        for path in &missing {
            value.push(' ');
            value.push_str(path);
        }
        value.push_str("（运行时尚未初始化或路径配置不符）");
        return ProbeResult::finish("wal_db_sizes", 2, value, expected);
    }

    let mut sizes = DbSizes::default();
    let mut unreadable: Option<&Path> = None;
    for (path, slot) in [
        (memory_db, &mut sizes.memory_db),
        (graph_db, &mut sizes.graph_db),
    ] {
        match read_size(path) {
            Ok(size) => *slot = Some(size),
            Err(()) => {
                unreadable = Some(path);
                break;
            }
        }
    }
    if let Some(path) = unreadable {
        return ProbeResult::finish(
            "wal_db_sizes",
            2,
            format!("文件尺寸不可读: {}", path.display()),
            expected,
        );
    }
    for (path, slot) in [
        (wal_path(memory_db), &mut sizes.memory_wal),
        (wal_path(graph_db), &mut sizes.graph_wal),
    ] {
        if path.is_file() {
            match read_size(&path) {
                Ok(size) => *slot = Some(size),
                Err(()) => {
                    return ProbeResult::finish(
                        "wal_db_sizes",
                        2,
                        format!("文件尺寸不可读: {}", path.display()),
                        expected,
                    );
                }
            }
        }
    }

    let (bad, value) = evaluate_sizes(&sizes, limits);
    if bad {
        ProbeResult::finish("wal_db_sizes", 1, value, expected)
    } else {
        ProbeResult::finish("wal_db_sizes", 0, value, expected)
    }
}

fn wal_path(db_path: &Path) -> std::path::PathBuf {
    let mut name = db_path
        .file_name()
        .map(|name| name.to_os_string())
        .unwrap_or_default();
    name.push("-wal");
    match db_path.parent() {
        Some(parent) => parent.join(name),
        None => name.into(),
    }
}

/// `wc -c` 等价的逻辑尺寸读取（metadata().len()）。
fn read_size(path: &Path) -> Result<u64, ()> {
    std::fs::metadata(path)
        .map(|meta| meta.len())
        .map_err(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn limits() -> WalLimits {
        WalLimits::default()
    }

    #[test]
    fn w1_two_wals_over_combined_soft_line() {
        // 对拍 W1：两 WAL 各 20MiB（合计 40MiB > 合计软线 32MiB）→ 判 1。
        let sizes = DbSizes {
            memory_db: Some(0),
            graph_db: Some(0),
            memory_wal: Some(20_971_520),
            graph_wal: Some(20_971_520),
        };
        let (bad, value) = evaluate_sizes(&sizes, &limits());
        assert!(bad);
        assert!(
            value.contains("两库合计41943040B>合计软线33554432"),
            "value: {value}"
        );
    }

    #[test]
    fn w2_combined_exactly_on_soft_line_passes() {
        // 对拍 W2：16MiB+16MiB=32MiB，恰在线上，严格大于不判 → 退出 0。
        let sizes = DbSizes {
            memory_db: Some(0),
            graph_db: Some(0),
            memory_wal: Some(16_777_216),
            graph_wal: Some(16_777_216),
        };
        let (bad, value) = evaluate_sizes(&sizes, &limits());
        assert!(!bad);
        assert!(value.contains("两库合计=33554432B"), "value: {value}");
    }

    #[test]
    fn w3_combined_one_byte_over_soft_line_fails() {
        // 对拍 W3：合计恰超软线 1 字节 → 判 1（单库 16777217 仍低于全部单库线）。
        let sizes = DbSizes {
            memory_db: Some(0),
            graph_db: Some(0),
            memory_wal: Some(16_777_217),
            graph_wal: Some(16_777_216),
        };
        let (bad, value) = evaluate_sizes(&sizes, &limits());
        assert!(bad);
        assert!(
            value.contains("两库合计33554433B>合计软线33554432"),
            "value: {value}"
        );
        assert!(
            !value.contains("单库软线"),
            "单库 16777217 低于 24MiB 软线，不归因单库"
        );
    }

    #[test]
    fn w4_per_db_exactly_on_soft_line_passes() {
        // 对拍 W4：单库恰在软线上（24MiB），另一 WAL 缺失按 0 计 → 退出 0。
        let sizes = DbSizes {
            memory_db: Some(0),
            graph_db: Some(0),
            memory_wal: Some(25_165_824),
            graph_wal: None,
        };
        let (bad, value) = evaluate_sizes(&sizes, &limits());
        assert!(!bad);
        assert!(
            value.contains("graph-checkpoints.db-wal=0B(缺失)"),
            "value: {value}"
        );
    }

    #[test]
    fn w5_per_db_one_byte_over_soft_line_fails() {
        // 对拍 W5：单库恰超软线 1 字节 → 判 1，归因单库软线。
        let sizes = DbSizes {
            memory_db: Some(0),
            graph_db: Some(0),
            memory_wal: Some(25_165_825),
            graph_wal: None,
        };
        let (bad, value) = evaluate_sizes(&sizes, &limits());
        assert!(bad);
        assert!(
            value.contains("memory.db-wal=25165825B>单库软线25165824"),
            "value: {value}"
        );
    }

    #[test]
    fn w6_per_db_exactly_on_hard_line_passes() {
        // 对拍 W6：单库恰在硬线上（32MiB），软线置 1GiB 隔离硬线判据 → 退出 0。
        let limits = WalLimits {
            per_db_soft: 1_073_741_824,
            combined_soft: 1_073_741_824,
            ..WalLimits::default()
        };
        let sizes = DbSizes {
            memory_db: Some(0),
            graph_db: Some(0),
            memory_wal: Some(33_554_432),
            graph_wal: None,
        };
        let (bad, _) = evaluate_sizes(&sizes, &limits);
        assert!(!bad);
    }

    #[test]
    fn w7_per_db_one_byte_over_hard_line_fails() {
        // 对拍 W7：单库恰超硬线 1 字节 → 判 1，归因单库硬线。
        let limits = WalLimits {
            per_db_soft: 1_073_741_824,
            combined_soft: 1_073_741_824,
            ..WalLimits::default()
        };
        let sizes = DbSizes {
            memory_db: Some(0),
            graph_db: Some(0),
            memory_wal: Some(33_554_433),
            graph_wal: None,
        };
        let (bad, value) = evaluate_sizes(&sizes, &limits);
        assert!(bad);
        assert!(
            value.contains("memory.db-wal=33554433B>单库硬线33554432"),
            "value: {value}"
        );
    }

    #[test]
    fn w8_combined_exactly_on_hard_line_passes() {
        // 对拍 W8：合计 32MiB+32MiB=64MiB 恰在合计硬线上，其余三线禁用 → 退出 0。
        let limits = WalLimits {
            per_db_soft: 1_073_741_824,
            per_db_hard: 1_073_741_824,
            combined_soft: 1_073_741_824,
            ..WalLimits::default()
        };
        let sizes = DbSizes {
            memory_db: Some(0),
            graph_db: Some(0),
            memory_wal: Some(33_554_432),
            graph_wal: Some(33_554_432),
        };
        let (bad, value) = evaluate_sizes(&sizes, &limits);
        assert!(!bad);
        assert!(value.contains("两库合计=67108864B"), "value: {value}");
    }

    #[test]
    fn w9_combined_one_byte_over_hard_line_fails() {
        // 对拍 W9：合计恰超硬线 1 字节（各 33554433B）→ 判 1，归因合计硬线。
        let limits = WalLimits {
            per_db_soft: 1_073_741_824,
            per_db_hard: 1_073_741_824,
            combined_soft: 1_073_741_824,
            ..WalLimits::default()
        };
        let sizes = DbSizes {
            memory_db: Some(0),
            graph_db: Some(0),
            memory_wal: Some(33_554_433),
            graph_wal: Some(33_554_433),
        };
        let (bad, value) = evaluate_sizes(&sizes, &limits);
        assert!(bad);
        assert!(
            value.contains("两库合计67108866B>合计硬线67108864"),
            "value: {value}"
        );
    }

    #[test]
    fn far_below_all_lines_passes_with_plain_summary() {
        // 远低于线：value 就是 summary 本身（无"超限:"前缀）。
        let sizes = DbSizes {
            memory_db: Some(4096),
            graph_db: Some(8192),
            memory_wal: Some(1024),
            graph_wal: None,
        };
        let (bad, value) = evaluate_sizes(&sizes, &limits());
        assert!(!bad);
        assert_eq!(
            value,
            " memory.db=4096B graph-checkpoints.db=8192B memory.db-wal=1024B graph-checkpoints.db-wal=0B(缺失) 两库合计=1024B"
        );
    }

    #[test]
    fn db_over_max_bytes_sets_bad_without_crossed_attribution() {
        // 脚本 :521：db 主文件超限只置 bad，不进 crossed 归因（历史行为复刻）。
        let sizes = DbSizes {
            memory_db: Some(134_217_729),
            graph_db: Some(0),
            memory_wal: None,
            graph_wal: None,
        };
        let (bad, value) = evaluate_sizes(&sizes, &limits());
        assert!(bad);
        assert!(
            value.starts_with("超限:（ memory.db=134217729B"),
            "value: {value}"
        );
        assert!(!value.contains("单库软线"));
    }

    #[test]
    fn missing_db_paths_report_unavailable() {
        // 对拍 W10：数据库主文件缺失 → 不可用(2)。
        let dir = std::env::temp_dir().join("claw-probe-core-w10-missing-db");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create dir");
        let memory_db = dir.join("memory.db-wal");
        std::fs::write(&memory_db, vec![0u8; 4096]).expect("write wal only");
        let graph_db = dir.join("graph-checkpoints.db");
        let result = probe_wal_db_sizes(&dir.join("memory.db"), &graph_db, &limits());
        assert_eq!(result.status, crate::report::ProbeStatus::Unavailable);
        assert!(
            result.value.starts_with(&format!(
                "数据库文件缺失: {}",
                dir.join("memory.db").display()
            )),
            "value: {}",
            result.value
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn probe_wal_db_sizes_pass_value_matches_script_order() {
        // 文件编排：memory WAL 20MiB + graph WAL 20MiB → 判 1（W1 全链路对拍）。
        let dir = std::env::temp_dir().join("claw-probe-core-w1-fixture");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create dir");
        let memory_db = dir.join("memory.db");
        let graph_db = dir.join("graph-checkpoints.db");
        std::fs::write(&memory_db, b"").expect("write memory db");
        std::fs::write(&graph_db, b"").expect("write graph db");
        std::fs::write(dir.join("memory.db-wal"), vec![0u8; 20_971_520]).expect("write memory wal");
        std::fs::write(dir.join("graph-checkpoints.db-wal"), vec![0u8; 20_971_520])
            .expect("write graph wal");
        let result = probe_wal_db_sizes(&memory_db, &graph_db, &limits());
        assert_eq!(result.probe, "wal_db_sizes");
        assert_eq!(result.status, crate::report::ProbeStatus::Threshold);
        assert!(
            result.value.contains("两库合计41943040B>合计软线33554432"),
            "value: {}",
            result.value
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn wal_sidecar_name_follows_database_name() {
        // <db>-wal sidecar 派生：含目录与扩展名。
        let dir = std::env::temp_dir().join("claw-probe-core-walname");
        std::fs::create_dir_all(&dir).expect("create dir");
        let db = dir.join("custom-name.sqlite3");
        assert_eq!(wal_path(&db), dir.join("custom-name.sqlite3-wal"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
