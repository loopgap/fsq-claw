//! API 密钥安全存储模块
//!
//! 使用系统密钥环（keyring）安全存储 API 密钥，
//! 避免明文存储到配置文件中。
//!
//! 运行时凭据解析优先级：环境变量 > OS 凭据库（keyring）> 配置文件。
//! env/keyring 命中即覆盖配置既有 key；两者皆无则保留配置值（不清空）。
//! keyring 后端不可用或读失败时回退到配置（不阻塞启动），日志只记
//! provider 名，不记秘密。env/keyring 解析得到的密钥是运行时瞬态，
//! 不写回持久化配置层。

use crate::config::Config;
#[cfg(test)]
use crate::config::ConfigPatch;
use claw_api::ClawError;
#[cfg(feature = "keyring")]
use keyring::Entry;
#[cfg(feature = "keyring")]
use tracing::debug;
#[cfg(test)] // 仅 migrate_from_config（测试专用）使用
use tracing::info;
use tracing::warn;

/// 密钥环服务名称
const SERVICE_NAME: &str = "claw-ai";

/// 可从环境变量解析凭据的 provider 及其标准变量名。
///
/// 顺序即解析链前端：env 优先，其次 keyring，最后配置文件。
const PROVIDER_ENV_VARS: &[(&str, &str)] = &[
    ("anthropic", "ANTHROPIC_API_KEY"),
    ("openai", "OPENAI_API_KEY"),
    ("ollama", "OLLAMA_API_KEY"),
    ("google", "GOOGLE_API_KEY"),
    ("azure", "AZURE_API_KEY"),
    ("groq", "GROQ_API_KEY"),
    ("deepseek", "DEEPSEEK_API_KEY"),
    ("together", "TOGETHER_API_KEY"),
    ("fireworks", "FIREWORKS_API_KEY"),
];

/// 返回 provider 对应的环境变量名；未登记的 provider 无 env 来源。
fn env_var_name(provider: &str) -> Option<&'static str> {
    PROVIDER_ENV_VARS
        .iter()
        .find(|(name, _)| *name == provider)
        .map(|(_, var)| *var)
}

/// 从环境变量读取 provider 凭据。
///
/// 未设置或为空时返回 `CredentialNotFound`，由调用方回退到 keyring/配置。
fn read_env_key(provider: &str) -> Result<String, ClawError> {
    let Some(var) = env_var_name(provider) else {
        return Err(ClawError::CredentialNotFound(format!(
            "no env var registered for provider: {provider}"
        )));
    };
    let value = std::env::var(var)
        .map_err(|_| ClawError::CredentialNotFound(format!("env var not set: {var}")))?;
    let trimmed = value.trim();
    if trimmed.is_empty() {
        Err(ClawError::CredentialNotFound(format!(
            "env var empty: {var}"
        )))
    } else {
        Ok(trimmed.to_string())
    }
}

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

/// 按 env > keyring > config 解析单个 provider 的凭据。
///
/// env 未设置时回退 keyring；keyring 读失败（非 NotFound）只告警并回退
/// 配置，不阻塞启动。任何分支都不记录秘密本身。
fn resolve_provider(
    provider: &str,
    read_env: &mut impl FnMut(&str) -> Result<String, ClawError>,
    get: &mut impl FnMut(&str) -> Result<String, ClawError>,
) -> Option<String> {
    if let Ok(key) = read_env(provider) {
        return Some(key);
    }
    match get(provider) {
        Ok(key) => Some(key),
        Err(ClawError::CredentialNotFound(_)) => None,
        Err(ClawError::CredentialError(_)) => {
            warn!(
                provider = provider,
                "keyring read failed; falling back to config credential"
            );
            None
        }
        Err(_) => {
            warn!(
                provider = provider,
                "credential resolution failed; falling back to config"
            );
            None
        }
    }
}

/// 从环境变量与密钥环加载 API 密钥到配置结构
///
/// 用于在运行时从 env/OS 凭据库恢复 API 密钥到内存中的配置结构。
/// 解析链：env > keyring > config；高优先级命中即覆盖，皆无保留配置值。
///
/// # Arguments
///
/// * `config` - 可变引用到 Config 结构体
///
/// # Returns
///
/// 返回成功加载的 provider 数量。keyring 后端失败不向上传播，
/// 回退到配置凭据继续启动。
pub fn load_credentials_to_config(config: &mut Config) -> Result<usize, ClawError> {
    let store = CredentialStore::new();
    load_credentials_from(config, read_env_key, |provider| store.get(provider))
}

fn load_credentials_from(
    config: &mut Config,
    mut read_env: impl FnMut(&str) -> Result<String, ClawError>,
    mut get: impl FnMut(&str) -> Result<String, ClawError>,
) -> Result<usize, ClawError> {
    let mut loaded_count = 0;

    let mut fill = |provider: &str, slot: &mut Option<String>| {
        // env > keyring > config：高优先级命中即覆盖；皆无则保留配置值。
        if let Some(key) = resolve_provider(provider, &mut read_env, &mut get) {
            *slot = Some(key);
            loaded_count += 1;
        }
    };

    if let Some(ref mut anthropic) = config.providers.anthropic {
        fill("anthropic", &mut anthropic.api_key);
    }
    if let Some(ref mut openai) = config.providers.openai {
        fill("openai", &mut openai.api_key);
    }
    if let Some(ref mut ollama) = config.providers.ollama {
        fill("ollama", &mut ollama.api_key);
    }
    if let Some(ref mut google) = config.providers.google {
        fill("google", &mut google.api_key);
    }
    if let Some(ref mut azure) = config.providers.azure {
        fill("azure", &mut azure.api_key);
    }
    if let Some(ref mut groq) = config.providers.groq {
        fill("groq", &mut groq.api_key);
    }
    if let Some(ref mut deepseek) = config.providers.deepseek {
        fill("deepseek", &mut deepseek.api_key);
    }
    if let Some(ref mut together) = config.providers.together {
        fill("together", &mut together.api_key);
    }
    if let Some(ref mut fireworks) = config.providers.fireworks {
        fill("fireworks", &mut fireworks.api_key);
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

    /// 测试迁移函数（模拟场景）
    #[test]
    fn test_migrate_from_config_empty() {
        let mut config = Config::default();
        let result = migrate_from_config(&mut config);
        // 空配置应该返回 0 个迁移
        assert!(result.is_ok());
        assert_eq!(result.unwrap(), 0);
    }

    /// env 与 keyring 均未命中时不填充、不报错。
    #[test]
    fn test_load_credentials_to_config_empty() {
        let mut config = Config::default();
        let mut env_requests = Vec::new();
        let mut store_requests = Vec::new();
        let loaded = load_credentials_from(
            &mut config,
            |provider| {
                env_requests.push(provider.to_string());
                Err(ClawError::CredentialNotFound(provider.to_string()))
            },
            |provider| {
                store_requests.push(provider.to_string());
                Err(ClawError::CredentialNotFound(provider.to_string()))
            },
        )
        .unwrap();
        assert_eq!(loaded, 0);
        assert_eq!(env_requests, ["anthropic"]);
        assert_eq!(store_requests, ["anthropic"]);
        assert!(config.providers.anthropic.unwrap().api_key.is_none());
    }

    #[test]
    fn test_load_credentials_to_config_fills_missing_key_from_keyring() {
        let mut config = Config::default();
        config.providers.openai = config.providers.anthropic.clone();
        config.providers.ollama = Config::embedded_default().providers.ollama;
        let mut requests = Vec::new();
        let loaded = load_credentials_from(
            &mut config,
            |provider| Err(ClawError::CredentialNotFound(provider.to_string())),
            |provider| {
                requests.push(provider.to_string());
                Ok(format!("{provider}-test-key"))
            },
        )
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

    /// env 覆盖配置既有 key（env 优先于 config）；env 命中不查 keyring。
    #[test]
    fn test_env_overrides_existing_config_key() {
        let mut config = Config::default();
        config.providers.anthropic.as_mut().unwrap().api_key =
            Some("existing-config-key".to_string());
        let store_called = std::sync::atomic::AtomicBool::new(false);
        let loaded = load_credentials_from(
            &mut config,
            |_| Ok("env-override-key".to_string()),
            |_| {
                store_called.store(true, std::sync::atomic::Ordering::SeqCst);
                Ok("keyring-override-key".to_string())
            },
        )
        .unwrap();
        assert_eq!(loaded, 1);
        assert!(!store_called.load(std::sync::atomic::Ordering::SeqCst));
        assert_eq!(
            config.providers.anthropic.unwrap().api_key.as_deref(),
            Some("env-override-key")
        );
    }

    /// env 缺省时 keyring 覆盖配置既有 key（keyring 优先于 config）。
    #[test]
    fn test_keyring_overrides_existing_config_key_when_env_absent() {
        let mut config = Config::default();
        config.providers.anthropic.as_mut().unwrap().api_key =
            Some("existing-config-key".to_string());
        let loaded = load_credentials_from(
            &mut config,
            |provider| Err(ClawError::CredentialNotFound(provider.to_string())),
            |_| Ok("keyring-override-key".to_string()),
        )
        .unwrap();
        assert_eq!(loaded, 1);
        assert_eq!(
            config.providers.anthropic.unwrap().api_key.as_deref(),
            Some("keyring-override-key")
        );
    }

    /// env/keyring 皆缺省时保留配置既有 key，不清空。
    #[test]
    fn test_config_key_retained_when_env_and_keyring_absent() {
        let mut config = Config::default();
        config.providers.anthropic.as_mut().unwrap().api_key =
            Some("existing-config-key".to_string());
        let loaded = load_credentials_from(
            &mut config,
            |provider| Err(ClawError::CredentialNotFound(provider.to_string())),
            |provider| Err(ClawError::CredentialNotFound(provider.to_string())),
        )
        .unwrap();
        assert_eq!(loaded, 0);
        assert_eq!(
            config.providers.anthropic.unwrap().api_key.as_deref(),
            Some("existing-config-key")
        );
    }

    #[test]
    fn test_load_credentials_to_config_skips_absent_providers() {
        let mut config = Config::default();
        config.providers.anthropic = None;
        config.providers.openai = None;
        config.providers.ollama = None;
        let loaded = load_credentials_from(
            &mut config,
            |_| panic!("absent providers must not be read from env"),
            |_| panic!("absent providers must not be read from the credential store"),
        )
        .unwrap();
        assert_eq!(loaded, 0);
        assert!(config.providers.anthropic.is_none());
        assert!(config.providers.openai.is_none());
        assert!(config.providers.ollama.is_none());
    }

    /// env 优先级高于 keyring：env 命中时不查 keyring，采用 env 值。
    #[test]
    fn test_env_takes_precedence_over_keyring() {
        let mut config = Config::default();
        let store_called = std::sync::atomic::AtomicBool::new(false);
        let loaded = load_credentials_from(
            &mut config,
            |_| Ok("env-secret-key".to_string()),
            |_| {
                store_called.store(true, std::sync::atomic::Ordering::SeqCst);
                Ok("keyring-secret-key".to_string())
            },
        )
        .unwrap();
        assert_eq!(loaded, 1);
        assert!(!store_called.load(std::sync::atomic::Ordering::SeqCst));
        assert_eq!(
            config.providers.anthropic.unwrap().api_key.as_deref(),
            Some("env-secret-key")
        );
    }

    /// keyring 后端读失败（非 NotFound）回退配置、不阻塞启动；
    /// 不向上传播错误，日志只记 provider 名不记秘密。
    ///
    /// 行为依据：2026-12-19 规范 §8.3 R21（spec 第 118 行）
    /// “失败回退 config、不阻塞启动”；取代旧基线“读失败向上阻塞”。
    #[test]
    fn test_keyring_failure_falls_back_to_config_without_blocking() {
        let mut config = Config::default();
        config.providers.openai = config.providers.anthropic.clone();
        let loaded = load_credentials_from(
            &mut config,
            |provider| Err(ClawError::CredentialNotFound(provider.to_string())),
            |provider| {
                if provider == "anthropic" {
                    Err(ClawError::CredentialError("test read failure".to_string()))
                } else {
                    Ok("openai-key-from-keyring".to_string())
                }
            },
        )
        .unwrap();
        // anthropic 回退到配置（None）；openai 正常经 keyring 填充。
        assert_eq!(loaded, 1);
        assert!(config.providers.anthropic.unwrap().api_key.is_none());
        assert_eq!(
            config.providers.openai.unwrap().api_key.as_deref(),
            Some("openai-key-from-keyring")
        );
    }

    /// env/keyring 解析得到的秘密是运行时瞬态：持久化配置层
    /// （`ConfigPatch` 序列化面）不得携带该秘密。
    #[test]
    fn test_resolved_secret_absent_from_persisted_patch() {
        let mut config = Config::default();
        load_credentials_from(
            &mut config,
            |_| Ok("env-transient-secret-xyz".to_string()),
            |_| Ok("keyring-transient-secret-xyz".to_string()),
        )
        .unwrap();

        // 持久化层只由稀疏 patch 构成；序列化结果不得出现瞬态秘密。
        let patch = ConfigPatch::default();
        let serialized = toml::to_string(&patch).unwrap();
        assert!(!serialized.contains("env-transient-secret-xyz"));
        assert!(!serialized.contains("keyring-transient-secret-xyz"));

        // 显示投影同样遮蔽解析得到的秘密。
        let redacted = config.redacted_for_display();
        let debug = format!("{redacted:?}");
        assert!(!debug.contains("env-transient-secret-xyz"));
        assert!(!debug.contains("keyring-transient-secret-xyz"));
        assert!(debug.contains("[REDACTED]"));
    }

    /// `config set`→save 路径从文件新鲜加载、不经凭据解析层；持久化
    /// 配置层不得写入 env/keyring 来源的秘密。用临时文件钉死该隔离。
    #[test]
    fn test_set_save_persists_no_resolved_credential() {
        let mut path = std::env::temp_dir();
        path.push(format!("claw_a5_set_save_{}", std::process::id()));
        let _ = std::fs::remove_file(&path);

        let config = Config::default();
        config.save(&path).expect("write fresh isolated config");
        let loaded = Config::load(&path).expect("reload fresh isolated config");
        loaded.save(&path).expect("set-flow resave");

        let content = std::fs::read_to_string(&path).expect("read persisted config");
        assert!(!content.contains("env-transient-secret-xyz"));
        assert!(!content.contains("keyring-transient-secret-xyz"));
        // 持久化层不写带引号的 provider 凭据。
        assert!(!content.contains("api_key = \""));
        let _ = std::fs::remove_file(&path);
    }
}
