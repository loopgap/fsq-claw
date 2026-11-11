//! API 密钥安全存储模块
//!
//! 使用系统密钥环（keyring）安全存储 API 密钥，
//! 避免明文存储到配置文件中。

use crate::config::Config;
use claw_api::ClawError;
#[cfg(feature = "keyring")]
use keyring::Entry;
#[cfg(feature = "keyring")]
use tracing::debug;
#[cfg(test)] // 仅 migrate_from_config（测试专用）使用
use tracing::info;

/// 密钥环服务名称
const SERVICE_NAME: &str = "claw-ai";

/// 凭据存储管理器
///
/// 使用系统密钥环安全存储和管理 API 密钥。
/// 支持多个 provider 的密钥独立存储。
#[derive(Debug)]
pub struct CredentialStore {
    service_name: String,
}

impl CredentialStore {
    /// 创建新的 `CredentialStore` 实例
    ///
    /// # Examples
    ///
    /// ```rust
    /// use claw_config::CredentialStore;
    ///
    /// let store = CredentialStore::new();
    /// ```
    #[must_use]
    pub fn new() -> Self {
        Self {
            service_name: SERVICE_NAME.to_string(),
        }
    }

    /// 使用自定义服务名称创建 `CredentialStore`
    ///
    /// # Arguments
    ///
    /// * `service_name` - 自定义的密钥环服务名称
    #[cfg(test)] // 生产代码未调用，仅本文件测试使用
    pub fn with_service_name(service_name: impl Into<String>) -> Self {
        Self {
            service_name: service_name.into(),
        }
    }

    /// 存储 API 密钥到系统密钥环
    ///
    /// # Arguments
    ///
    /// * `provider` - 提供商名称（如 "anthropic", "openai", "ollama"）
    /// * `api_key` - 要存储的 API 密钥
    ///
    /// # Errors
    ///
    /// 返回 `ClawError::CredentialError` 如果密钥环操作失败
    ///
    /// # Examples
    ///
    /// ```rust,no_run
    /// use claw_config::CredentialStore;
    ///
    /// let store = CredentialStore::new();
    /// store.store("anthropic", "sk-ant-api-key-here").unwrap();
    /// ```
    pub fn store(&self, provider: &str, api_key: &str) -> Result<(), ClawError> {
        #[cfg(not(feature = "keyring"))]
        {
            let _ = (provider, api_key, &self.service_name);
            Err(ClawError::CredentialError(
                "keyring support is disabled in this build".to_string(),
            ))
        }

        #[cfg(feature = "keyring")]
        {
            let username = format!("{provider}_api_key");
            let entry = Entry::new(&self.service_name, &username).map_err(|e| {
                ClawError::CredentialError(format!("Failed to create keyring entry: {e}"))
            })?;

            entry.set_password(api_key).map_err(|e| {
                ClawError::CredentialError(format!("Failed to store credential: {e}"))
            })?;

            debug!(provider = provider, "API key stored to keyring");
            Ok(())
        }
    }

    /// 从系统密钥环获取 API 密钥
    ///
    /// # Arguments
    ///
    /// * `provider` - 提供商名称
    ///
    /// # Returns
    ///
    /// 返回存储的 API 密钥，如果未找到则返回 `ClawError::CredentialNotFound`
    ///
    /// # Errors
    ///
    /// Returns `ClawError::CredentialNotFound` if no key exists for the provider,
    /// or `ClawError::CredentialError` if the keyring operation fails.
    ///
    /// # Examples
    ///
    /// ```rust,no_run
    /// use claw_config::CredentialStore;
    ///
    /// let store = CredentialStore::new();
    /// match store.get("anthropic") {
    ///     Ok(key) => println!("Found key"),
    ///     Err(_) => println!("Key not found"),
    /// }
    /// ```
    pub fn get(&self, provider: &str) -> Result<String, ClawError> {
        #[cfg(not(feature = "keyring"))]
        {
            let _ = &self.service_name;
            Err(ClawError::CredentialNotFound(format!(
                "No credential found for provider: {provider} (keyring disabled)"
            )))
        }

        #[cfg(feature = "keyring")]
        {
            let username = format!("{provider}_api_key");
            let entry = Entry::new(&self.service_name, &username).map_err(|e| {
                ClawError::CredentialError(format!("Failed to create keyring entry: {e}"))
            })?;

            entry.get_password().map_err(|e| match e {
                keyring::Error::NoEntry => ClawError::CredentialNotFound(format!(
                    "No credential found for provider: {provider}"
                )),
                _ => ClawError::CredentialError(format!("Failed to get credential: {e}")),
            })
        }
    }

    /// 从系统密钥环删除 API 密钥
    ///
    /// # Arguments
    ///
    /// * `provider` - 提供商名称
    ///
    /// # Errors
    ///
    /// 返回 `ClawError::CredentialNotFound` 如果密钥不存在
    /// 返回 `ClawError::CredentialError` 如果删除操作失败
    ///
    /// # Examples
    ///
    /// ```rust,no_run
    /// use claw_config::CredentialStore;
    ///
    /// let store = CredentialStore::new();
    /// store.delete("anthropic").unwrap();
    /// ```
    pub fn delete(&self, provider: &str) -> Result<(), ClawError> {
        #[cfg(not(feature = "keyring"))]
        {
            let _ = &self.service_name;
            Err(ClawError::CredentialNotFound(format!(
                "No credential found for provider: {provider} (keyring disabled)"
            )))
        }

        #[cfg(feature = "keyring")]
        {
            let username = format!("{provider}_api_key");
            let entry = Entry::new(&self.service_name, &username).map_err(|e| {
                ClawError::CredentialError(format!("Failed to create keyring entry: {e}"))
            })?;

            entry.delete_credential().map_err(|e| match e {
                keyring::Error::NoEntry => ClawError::CredentialNotFound(format!(
                    "No credential found for provider: {provider}"
                )),
                _ => ClawError::CredentialError(format!("Failed to delete credential: {e}")),
            })?;

            debug!(provider = provider, "API key deleted from keyring");
            Ok(())
        }
    }

    /// 检查指定 provider 是否存在存储的密钥
    ///
    /// # Arguments
    ///
    /// * `provider` - 提供商名称
    ///
    /// # Returns
    ///
    /// `true` 如果密钥存在，`false` 否则
    #[must_use]
    pub fn has(&self, provider: &str) -> bool {
        self.get(provider).is_ok()
    }

    /// 列出所有已存储的 provider 名称
    ///
    /// 注意：由于 keyring API 限制，此方法通过尝试已知的 provider 名称来检测。
    /// 使用 `with_known_providers` 可传入自定义列表。
    ///
    /// # Returns
    ///
    /// 返回已存储密钥的 provider 名称列表
    #[cfg(test)] // 生产代码未调用，仅本文件测试使用
    #[must_use]
    pub fn list_providers(&self) -> Vec<String> {
        self.list_providers_from(&["anthropic", "openai", "ollama"])
    }

    /// 从指定的 provider 名称列表中筛选出已存储密钥的条目。
    ///
    /// 新增 provider 时只需将名称加入调用方的列表，无需修改此模块。
    #[cfg(test)] // 生产代码未调用，仅 list_providers（同为测试）与本文件测试使用
    #[must_use]
    pub fn list_providers_from(&self, candidates: &[&str]) -> Vec<String> {
        candidates
            .iter()
            .filter(|p| self.has(p))
            .map(ToString::to_string)
            .collect()
    }
}

impl Default for CredentialStore {
    fn default() -> Self {
        Self::new()
    }
}

/// 从配置文件迁移 API 密钥到系统密钥环
///
/// 读取配置文件中的明文 API 密钥，将其存储到系统密钥环中，
/// 并清除配置文件中的明文密钥。
///
/// # Arguments
///
/// * `config` - 可变引用到 Config 结构体
///
/// # Returns
///
/// 返回成功迁移的 provider 数量
///
/// # Errors
///
/// 返回 `ClawError::CredentialError` 如果迁移过程中出错
///
/// # Examples
///
/// ```ignore
/// use claw_config::{Config, migrate_from_config};
///
/// let mut config = Config::default();
/// let migrated = migrate_from_config(&mut config).unwrap();
/// println!("Migrated {} providers", migrated);
/// ```
#[cfg(test)] // 生产代码未调用（明文密钥迁移入口未接线），仅本文件测试使用
pub fn migrate_from_config(config: &mut Config) -> Result<usize, ClawError> {
    let store = CredentialStore::new();
    let mut migrated_count = 0;

    // 迁移 Anthropic API key
    if let Some(ref mut anthropic) = config.providers.anthropic
        && let Some(ref api_key) = anthropic.api_key
        && !api_key.is_empty()
    {
        info!("Migrating Anthropic API key to keyring");
        store.store("anthropic", api_key)?;
        anthropic.api_key = None;
        migrated_count += 1;
    }

    if let Some(ref mut openai) = config.providers.openai
        && let Some(ref api_key) = openai.api_key
        && !api_key.is_empty()
    {
        info!("Migrating OpenAI API key to keyring");
        store.store("openai", api_key)?;
        openai.api_key = None;
        migrated_count += 1;
    }

    if let Some(ref mut ollama) = config.providers.ollama
        && let Some(ref api_key) = ollama.api_key
        && !api_key.is_empty()
    {
        info!("Migrating Ollama API key to keyring");
        store.store("ollama", api_key)?;
        ollama.api_key = None;
        migrated_count += 1;
    }

    if migrated_count > 0 {
        info!(
            count = migrated_count,
            "Successfully migrated API keys to keyring"
        );
    }

    Ok(migrated_count)
}

/// 从密钥环加载 API 密钥到配置结构
///
/// 用于在运行时从系统密钥环恢复 API 密钥到内存中的配置结构。
///
/// # Arguments
///
/// * `config` - 可变引用到 Config 结构体
///
/// # Returns
///
/// 返回成功加载的 provider 数量
///
/// # Errors
///
/// Returns `ClawError::CredentialError` if any keyring operation fails.
pub fn load_credentials_to_config(config: &mut Config) -> Result<usize, ClawError> {
    let store = CredentialStore::new();
    load_credentials_from(config, |provider| store.get(provider))
}

fn load_credentials_from(
    config: &mut Config,
    mut get: impl FnMut(&str) -> Result<String, ClawError>,
) -> Result<usize, ClawError> {
    let mut loaded_count = 0;

    // 加载 Anthropic API key
    if let Some(ref mut anthropic) = config.providers.anthropic
        && anthropic.api_key.is_none()
    {
        match get("anthropic") {
            Ok(key) => {
                anthropic.api_key = Some(key);
                loaded_count += 1;
            }
            Err(ClawError::CredentialNotFound(_)) => {}
            Err(e) => return Err(e),
        }
    }

    if let Some(ref mut openai) = config.providers.openai
        && openai.api_key.is_none()
    {
        match get("openai") {
            Ok(key) => {
                openai.api_key = Some(key);
                loaded_count += 1;
            }
            Err(ClawError::CredentialNotFound(_)) => {}
            Err(e) => return Err(e),
        }
    }

    if let Some(ref mut ollama) = config.providers.ollama
        && ollama.api_key.is_none()
    {
        match get("ollama") {
            Ok(key) => {
                ollama.api_key = Some(key);
                loaded_count += 1;
            }
            Err(ClawError::CredentialNotFound(_)) => {}
            Err(e) => return Err(e),
        }
    }

    Ok(loaded_count)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 测试 CredentialStore 的创建
    #[test]
    fn test_credential_store_new() {
        let store = CredentialStore::new();
        assert_eq!(store.service_name, SERVICE_NAME);
    }

    /// 测试自定义服务名称
    #[test]
    fn test_credential_store_with_custom_service_name() {
        let store = CredentialStore::with_service_name("custom-service");
        assert_eq!(store.service_name, "custom-service");
    }

    /// 测试 Default trait 实现
    #[test]
    fn test_credential_store_default() {
        let store = CredentialStore::default();
        assert_eq!(store.service_name, SERVICE_NAME);
    }

    /// 测试密钥存储和获取（需要系统密钥环支持）
    ///
    /// 注意：此测试在 CI 环境中可能会失败，因为 CI 通常没有密钥环服务
    #[test]
    #[ignore = "requires system keyring service"]
    fn test_store_and_get_credential() {
        let store = CredentialStore::with_service_name("claw-test");
        let provider = "test_provider";
        let api_key = "test-api-key-12345";

        // 存储密钥
        store
            .store(provider, api_key)
            .expect("Failed to store credential");

        // 获取密钥
        let retrieved = store.get(provider).expect("Failed to get credential");
        assert_eq!(retrieved, api_key);

        // 清理
        store.delete(provider).expect("Failed to delete credential");
    }

    /// 测试删除不存在的密钥
    #[test]
    #[ignore = "requires system keyring service"]
    fn test_delete_nonexistent_credential() {
        let store = CredentialStore::with_service_name("claw-test");
        let result = store.delete("nonexistent_provider");
        assert!(matches!(result, Err(ClawError::CredentialNotFound(_))));
    }

    /// 测试 has 方法
    #[test]
    #[ignore = "requires system keyring service"]
    fn test_has_credential() {
        let store = CredentialStore::with_service_name("claw-test");
        let provider = "test_has_provider";
        let api_key = "test-key";

        // 确保不存在
        let _ = store.delete(provider);

        assert!(!store.has(provider));

        // 存储
        store.store(provider, api_key).expect("Failed to store");

        assert!(store.has(provider));

        // 清理
        store.delete(provider).expect("Failed to delete");
    }

    /// 测试 list_providers 方法
    #[test]
    #[ignore = "requires a dedicated system keyring test environment"]
    fn test_list_providers() {
        let store = CredentialStore::with_service_name("claw-test");
        // 这个测试不会检查具体内容，因为依赖于系统状态
        let _providers = store.list_providers();
    }

    #[test]
    fn test_list_providers_from_empty() {
        let store = CredentialStore::new();
        assert!(store.list_providers_from(&[]).is_empty());
    }

    /// 测试迁移函数（模拟场景）
    #[test]
    fn test_migrate_from_config_empty() {
        let mut config = Config::default();
        let result = migrate_from_config(&mut config);
        // 空配置应该返回 0 个迁移
        assert!(result.is_ok());
        assert_eq!(result.unwrap(), 0);
    }

    /// 测试 load_credentials_to_config 函数
    #[test]
    fn test_load_credentials_to_config_empty() {
        let mut config = Config::default();
        let mut requests = Vec::new();
        let loaded = load_credentials_from(&mut config, |provider| {
            requests.push(provider.to_string());
            Err(ClawError::CredentialNotFound(provider.to_string()))
        })
        .unwrap();
        assert_eq!(loaded, 0);
        assert_eq!(requests, ["anthropic"]);
        assert!(config.providers.anthropic.unwrap().api_key.is_none());
    }

    #[test]
    fn test_load_credentials_to_config_fills_missing_key() {
        let mut config = Config::default();
        config.providers.openai = config.providers.anthropic.clone();
        config.providers.ollama = Config::embedded_default().providers.ollama;
        let mut requests = Vec::new();
        let loaded = load_credentials_from(&mut config, |provider| {
            requests.push(provider.to_string());
            Ok(format!("{provider}-test-key"))
        })
        .unwrap();
        assert_eq!(loaded, 3);
        assert_eq!(requests, ["anthropic", "openai", "ollama"]);
        assert_eq!(
            config.providers.anthropic.unwrap().api_key.as_deref(),
            Some("anthropic-test-key")
        );
        assert_eq!(
            config.providers.openai.unwrap().api_key.as_deref(),
            Some("openai-test-key")
        );
        assert_eq!(
            config.providers.ollama.unwrap().api_key.as_deref(),
            Some("ollama-test-key")
        );
    }

    #[test]
    fn test_load_credentials_to_config_preserves_existing_key() {
        let mut config = Config::default();
        config.providers.anthropic.as_mut().unwrap().api_key = Some("existing-key".to_string());
        let loaded = load_credentials_from(&mut config, |_| {
            panic!("existing keys must not be read from the credential store")
        })
        .unwrap();
        assert_eq!(loaded, 0);
        assert_eq!(
            config.providers.anthropic.unwrap().api_key.as_deref(),
            Some("existing-key")
        );
    }

    #[test]
    fn test_load_credentials_to_config_skips_absent_providers() {
        let mut config = Config::default();
        config.providers.anthropic = None;
        config.providers.openai = None;
        config.providers.ollama = None;
        let loaded = load_credentials_from(&mut config, |_| {
            panic!("absent providers must not be read from the credential store")
        })
        .unwrap();
        assert_eq!(loaded, 0);
        assert!(config.providers.anthropic.is_none());
        assert!(config.providers.openai.is_none());
        assert!(config.providers.ollama.is_none());
    }

    #[test]
    fn test_load_credentials_to_config_propagates_read_failure() {
        let mut config = Config::default();
        config.providers.openai = config.providers.anthropic.clone();
        let mut requests = Vec::new();
        let error = load_credentials_from(&mut config, |provider| {
            requests.push(provider.to_string());
            Err(ClawError::CredentialError("test read failure".to_string()))
        })
        .unwrap_err();
        assert!(
            matches!(error, ClawError::CredentialError(message) if message == "test read failure")
        );
        assert_eq!(requests, ["anthropic"]);
        assert!(config.providers.anthropic.unwrap().api_key.is_none());
        assert!(config.providers.openai.unwrap().api_key.is_none());
    }
}
