//! 健康探测的可下沉事实源（文件类探测点）。
//!
//! 下沉自 `scripts/deploy/health-probe.sh`（脚本本阶段保持不动，两实现并行
//! 对拍）。模块划分：
//! - [`ledger`]：存储台账 JSON → 6 类用量合计（探测点 `storage_ledger`）；
//! - [`threshold`]：WAL 与数据库尺寸的四条停止线（探测点 `wal_db_sizes`）；
//! - [`report`]：三态判定与 NDJSON/人读输出（monitor-contract 第 1 节协议面）。
//!
//! 网络与进程类探测点（`binary_alive`/`gateway_tcp`/`agent_socket_observe`/
//! `log_tail`/`disk_free`）未在本库下沉，仍归 health-probe.sh——不伪造。
//!
//! 依赖只有 `serde_json` 与 `thiserror`；不引入任何其他外部依赖。

pub mod ledger;
pub mod report;
pub mod threshold;

use std::path::PathBuf;

/// 环境变量装配错误（变量名 + 值）。
#[derive(Debug, Error, PartialEq, Eq)]
#[error("环境变量 {name}='{value}' 不是非负整数")]
pub struct EnvVarError {
    /// 变量名。
    pub name: String,
    /// 非法值。
    pub value: String,
}

use thiserror::Error;

/// 探测缺省值与环境变量装配（与 health-probe.sh :95-111 同名同缺省；
/// 旗标优先级：调用方用 CLI 旗标覆盖本结构字段）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeDefaults {
    /// 数据根目录（`CLAW_DATA_ROOT`，缺省 "memory"）。
    pub data_root: PathBuf,
    /// memory 数据库路径（`CLAW_MEMORY_DB`，缺省 `<data_root>/memory.db`）。
    pub memory_db: Option<PathBuf>,
    /// graph 数据库路径（`CLAW_GRAPH_DB`，缺省 `<data_root>/graph-checkpoints.db`）。
    pub graph_db: Option<PathBuf>,
    /// WAL 与数据库阈值。
    pub limits: threshold::WalLimits,
    /// 台账 reserved_bytes 上限（`CLAW_PROBE_LEDGER_MAX_RESERVED_BYTES`，
    /// 缺省 0 = 不限）。
    pub ledger_max_reserved_bytes: u64,
}

impl Default for ProbeDefaults {
    fn default() -> Self {
        Self {
            data_root: PathBuf::from("memory"),
            memory_db: None,
            graph_db: None,
            limits: threshold::WalLimits::default(),
            ledger_max_reserved_bytes: 0,
        }
    }
}

impl ProbeDefaults {
    /// 从环境变量装配（脚本 :95-111 语义：变量缺省 → 缺省值；设置了但不是
    /// 非负整数 → 显式报错，不静默吞掉）。
    ///
    /// # Errors
    /// 任一 `CLAW_*` 数值变量非法时返回 [`EnvVarError`]。
    pub fn from_env() -> Result<Self, EnvVarError> {
        let mut defaults = Self::default();
        if let Some(value) = env_path("CLAW_DATA_ROOT")? {
            defaults.data_root = value;
        }
        defaults.memory_db = env_path("CLAW_MEMORY_DB")?;
        defaults.graph_db = env_path("CLAW_GRAPH_DB")?;
        defaults.limits.max_db_bytes =
            env_u64("CLAW_PROBE_MAX_DB_BYTES", defaults.limits.max_db_bytes)?;
        defaults.limits.per_db_soft = env_u64(
            "CLAW_PROBE_WAL_PER_DB_SOFT_BYTES",
            defaults.limits.per_db_soft,
        )?;
        defaults.limits.per_db_hard =
            env_u64("CLAW_PROBE_MAX_WAL_BYTES", defaults.limits.per_db_hard)?;
        defaults.limits.combined_soft = env_u64(
            "CLAW_PROBE_WAL_COMBINED_SOFT_BYTES",
            defaults.limits.combined_soft,
        )?;
        defaults.limits.combined_hard = env_u64(
            "CLAW_PROBE_WAL_COMBINED_HARD_BYTES",
            defaults.limits.combined_hard,
        )?;
        defaults.ledger_max_reserved_bytes = env_u64(
            "CLAW_PROBE_LEDGER_MAX_RESERVED_BYTES",
            defaults.ledger_max_reserved_bytes,
        )?;
        Ok(defaults)
    }

    /// 派生两数据库路径（脚本 :157-158：显式环境变量优先于数据根派生）。
    #[must_use]
    pub fn derived_memory_db(&self) -> PathBuf {
        self.memory_db
            .clone()
            .unwrap_or_else(|| self.data_root.join("memory.db"))
    }

    /// 派生 graph 数据库路径（缺省 `<data_root>/graph-checkpoints.db`，
    /// 生产存储布局 services.rs:175）。
    #[must_use]
    pub fn derived_graph_db(&self) -> PathBuf {
        self.graph_db
            .clone()
            .unwrap_or_else(|| self.data_root.join("graph-checkpoints.db"))
    }

    /// 派生台账路径（`<data_root>/.claw-storage-ledger.json`）。
    #[must_use]
    pub fn derived_ledger_path(&self) -> PathBuf {
        self.data_root.join(".claw-storage-ledger.json")
    }
}

fn env_u64(name: &str, fallback: u64) -> Result<u64, EnvVarError> {
    match std::env::var(name) {
        Ok(value) if value.is_empty() => Ok(fallback),
        Ok(value) => value.parse::<u64>().map_err(|_| EnvVarError {
            name: name.to_string(),
            value: value.clone(),
        }),
        Err(_) => Ok(fallback),
    }
}

fn env_path(name: &str) -> Result<Option<PathBuf>, EnvVarError> {
    match std::env::var(name) {
        Ok(value) if value.is_empty() => Ok(None),
        Ok(value) => Ok(Some(PathBuf::from(value))),
        Err(_) => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_match_health_probe_defaults() {
        let defaults = ProbeDefaults::default();
        assert_eq!(defaults.data_root, PathBuf::from("memory"));
        assert_eq!(defaults.limits, threshold::WalLimits::default());
        assert_eq!(defaults.limits.max_db_bytes, 134_217_728);
        assert_eq!(defaults.limits.per_db_soft, 25_165_824);
        assert_eq!(defaults.limits.per_db_hard, 33_554_432);
        assert_eq!(defaults.limits.combined_soft, 33_554_432);
        assert_eq!(defaults.limits.combined_hard, 67_108_864);
        assert_eq!(defaults.ledger_max_reserved_bytes, 0);
        // 派生路径与脚本 :157-158 一致。
        assert_eq!(
            defaults.derived_memory_db(),
            PathBuf::from("memory/memory.db")
        );
        assert_eq!(
            defaults.derived_graph_db(),
            PathBuf::from("memory/graph-checkpoints.db")
        );
        assert_eq!(
            defaults.derived_ledger_path(),
            PathBuf::from("memory/.claw-storage-ledger.json")
        );
    }

    #[test]
    fn explicit_db_paths_win_over_data_root_derivation() {
        let defaults = ProbeDefaults {
            data_root: PathBuf::from("other-root"),
            memory_db: Some(PathBuf::from("/explicit/memory.db")),
            ..ProbeDefaults::default()
        };
        assert_eq!(
            defaults.derived_memory_db(),
            PathBuf::from("/explicit/memory.db")
        );
        assert_eq!(
            defaults.derived_graph_db(),
            PathBuf::from("other-root/graph-checkpoints.db")
        );
    }

    #[test]
    fn from_env_reads_and_validates_variables() {
        // SAFETY: 专用测试变量名，只在本测试内 set/remove；edition 2024 起
        // set_var/remove_var 是 unsafe（进程环境并发修改风险），测试代码例外
        // 规则下保持最小使用并在此说明。
        unsafe {
            std::env::set_var("CLAW_PROBE_MAX_WAL_BYTES", "1024");
            std::env::set_var("CLAW_DATA_ROOT", "fixture-root");
        }
        let defaults = ProbeDefaults::from_env().expect("valid env");
        assert_eq!(defaults.limits.per_db_hard, 1024);
        assert_eq!(defaults.data_root, PathBuf::from("fixture-root"));
        unsafe {
            std::env::set_var("CLAW_PROBE_MAX_WAL_BYTES", "not-a-number");
        }
        let error = ProbeDefaults::from_env().expect_err("invalid env");
        assert_eq!(
            error.to_string(),
            "环境变量 CLAW_PROBE_MAX_WAL_BYTES='not-a-number' 不是非负整数"
        );
        unsafe {
            std::env::remove_var("CLAW_PROBE_MAX_WAL_BYTES");
            std::env::remove_var("CLAW_DATA_ROOT");
        }
    }
}
