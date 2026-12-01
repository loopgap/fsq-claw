//! 存储台账（`.claw-storage-ledger.json`）→ 6 类用量合计。
//!
//! 复刻 `health-probe.sh` 探测点 `storage_ledger`（:362-484）的内嵌 Python 口径，
//! 该口径对齐运行时 `ledger_usage`（crates/claw-runtime/src/storage_budget.rs:
//! 1515-1547）与 `Usage::total`（:1351-1356）：
//! - `reservations` 全部 `StorageDemand.bytes`；
//! - `request_tails` 每条 `TailRecord` 的 `remaining`（memory→类 2、graph→类 3）
//!   与 `in_flight` 每个分配的 `tail`（类 2/3）及 `demands`；
//! - `pending_main_growth` 全部值（key=="graph" → 类 1，否则类 0）。
//!
//! 6 类索引与运行时 `class_index`（storage_budget.rs:1549-1560）一致：
//! 0 memory_database、1 graph_database、2 memory_wal（含 recovery）、
//! 3 graph_wal（含 recovery）、4 backups_and_temporary、5 logs_and_audit；
//! class 字段缺失或非法时归 unknown（运行时 `Usage::add` 的兜底语义），
//! 合计不受影响。台账文件硬上限 256 KiB（storage_budget.rs:452-454）。

use crate::report::ProbeResult;
use std::path::Path;
use thiserror::Error;

/// 台账文件硬上限：256 KiB（运行时同口径）。
pub const LEDGER_MAX_BYTES: usize = 256 * 1024;

/// 探测/求和错误。错误消息与脚本内嵌 Python 的输出对齐
/// （test-health-probe.sh 断言的子串：`RESERVED_EXCEED …`、`LEDGER_VERSION …`、
/// `TAIL_NOT_OBJECT …`）。
#[derive(Debug, Error, PartialEq, Eq)]
pub enum LedgerError {
    /// 文件存在但读取失败（判不可用 2）。
    #[error("READ_FAIL {path}: {kind:?}")]
    ReadFail {
        /// 台账路径。
        path: String,
        /// 底层 IO 错误类别（`std::io::ErrorKind`，可比较）。
        kind: std::io::ErrorKind,
    },
    /// 超过 256 KiB 硬上限（判 1）。
    #[error("LEDGER_OVERSIZE {size} > {max}")]
    Oversize {
        /// 实际字节数。
        size: usize,
        /// 上限字节数。
        max: usize,
    },
    /// JSON 解析失败（判 1）。
    #[error("PARSE_FAIL {message}")]
    ParseFail {
        /// 解析器错误消息。
        message: String,
    },
    /// 顶层不是 JSON object（判 1；Python 探针此时同样以非 0 退出判 1）。
    #[error("LEDGER_NOT_OBJECT（顶层不是 JSON object）")]
    NotObject,
    /// version 不是 2 或 3（判 1；v3 为当前运行时写出版本，v2 为迁移前兼容口径）。
    #[error("LEDGER_VERSION {found}（运行时要求 version=2 或 3）")]
    VersionMismatch {
        /// 读到的 version 展示值（缺失/None 显示 "None"）。
        found: String,
    },
    /// reservations 不是 object（判 1）。
    #[error("RESERVATIONS_NOT_OBJECT")]
    ReservationsNotObject,
    /// 某 db 的 demands 不是 array（判 1）。
    #[error("DEMANDS_NOT_LIST {where_}")]
    DemandsNotList {
        /// 归因路径（db 名或 trace/alloc 链）。
        where_: String,
    },
    /// demand.bytes 不是非负整数（判 1；bool/浮点/负数/字符串同判）。
    #[error("DEMAND_BYTES_INVALID {where_}")]
    DemandBytesInvalid {
        /// 归因路径。
        where_: String,
    },
    /// request_tails 不是 object（判 1）。
    #[error("REQUEST_TAILS_NOT_OBJECT")]
    RequestTailsNotObject,
    /// TailRecord 不是 object（判 1）。
    #[error("TAIL_RECORD_NOT_OBJECT {where_}")]
    TailRecordNotObject {
        /// 归因 trace。
        where_: String,
    },
    /// remaining/tail 不是 object（判 1）。
    #[error("TAIL_NOT_OBJECT {where_}")]
    TailNotObject {
        /// 归因路径。
        where_: String,
    },
    /// RequestWalTail 两字段缺失或非非负整数（判 1）。
    #[error("TAIL_BYTES_INVALID {where_}")]
    TailBytesInvalid {
        /// 归因路径。
        where_: String,
    },
    /// in_flight 不是 object（判 1）。
    #[error("IN_FLIGHT_NOT_OBJECT {where_}")]
    InFlightNotObject {
        /// 归因 trace。
        where_: String,
    },
    /// 分配项不是 object（判 1）。
    #[error("ALLOCATION_NOT_OBJECT {where_}")]
    AllocationNotObject {
        /// 归因路径。
        where_: String,
    },
    /// pending_main_growth 不是 object（判 1）。
    #[error("PENDING_MAIN_GROWTH_NOT_OBJECT")]
    PendingMainGrowthNotObject,
    /// pending_main_growth 值不是非负整数（判 1）。
    #[error("PENDING_GROWTH_INVALID {key}")]
    PendingGrowthInvalid {
        /// 归因 key。
        key: String,
    },
    /// 求和溢出 u64（运行时 `Usage::add` 同文案）。
    #[error("storage accounting overflow")]
    Overflow,
    /// 超过 `CLAW_PROBE_LEDGER_MAX_RESERVED_BYTES`（判 1）。
    #[error("RESERVED_EXCEED {total} > {max}")]
    ReservedExceed {
        /// 实际合计。
        total: u64,
        /// 上限。
        max: u64,
    },
}

impl LedgerError {
    /// 三态归并（脚本 :478-483）：ReadFail → unavailable(2)，其余 → threshold(1)。
    #[must_use]
    pub fn exit_code(&self) -> i32 {
        match self {
            LedgerError::ReadFail { .. } => 2,
            _ => 1,
        }
    }
}

/// 台账求和结果：6 类用量 + unknown + 合计 + 计数。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LedgerOutcome {
    /// 6 类用量（索引语义见模块文档）。
    pub classes: [u64; 6],
    /// class 字段缺失或非法的 demand 字节合计（运行时 unknown 兜底语义）。
    pub unknown: u64,
    /// 合计（运行时 `reserved_bytes` 等价值；= classes 之和 + unknown）。
    pub total: u64,
    /// reservations 计数（运行时 `ledger_entries` 口径：
    /// reservations 数 + request_tails 数 + in_flight 分配数）。
    pub reservation_entries: usize,
    /// demand 条目数（reservations 与 in_flight demands 之和）。
    pub demand_count: usize,
}

impl LedgerOutcome {
    /// 探测点 `value` 文案：`reserved_bytes=<t> reservations=<e> demands=<d>`。
    #[must_use]
    pub fn summary_value(&self) -> String {
        format!(
            "reserved_bytes={} reservations={} demands={}",
            self.total, self.reservation_entries, self.demand_count
        )
    }
}

/// 6 类索引常量（运行时 `class_index` 口径）。
const CLASS_MEMORY_DB: usize = 0;
const CLASS_GRAPH_DB: usize = 1;
const CLASS_MEMORY_WAL: usize = 2;
const CLASS_GRAPH_WAL: usize = 3;

/// 读文件并求和（探测点主路径）。
///
/// # Errors
/// 读取失败/超尺寸/解析失败/结构错/超上限，见 [`LedgerError`]。
pub fn probe_ledger(ledger_path: &Path, max_reserved: u64) -> Result<LedgerOutcome, LedgerError> {
    let raw = std::fs::read(ledger_path).map_err(|source| LedgerError::ReadFail {
        path: ledger_path.display().to_string(),
        kind: source.kind(),
    })?;
    sum_bytes(&raw, max_reserved)
}

/// 对台账字节求和（纯函数，测试与探测点共用）。
///
/// # Errors
/// 超尺寸/解析失败/结构错/超上限，见 [`LedgerError`]。
pub fn sum_bytes(raw: &[u8], max_reserved: u64) -> Result<LedgerOutcome, LedgerError> {
    if raw.len() > LEDGER_MAX_BYTES {
        return Err(LedgerError::Oversize {
            size: raw.len(),
            max: LEDGER_MAX_BYTES,
        });
    }
    let ledger: serde_json::Value =
        serde_json::from_slice(raw).map_err(|error| LedgerError::ParseFail {
            message: error.to_string(),
        })?;
    let Some(ledger) = ledger.as_object() else {
        return Err(LedgerError::NotObject);
    };

    // version ∉ {2,3}（Python 数值相等语义：整数/浮点数值相等都算通过，
    // 字符串/布尔/null/缺失都判错）。
    let version = ledger.get("version");
    let version_value = version.and_then(serde_json::Value::as_f64);
    let version_ok = matches!(version_value, Some(2.0 | 3.0));
    if !version_ok {
        return Err(LedgerError::VersionMismatch {
            found: display_json_value(version),
        });
    }

    let Some(reservations) = ledger
        .get("reservations")
        .and_then(serde_json::Value::as_object)
    else {
        return Err(LedgerError::ReservationsNotObject);
    };

    let mut outcome = LedgerOutcome::default();
    for (db, demands) in reservations {
        let Some(demands) = demands.as_array() else {
            return Err(LedgerError::DemandsNotList { where_: db.clone() });
        };
        for demand in demands {
            let bytes = demand.get("bytes").and_then(|b| b.as_u64());
            let Some(bytes) = bytes else {
                return Err(LedgerError::DemandBytesInvalid { where_: db.clone() });
            };
            add_demand(&mut outcome, demand, bytes)?;
            outcome.demand_count += 1;
        }
    }
    outcome.reservation_entries += reservations.len();

    // request_tails：serde 缺省空、可缺席。
    let empty_map = serde_json::Map::new();
    let request_tails = match ledger.get("request_tails") {
        None | Some(serde_json::Value::Null) => &empty_map,
        Some(value) => value
            .as_object()
            .ok_or(LedgerError::RequestTailsNotObject)?,
    };
    for (trace, record) in request_tails {
        let Some(record) = record.as_object() else {
            return Err(LedgerError::TailRecordNotObject {
                where_: trace.clone(),
            });
        };
        let remaining = record.get("remaining");
        let (memory, graph) = tail_bytes(remaining, &format!("{trace}/remaining"))?;
        accumulate(&mut outcome, CLASS_MEMORY_WAL, memory)?;
        accumulate(&mut outcome, CLASS_GRAPH_WAL, graph)?;

        let in_flight = record
            .get("in_flight")
            .and_then(serde_json::Value::as_object)
            .ok_or_else(|| LedgerError::InFlightNotObject {
                where_: trace.clone(),
            })?;
        for (alloc_id, allocation) in in_flight {
            let where_ = format!("{trace}/{alloc_id}");
            let Some(allocation) = allocation.as_object() else {
                return Err(LedgerError::AllocationNotObject { where_ });
            };
            let (memory, graph) = tail_bytes(allocation.get("tail"), &format!("{where_}/tail"))?;
            accumulate(&mut outcome, CLASS_MEMORY_WAL, memory)?;
            accumulate(&mut outcome, CLASS_GRAPH_WAL, graph)?;
            let Some(demands) = allocation
                .get("demands")
                .and_then(serde_json::Value::as_array)
            else {
                return Err(LedgerError::DemandsNotList {
                    where_: where_.clone(),
                });
            };
            for demand in demands {
                let bytes = demand.get("bytes").and_then(|b| b.as_u64());
                let Some(bytes) = bytes else {
                    return Err(LedgerError::DemandBytesInvalid { where_ });
                };
                add_demand(&mut outcome, demand, bytes)?;
                outcome.demand_count += 1;
            }
        }
        outcome.reservation_entries += 1 + in_flight.len();
    }

    // pending_main_growth：serde 缺省空、可缺席。
    let pending = match ledger.get("pending_main_growth") {
        None | Some(serde_json::Value::Null) => &empty_map,
        Some(value) => value
            .as_object()
            .ok_or(LedgerError::PendingMainGrowthNotObject)?,
    };
    for (key, value) in pending {
        let Some(bytes) = value.as_u64() else {
            return Err(LedgerError::PendingGrowthInvalid { key: key.clone() });
        };
        let class = if key == "graph" {
            CLASS_GRAPH_DB
        } else {
            CLASS_MEMORY_DB
        };
        accumulate(&mut outcome, class, bytes)?;
    }

    if max_reserved > 0 && outcome.total > max_reserved {
        return Err(LedgerError::ReservedExceed {
            total: outcome.total,
            max: max_reserved,
        });
    }
    Ok(outcome)
}

/// 探测点编排：文件缺失 → unavailable；其余错误按 [`LedgerError::exit_code`]
/// 归并；成功 → pass。`value`/`expected` 文案与脚本一致。
#[must_use]
pub fn probe_storage_ledger(ledger_path: &Path, max_reserved: u64) -> ProbeResult {
    let expected = format!(
        "{ledger} 可解析、version=2 或 3（当前运行时写 3）且 reserved_bytes 组成项（reservations demands、request_tails 的 remaining 与 in_flight tail/demands、pending_main_growth）均为非负整数",
        ledger = ledger_path.display()
    );
    if !ledger_path.is_file() {
        return ProbeResult::finish(
            "storage_ledger",
            2,
            format!(
                "台账文件不存在: {}（运行时尚未运行过或数据根配置不符）",
                ledger_path.display()
            ),
            expected,
        );
    }
    match probe_ledger(ledger_path, max_reserved) {
        Ok(outcome) => ProbeResult::finish("storage_ledger", 0, outcome.summary_value(), expected),
        Err(LedgerError::ReadFail { path, kind }) => ProbeResult::finish(
            "storage_ledger",
            2,
            format!("READ_FAIL {path}: {kind:?}"),
            expected,
        ),
        Err(LedgerError::ReservedExceed { total, max }) => ProbeResult::finish(
            "storage_ledger",
            1,
            format!(
                "RESERVED_EXCEED {total} > {max}（超过 CLAW_PROBE_LEDGER_MAX_RESERVED_BYTES 上限）"
            ),
            format!("{expected}（reserved_bytes ≤ {max}）"),
        ),
        Err(error) => ProbeResult::finish(
            "storage_ledger",
            error.exit_code(),
            error.to_string(),
            expected,
        ),
    }
}

/// `RequestWalTail` 两字段校验与求和（Python `tail_bytes`）。
fn tail_bytes(value: Option<&serde_json::Value>, where_: &str) -> Result<(u64, u64), LedgerError> {
    let Some(value) = value.and_then(serde_json::Value::as_object) else {
        return Err(LedgerError::TailNotObject {
            where_: where_.to_string(),
        });
    };
    let memory = value.get("memory_bytes").and_then(|b| b.as_u64());
    let graph = value.get("graph_bytes").and_then(|b| b.as_u64());
    match (memory, graph) {
        (Some(memory), Some(graph)) => Ok((memory, graph)),
        _ => Err(LedgerError::TailBytesInvalid {
            where_: where_.to_string(),
        }),
    }
}

/// demand 归类：class 字段为合法 StorageClass 字符串 → 对应类；否则 unknown
/// （Python 探针不校验 class，合计不受影响）。
fn add_demand(
    outcome: &mut LedgerOutcome,
    demand: &serde_json::Value,
    bytes: u64,
) -> Result<(), LedgerError> {
    let class = demand.get("class").and_then(|c| c.as_str());
    let index = match class {
        Some("memory_database") => CLASS_MEMORY_DB,
        Some("graph_database") => CLASS_GRAPH_DB,
        Some("memory_wal") | Some("memory_wal_recovery") => CLASS_MEMORY_WAL,
        Some("graph_wal") | Some("graph_wal_recovery") => CLASS_GRAPH_WAL,
        Some("backups_and_temporary") => 4,
        Some("logs_and_audit") => 5,
        _ => usize::MAX, // unknown 兜底（运行时 Usage::add 的越界分支语义）
    };
    accumulate(outcome, index, bytes)
}

/// 累加（带 u64 溢出检查；unknown 用 usize::MAX 表示）。
fn accumulate(outcome: &mut LedgerOutcome, class: usize, bytes: u64) -> Result<(), LedgerError> {
    if class == usize::MAX {
        outcome.unknown = outcome
            .unknown
            .checked_add(bytes)
            .ok_or(LedgerError::Overflow)?;
    } else if let Some(slot) = outcome.classes.get_mut(class) {
        *slot = slot.checked_add(bytes).ok_or(LedgerError::Overflow)?;
    } else {
        outcome.unknown = outcome
            .unknown
            .checked_add(bytes)
            .ok_or(LedgerError::Overflow)?;
    }
    outcome.total = outcome
        .total
        .checked_add(bytes)
        .ok_or(LedgerError::Overflow)?;
    Ok(())
}

/// version 值展示（Python `str()` 口径的常用分支：缺失/None → "None"）。
fn display_json_value(value: Option<&serde_json::Value>) -> String {
    match value {
        None | Some(serde_json::Value::Null) => "None".to_string(),
        Some(other) => match other {
            serde_json::Value::String(text) => text.clone(),
            serde_json::Value::Bool(flag) => flag.to_string(),
            serde_json::Value::Number(_) => other.to_string(),
            _ => other.to_string(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LAYOUT: &str = "{\"root\":\".\",\"memory\":\"memory.db\",\"graph\":\"graph-checkpoints.db\",\"memory_backups\":\"backups/memory\",\"graph_backups\":\"backups/graph\",\"logs\":\"logs\",\"limits\":{}}";

    fn ledger_json(reservations: &str, request_tails: &str, pending: &str) -> String {
        format!(
            "{{\"version\":2,\"layout\":{LAYOUT},\"reservations\":{reservations},\"request_tails\":{request_tails},\"pending_main_growth\":{pending}}}"
        )
    }

    #[test]
    fn s1_request_tail_only_exceeds_threshold() {
        // 对拍 test-health-probe.sh S1：请求尾 1MiB、阈值 512KiB → 判 1。
        let raw = ledger_json(
            "{}",
            "{\"trace-1\":{\"remaining\":{\"memory_bytes\":1048576,\"graph_bytes\":0},\"in_flight\":{}}}",
            "{}",
        );
        let error = sum_bytes(raw.as_bytes(), 524_288).expect_err("must exceed");
        assert_eq!(error.to_string(), "RESERVED_EXCEED 1048576 > 524288");
        assert_eq!(error.exit_code(), 1);
    }

    #[test]
    fn s2_zero_threshold_passes_with_exact_sum() {
        // 对拍 S2：阈值 0（不限）→ 通过且求和恰为 1048576。
        let raw = ledger_json(
            "{}",
            "{\"trace-1\":{\"remaining\":{\"memory_bytes\":1048576,\"graph_bytes\":0},\"in_flight\":{}}}",
            "{}",
        );
        let outcome = sum_bytes(raw.as_bytes(), 0).expect("passes");
        assert_eq!(outcome.total, 1_048_576);
        assert_eq!(outcome.reservation_entries, 1);
        assert_eq!(outcome.demand_count, 0);
        assert_eq!(outcome.classes[CLASS_MEMORY_WAL], 1_048_576);
        assert_eq!(
            outcome.summary_value(),
            "reserved_bytes=1048576 reservations=1 demands=0"
        );
    }

    #[test]
    fn s3_all_components_sum_and_entry_counts() {
        // 对拍 S3：五组成项合计 1055076，reservations 计数 3，demands 计数 2。
        let raw = ledger_json(
            "{\"alloc-1\":[{\"class\":\"memory_database\",\"bytes\":1000}]}",
            "{\"trace-1\":{\"remaining\":{\"memory_bytes\":1048576,\"graph_bytes\":0},\"in_flight\":{\"wal-1\":{\"tail\":{\"memory_bytes\":0,\"graph_bytes\":2000},\"demands\":[{\"class\":\"graph_wal\",\"bytes\":3000}],\"initial\":true}}}}",
            "{\"memory\":500}",
        );
        let outcome = sum_bytes(raw.as_bytes(), 0).expect("passes");
        assert_eq!(outcome.total, 1_055_076);
        assert_eq!(outcome.reservation_entries, 3);
        assert_eq!(outcome.demand_count, 2);
        // 6 类分组：memory_database→0、memory WAL remaining→2、graph WAL tail→3、
        // graph_wal demand→3、pending memory→0。
        assert_eq!(outcome.classes[CLASS_MEMORY_DB], 1000 + 500);
        assert_eq!(outcome.classes[CLASS_MEMORY_WAL], 1_048_576);
        assert_eq!(outcome.classes[CLASS_GRAPH_WAL], 2000 + 3000);
        assert_eq!(outcome.unknown, 0);
    }

    #[test]
    fn s4_missing_file_is_unavailable() {
        // 对拍 S4：文件缺失 → 探测点判 2。
        let path = std::env::temp_dir().join("claw-probe-core-s4-no-ledger.json");
        let _ = std::fs::remove_file(&path);
        let result = probe_storage_ledger(&path, 0);
        assert_eq!(result.status, crate::report::ProbeStatus::Unavailable);
        assert!(result.value.contains("台账文件不存在"));
    }

    #[test]
    fn s5_version_mismatch_is_threshold() {
        // 对拍 S5：version=1 → 判 1 且报 LEDGER_VERSION。
        let raw = format!("{{\"version\":1,\"layout\":{LAYOUT},\"reservations\":{{}}}}");
        let error = sum_bytes(raw.as_bytes(), 0).expect_err("must fail");
        assert!(error.to_string().starts_with("LEDGER_VERSION 1"));
        assert_eq!(error.exit_code(), 1);
    }

    #[test]
    fn s6_corrupt_request_tail_is_threshold() {
        // 对拍 S6：remaining 缺失 → TAIL_NOT_OBJECT trace-1/remaining。
        let raw = ledger_json("{}", "{\"trace-1\":{\"in_flight\":{}}}", "{}");
        let error = sum_bytes(raw.as_bytes(), 0).expect_err("must fail");
        assert_eq!(error.to_string(), "TAIL_NOT_OBJECT trace-1/remaining");
    }

    #[test]
    fn pending_growth_graph_key_goes_to_graph_class() {
        let raw = ledger_json("{}", "{}", "{\"graph\":700,\"memory\":300}");
        let outcome = sum_bytes(raw.as_bytes(), 0).expect("passes");
        assert_eq!(outcome.classes[CLASS_GRAPH_DB], 700);
        assert_eq!(outcome.classes[CLASS_MEMORY_DB], 300);
        assert_eq!(outcome.total, 1000);
    }

    #[test]
    fn unknown_class_demands_land_in_unknown_without_breaking_total() {
        // class 缺失/非法：Python 探针照样求和——合计一致，归 unknown。
        let raw = ledger_json(
            "{\"a\":[{\"bytes\":50},{\"class\":\"made_up_class\",\"bytes\":25}]}",
            "{}",
            "{}",
        );
        let outcome = sum_bytes(raw.as_bytes(), 0).expect("passes");
        assert_eq!(outcome.total, 75);
        assert_eq!(outcome.unknown, 75);
        assert_eq!(outcome.classes, [0; 6]);
        assert_eq!(outcome.demand_count, 2);
    }

    #[test]
    fn bool_and_negative_and_float_bytes_are_invalid() {
        // nonneg_int 口径：bool/浮点/负数都拒绝。
        for bytes_json in ["true", "false", "1.5", "-1", "\"5\""] {
            let raw = ledger_json(
                &format!("{{\"a\":[{{\"bytes\":{bytes_json}}}]}}"),
                "{}",
                "{}",
            );
            let error = sum_bytes(raw.as_bytes(), 0).expect_err("non-u64 bytes must fail");
            assert_eq!(
                error.to_string(),
                "DEMAND_BYTES_INVALID a",
                "bytes_json: {bytes_json}"
            );
        }
    }

    #[test]
    fn float_version_two_passes_like_python_numeric_compare() {
        // Python 2.0 == 2 → 通过（serde_json Number 类别不同须走 as_f64 口径）。
        let raw = format!("{{\"version\":2.0,\"layout\":{LAYOUT},\"reservations\":{{}}}}");
        let outcome = sum_bytes(raw.as_bytes(), 0).expect("passes");
        assert_eq!(outcome.total, 0);
        // 运行时当前写 3：v3 正例必须通过（防止回退为只接受 2）。
        let raw = format!("{{\"version\":3.0,\"layout\":{LAYOUT},\"reservations\":{{}}}}");
        let outcome = sum_bytes(raw.as_bytes(), 0).expect("v3 passes");
        assert_eq!(outcome.total, 0);
        // "2"（字符串）判错。
        let raw = format!("{{\"version\":\"2\",\"layout\":{LAYOUT},\"reservations\":{{}}}}");
        let error = sum_bytes(raw.as_bytes(), 0).expect_err("string version must fail");
        assert_eq!(
            error.to_string(),
            "LEDGER_VERSION 2（运行时要求 version=2 或 3）"
        );
        // 缺失判错，found=None。
        let raw = format!("{{\"layout\":{LAYOUT},\"reservations\":{{}}}}");
        let error = sum_bytes(raw.as_bytes(), 0).expect_err("missing version must fail");
        assert!(error.to_string().contains("LEDGER_VERSION None"));
    }

    #[test]
    fn oversize_ledger_is_threshold() {
        let big = vec![b'a'; LEDGER_MAX_BYTES + 1];
        let error = sum_bytes(&big, 0).expect_err("must fail");
        assert_eq!(
            error.to_string(),
            format!(
                "LEDGER_OVERSIZE {} > {}",
                LEDGER_MAX_BYTES + 1,
                LEDGER_MAX_BYTES
            )
        );
    }

    #[test]
    fn parse_fail_and_top_level_non_object_are_threshold() {
        let error = sum_bytes(b"not json", 0).expect_err("must fail");
        assert!(error.to_string().starts_with("PARSE_FAIL "));
        let error = sum_bytes(b"[1,2]", 0).expect_err("must fail");
        assert_eq!(
            error.to_string(),
            "LEDGER_NOT_OBJECT（顶层不是 JSON object）"
        );
    }

    #[test]
    fn probe_storage_ledger_pass_value_matches_script() {
        let dir = std::env::temp_dir().join("claw-probe-core-ledger-probe-ok");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create dir");
        let path = dir.join(".claw-storage-ledger.json");
        std::fs::write(
            &path,
            ledger_json(
                "{\"alloc-1\":[{\"class\":\"memory_database\",\"bytes\":1000}]}",
                "{\"trace-1\":{\"remaining\":{\"memory_bytes\":1048576,\"graph_bytes\":0},\"in_flight\":{}}}",
                "{}",
            ),
        )
        .expect("write ledger");
        let result = probe_storage_ledger(&path, 0);
        assert_eq!(result.probe, "storage_ledger");
        assert_eq!(result.status, crate::report::ProbeStatus::Pass);
        assert_eq!(
            result.value,
            "reserved_bytes=1049576 reservations=2 demands=1"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn probe_storage_ledger_exceed_appends_limit_suffix() {
        let dir = std::env::temp_dir().join("claw-probe-core-ledger-probe-exceed");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create dir");
        let path = dir.join(".claw-storage-ledger.json");
        std::fs::write(
            &path,
            ledger_json(
                "{}",
                "{\"trace-1\":{\"remaining\":{\"memory_bytes\":1048576,\"graph_bytes\":0},\"in_flight\":{}}}",
                "{}",
            ),
        )
        .expect("write ledger");
        let result = probe_storage_ledger(&path, 524_288);
        assert_eq!(result.status, crate::report::ProbeStatus::Threshold);
        assert!(result.value.contains("RESERVED_EXCEED 1048576 > 524288"));
        assert!(
            result
                .value
                .ends_with("（超过 CLAW_PROBE_LEDGER_MAX_RESERVED_BYTES 上限）")
        );
        assert!(result.expected.ends_with("（reserved_bytes ≤ 524288）"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
