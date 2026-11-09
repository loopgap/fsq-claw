//! Shared resource configuration uses the runtime's API types.

pub use claw_api::budget::{OsMemoryLimits, ResourceLimits, StorageLimits};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Config, ConfigPatch, RuntimeConfig};

    #[test]
    fn old_runtime_config_uses_resource_defaults() {
        let parsed: RuntimeConfig = toml::from_str("max_outstanding_runs = 8\n").unwrap();
        assert_eq!(parsed.resources, ResourceLimits::default());
        assert_eq!(parsed.max_outstanding_runs, 8);
    }

    #[test]
    fn old_storage_config_inherits_per_database_and_backup_limits() {
        let parsed: StorageLimits =
            toml::from_str("wal_soft_bytes = 1048576\nwal_reserve_bytes = 1048576\n").unwrap();
        assert_eq!(parsed.wal_per_database_soft_bytes, 24 * 1024 * 1024);
        assert_eq!(parsed.wal_per_database_hard_bytes, 32 * 1024 * 1024);
        assert_eq!(parsed.wal_transaction_growth_bytes, 2 * 1024 * 1024);
        assert_eq!(parsed.backup_deadline_ms, 60_000);
        assert!(parsed.validate().is_ok());
    }

    #[test]
    fn invalid_budget_is_rejected_and_cannot_be_hot_patched() {
        let mut config = Config::default();
        config.runtime.resources.storage.volume_bytes -= 1;
        assert!(config.patched(&ConfigPatch::default()).is_err());
        assert!(toml::from_str::<ConfigPatch>("[runtime.resources]\nactive_tasks = 1\n").is_err());
    }
}
