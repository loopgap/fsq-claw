//! SOP (Standard Operating Procedure) 引擎
//!
//! 支持 Cron/Webhook/Event 三种触发方式的自动化流程执行。
//!
//! ## TOML 格式示例
//! ```toml
//! [sop.daily_report]
//! trigger = { type = "cron", schedule = "0 9 * * *" }
//! steps = [
//!     { action = "memory_search", args = { query = "yesterday" } },
//!     { action = "generate_report", args = {} },
//! ]
//! ```

use chrono::{Datelike, Timelike};
use claw_api::{ClawError, Result};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::path::Path;
use tracing::{debug, info};

/// SOP 触发器类型
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type")]
pub enum SopTrigger {
    /// 定时触发，基于 cron 表达式
    #[serde(rename = "cron")]
    Cron { schedule: String },
    /// Webhook 触发，通过 HTTP 请求
    #[serde(rename = "webhook")]
    Webhook { path: String },
    /// 事件触发，基于系统事件
    #[serde(rename = "event")]
    Event { event_type: String },
}

/// SOP 执行步骤
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SopStep {
    /// 步骤执行的动作名称
    pub action: String,
    /// 动作参数
    #[serde(default)]
    pub args: HashMap<String, serde_json::Value>,
}

/// SOP 定义
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SopDefinition {
    /// 触发器配置
    pub trigger: SopTrigger,
    /// 执行步骤列表
    pub steps: Vec<SopStep>,
}

/// SOP 步骤执行记录
#[derive(Debug, Clone)]
pub struct StepRecord {
    /// 步骤序号（从 0 开始）
    pub index: usize,
    /// 动作名称
    pub action: String,
    /// 执行是否成功
    pub success: bool,
    /// 执行结果消息
    pub message: String,
}

/// SOP 执行结果
#[derive(Debug, Clone)]
pub struct SopResult {
    /// SOP 名称
    pub name: String,
    /// 是否全部成功
    pub success: bool,
    /// 各步骤执行记录
    pub steps: Vec<StepRecord>,
}

/// SOP 执行历史条目
#[derive(Debug, Clone)]
pub struct SopHistoryEntry {
    /// SOP 名称
    pub sop_name: String,
    /// 触发器类型
    pub trigger_type: String,
    /// 执行结果
    pub result: SopResult,
    /// 触发时间
    pub triggered_at: chrono::DateTime<chrono::Utc>,
}

/// Webhook 注册信息
#[derive(Debug, Clone)]
pub struct WebhookRegistration {
    /// SOP 名称
    pub sop_name: String,
    /// Webhook 路径
    pub path: String,
}

/// SOP 步骤执行器回调函数类型
///
/// Returns `Ok(message)` on success, `Err(ClawError)` on failure.
pub type StepExecutor =
    Box<dyn Fn(&str, &HashMap<String, serde_json::Value>) -> Result<String> + Send + Sync>;

/// 默认最大历史记录数
const DEFAULT_MAX_HISTORY: usize = 1000;

/// SOP 引擎
pub struct SopEngine {
    /// 已加载的 SOP 定义
    definitions: HashMap<String, SopDefinition>,
    /// 活跃的触发器状态
    active_triggers: HashMap<String, SopTrigger>,
    /// 执行历史（VecDeque 用于 O(1) 前端淘汰）
    history: VecDeque<SopHistoryEntry>,
    /// 步骤执行器
    executor: Option<StepExecutor>,
    /// 各 SOP 最后触发时间（用于 Cron 防重复触发）
    last_triggered: HashMap<String, chrono::DateTime<chrono::Utc>>,
    /// 最大历史记录数
    max_history: usize,
}

/// 检查 cron 字段是否匹配给定值
/// 支持: `*`（任意）、`N`（精确匹配）、`*/N`（步进）
fn cron_field_matches(field: &str, value: u32) -> bool {
    if field == "*" {
        return true;
    }
    if let Some(step_str) = field.strip_prefix("*/") {
        if let Ok(step) = step_str.parse::<u32>() {
            return step > 0 && value.is_multiple_of(step);
        }
        return false;
    }
    if let Ok(n) = field.parse::<u32>() {
        return n == value;
    }
    false
}

/// 检查 cron 表达式是否匹配当前 UTC 时间
/// 格式: 分 时 日 月 星期（标准 5 段 cron）
fn cron_matches_now(schedule: &str) -> bool {
    let now = chrono::Utc::now();
    let fields: Vec<&str> = schedule.split_whitespace().collect();
    if fields.len() != 5 {
        return false;
    }

    // [minute, hour, day_of_month, month, weekday]
    // chrono weekday: Mon=0..Sun=6, cron weekday: Sun=0..Sat=6
    let cron_weekday = now.weekday().num_days_from_sunday();
    let values: [u32; 5] = [
        now.minute(),
        now.hour(),
        now.day(),
        now.month(),
        cron_weekday,
    ];

    fields
        .iter()
        .zip(values.iter())
        .all(|(field, &val)| cron_field_matches(field, val))
}

impl SopEngine {
    /// 创建新的 SOP 引擎
    #[must_use]
    pub fn new() -> Self {
        Self {
            definitions: HashMap::new(),
            active_triggers: HashMap::new(),
            history: VecDeque::new(),
            executor: None,
            last_triggered: HashMap::new(),
            max_history: DEFAULT_MAX_HISTORY,
        }
    }

    /// 设置步骤执行器
    #[must_use]
    pub fn with_executor(mut self, executor: StepExecutor) -> Self {
        self.executor = Some(executor);
        self
    }

    /// 从 TOML 字符串加载 SOP 定义
    ///
    /// # Errors
    ///
    /// Returns an error if the TOML parsing or SOP definition extraction fails.
    pub fn load(&mut self, toml_str: &str) -> Result<()> {
        let parsed: toml::Value = toml::from_str(toml_str)
            .map_err(|e| ClawError::Config(format!("解析 TOML 失败: {e}")))?;

        let sop_table = parsed
            .get("sop")
            .and_then(|v| v.as_table())
            .ok_or_else(|| ClawError::Config("TOML 缺少 [sop] 段".to_string()))?;

        for (name, value) in sop_table {
            // Convert toml::Value → serde_json::Value, then deserialize SopDefinition
            let json_val: serde_json::Value = value
                .clone()
                .try_into()
                .map_err(|e| ClawError::Config(format!("TOML→JSON 转换失败: {e}")))?;
            let def: SopDefinition = serde_json::from_value(json_val)
                .map_err(|e| ClawError::Config(format!("解析 SOP '{name}' 失败: {e}")))?;

            info!(sop = %name, trigger = ?def.trigger, steps = def.steps.len(), "加载 SOP");
            self.active_triggers
                .insert(name.clone(), def.trigger.clone());
            self.definitions.insert(name.clone(), def);
        }

        Ok(())
    }

    /// 从文件加载 SOP 定义
    ///
    /// # Errors
    ///
    /// Returns an error if the file cannot be read or parsing fails.
    pub fn load_from_file(&mut self, path: &Path) -> Result<()> {
        let content = std::fs::read_to_string(path)
            .map_err(|e| ClawError::Io(format!("读取 SOP 文件失败: {}: {e}", path.display())))?;
        self.load(&content)
    }

    /// 获取指定名称的 SOP 定义
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&SopDefinition> {
        self.definitions.get(name)
    }

    /// 获取所有已加载的 SOP 名称
    pub fn list(&self) -> Vec<&str> {
        self.definitions.keys().map(String::as_str).collect()
    }

    /// 执行指定的 SOP
    ///
    /// # Errors
    ///
    /// Returns an error if the SOP is not found or a step execution fails.
    pub fn execute(&mut self, name: &str) -> Result<SopResult> {
        let def = self
            .definitions
            .get(name)
            .ok_or_else(|| ClawError::Execution(format!("SOP '{name}' 未找到")))?;

        info!(sop = %name, steps = def.steps.len(), "执行 SOP");

        let mut steps = Vec::new();
        let mut all_success = true;

        for (i, step) in def.steps.iter().enumerate() {
            debug!(sop = %name, step = i, action = %step.action, "执行步骤");

            let result = if let Some(ref executor) = self.executor {
                executor(&step.action, &step.args)
            } else {
                Ok(format!("action={}, args={:?}", step.action, step.args))
            };

            let (success, message) = match result {
                Ok(msg) => (true, msg),
                Err(e) => {
                    all_success = false;
                    (false, e.to_string())
                }
            };

            steps.push(StepRecord {
                index: i,
                action: step.action.clone(),
                success,
                message,
            });
        }

        let result = SopResult {
            name: name.to_string(),
            success: all_success,
            steps,
        };

        info!(sop = %name, success = all_success, "SOP 执行完成");
        Ok(result)
    }

    /// 处理 Webhook 请求
    ///
    /// # Errors
    ///
    /// Returns an error if the matched SOP execution fails.
    pub fn handle_webhook(&mut self, path: &str) -> Result<Option<SopResult>> {
        let target = self
            .definitions
            .iter()
            .find(|(_, def)| matches!(&def.trigger, SopTrigger::Webhook { path: p } if p == path))
            .map(|(name, _)| name.clone());

        match target {
            Some(name) => {
                let result = self.execute(&name)?;
                self.record_history(&name, "webhook", &result);
                Ok(Some(result))
            }
            None => Ok(None),
        }
    }

    /// 处理事件触发
    ///
    /// # Errors
    ///
    /// Returns an error if any matched SOP execution fails.
    pub fn handle_event(&mut self, event_type: &str) -> Result<Vec<SopResult>> {
        let targets: Vec<String> = self.definitions.iter()
            .filter(|(_, def)| {
                matches!(&def.trigger, SopTrigger::Event { event_type: et } if et == event_type)
            })
            .map(|(name, _)| name.clone())
            .collect();

        let mut results = Vec::new();
        for name in targets {
            let result = self.execute(&name)?;
            self.record_history(&name, "event", &result);
            results.push(result);
        }

        Ok(results)
    }

    /// 检查 Cron 触发器并执行到期的 SOP
    ///
    /// # Errors
    ///
    /// Returns an error if any SOP execution fails.
    pub fn trigger(&mut self) -> Result<Vec<SopResult>> {
        let mut results = Vec::new();

        let triggers: Vec<(String, SopTrigger)> = self
            .active_triggers
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();

        let now = chrono::Utc::now();

        for (name, trigger) in triggers {
            let should_execute = match &trigger {
                SopTrigger::Cron { schedule } => {
                    // 检查 cron 表达式是否匹配当前时间
                    // 且上次触发距今已超过 60 秒（防重复）
                    let dominated = cron_matches_now(schedule)
                        && self
                            .last_triggered
                            .get(&name)
                            .is_none_or(|last| now.signed_duration_since(*last).num_seconds() > 60);
                    if dominated {
                        self.last_triggered.insert(name.clone(), now);
                    }
                    dominated
                }
                SopTrigger::Webhook { .. } | SopTrigger::Event { .. } => false,
            };

            if should_execute {
                let result = self.execute(&name)?;
                self.record_history(&name, "cron", &result);
                results.push(result);
            }
        }

        Ok(results)
    }

    /// 获取执行历史
    #[must_use]
    pub fn history(&self) -> &VecDeque<SopHistoryEntry> {
        &self.history
    }

    /// 获取 Webhook 注册信息
    #[must_use]
    pub fn webhooks(&self) -> Vec<WebhookRegistration> {
        self.definitions
            .iter()
            .filter_map(|(name, def)| {
                if let SopTrigger::Webhook { path } = &def.trigger {
                    Some(WebhookRegistration {
                        sop_name: name.clone(),
                        path: path.clone(),
                    })
                } else {
                    None
                }
            })
            .collect()
    }

    /// 获取事件监听列表
    #[must_use]
    pub fn events(&self) -> Vec<(String, String)> {
        self.definitions
            .iter()
            .filter_map(|(name, def)| {
                if let SopTrigger::Event { event_type } = &def.trigger {
                    Some((name.clone(), event_type.clone()))
                } else {
                    None
                }
            })
            .collect()
    }

    /// 记录执行历史（自动淘汰最旧记录，O(1) 前端弹出）
    fn record_history(&mut self, name: &str, trigger_type: &str, result: &SopResult) {
        self.history.push_back(SopHistoryEntry {
            sop_name: name.to_string(),
            trigger_type: trigger_type.to_string(),
            result: result.clone(),
            triggered_at: chrono::Utc::now(),
        });
        // 淘汰最旧的历史记录，防止内存无限增长
        while self.history.len() > self.max_history {
            self.history.pop_front();
        }
    }
}

impl Default for SopEngine {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIMPLE_TOML: &str = r#"
[sop.daily_report]
trigger = { type = "cron", schedule = "0 9 * * *" }
steps = [
    { action = "memory_search", args = { query = "yesterday" } },
    { action = "generate_report", args = {} },
]
"#;

    const MULTI_SOP_TOML: &str = r#"
[sop.daily_report]
trigger = { type = "cron", schedule = "0 9 * * *" }
steps = [
    { action = "memory_search", args = { query = "yesterday" } },
    { action = "generate_report", args = {} },
]

[sop.notify_deploy]
trigger = { type = "webhook", path = "/hooks/deploy" }
steps = [
    { action = "send_notification", args = { channel = "ops", message = "deploy done" } },
]

[sop.on_error]
trigger = { type = "event", event_type = "error" }
steps = [
    { action = "log_error", args = {} },
    { action = "notify_admin", args = { severity = "high" } },
]
"#;

    #[test]
    fn test_load_simple_sop() {
        let mut engine = SopEngine::new();
        engine.load(SIMPLE_TOML).unwrap();

        assert_eq!(engine.list().len(), 1);
        let sop = engine.get("daily_report").unwrap();
        assert_eq!(sop.steps.len(), 2);
        assert_eq!(sop.steps[0].action, "memory_search");
        assert_eq!(sop.steps[1].action, "generate_report");
    }

    #[test]
    fn test_load_multi_sop() {
        let mut engine = SopEngine::new();
        engine.load(MULTI_SOP_TOML).unwrap();

        assert_eq!(engine.list().len(), 3);
        assert!(engine.get("daily_report").is_some());
        assert!(engine.get("notify_deploy").is_some());
        assert!(engine.get("on_error").is_some());
    }

    #[test]
    fn test_trigger_types() {
        let mut engine = SopEngine::new();
        engine.load(MULTI_SOP_TOML).unwrap();

        let daily = engine.get("daily_report").unwrap();
        assert_eq!(
            daily.trigger,
            SopTrigger::Cron {
                schedule: "0 9 * * *".to_string()
            }
        );

        let deploy = engine.get("notify_deploy").unwrap();
        assert_eq!(
            deploy.trigger,
            SopTrigger::Webhook {
                path: "/hooks/deploy".to_string()
            }
        );

        let on_error = engine.get("on_error").unwrap();
        assert_eq!(
            on_error.trigger,
            SopTrigger::Event {
                event_type: "error".to_string()
            }
        );
    }

    #[test]
    fn test_step_args() {
        let mut engine = SopEngine::new();
        engine.load(MULTI_SOP_TOML).unwrap();

        let sop = engine.get("daily_report").unwrap();
        assert_eq!(
            sop.steps[0].args.get("query").unwrap(),
            &serde_json::Value::String("yesterday".to_string())
        );

        let deploy = engine.get("notify_deploy").unwrap();
        assert_eq!(
            deploy.steps[0].args.get("channel").unwrap(),
            &serde_json::Value::String("ops".to_string())
        );
    }

    #[test]
    fn test_execute_sop() {
        let mut engine = SopEngine::new();
        engine.load(SIMPLE_TOML).unwrap();

        let result = engine.execute("daily_report").unwrap();
        assert!(result.success);
        assert_eq!(result.steps.len(), 2);
        assert_eq!(result.steps[0].action, "memory_search");
        assert_eq!(result.steps[1].action, "generate_report");
        assert!(result.steps[0].success);
        assert!(result.steps[1].success);
    }

    #[test]
    fn test_execute_not_found() {
        let mut engine = SopEngine::new();
        engine.load(SIMPLE_TOML).unwrap();

        let err = engine.execute("nonexistent");
        assert!(err.is_err());
        assert!(err.unwrap_err().to_string().contains("未找到"));
    }

    #[test]
    fn test_execute_with_custom_executor() {
        let executor: StepExecutor =
            Box::new(|action, args| Ok(format!("executed: {} with {:?}", action, args)));

        let mut engine = SopEngine::new().with_executor(executor);
        engine.load(SIMPLE_TOML).unwrap();

        let result = engine.execute("daily_report").unwrap();
        assert!(result.success);
        assert!(
            result.steps[0]
                .message
                .starts_with("executed: memory_search")
        );
    }

    #[test]
    fn test_webhook_trigger() {
        let mut engine = SopEngine::new();
        engine.load(MULTI_SOP_TOML).unwrap();

        let result = engine.handle_webhook("/hooks/deploy").unwrap();
        assert!(result.is_some());
        let result = result.unwrap();
        assert_eq!(result.name, "notify_deploy");
        assert!(result.success);

        // 非注册路径应返回 None
        let result = engine.handle_webhook("/unknown").unwrap();
        assert!(result.is_none());
    }

    #[test]
    fn test_event_trigger() {
        let mut engine = SopEngine::new();
        engine.load(MULTI_SOP_TOML).unwrap();

        let results = engine.handle_event("error").unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].name, "on_error");
        assert!(results[0].success);

        // 非注册事件应返回空
        let results = engine.handle_event("unknown").unwrap();
        assert!(results.is_empty());
    }

    #[test]
    fn test_trigger_check() {
        let mut engine = SopEngine::new();
        engine.load(MULTI_SOP_TOML).unwrap();

        // Cron 触发器骨架实现不自动执行
        let results = engine.trigger().unwrap();
        assert!(results.is_empty());
    }

    #[test]
    fn test_history_recorded() {
        let mut engine = SopEngine::new();
        engine.load(MULTI_SOP_TOML).unwrap();

        engine.handle_webhook("/hooks/deploy").unwrap();
        engine.handle_event("error").unwrap();

        assert_eq!(engine.history().len(), 2);
        assert_eq!(engine.history()[0].sop_name, "notify_deploy");
        assert_eq!(engine.history()[0].trigger_type, "webhook");
        assert_eq!(engine.history()[1].sop_name, "on_error");
        assert_eq!(engine.history()[1].trigger_type, "event");
    }

    #[test]
    fn test_webhooks_list() {
        let mut engine = SopEngine::new();
        engine.load(MULTI_SOP_TOML).unwrap();

        let webhooks = engine.webhooks();
        assert_eq!(webhooks.len(), 1);
        assert_eq!(webhooks[0].sop_name, "notify_deploy");
        assert_eq!(webhooks[0].path, "/hooks/deploy");
    }

    #[test]
    fn test_events_list() {
        let mut engine = SopEngine::new();
        engine.load(MULTI_SOP_TOML).unwrap();

        let events = engine.events();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].0, "on_error");
        assert_eq!(events[0].1, "error");
    }

    #[test]
    fn test_load_from_file() {
        let dir = std::env::temp_dir().join("sop_test");
        let _ = std::fs::create_dir_all(&dir);
        let file_path = dir.join("test_sop.toml");
        std::fs::write(&file_path, SIMPLE_TOML).unwrap();

        let mut engine = SopEngine::new();
        engine.load_from_file(&file_path).unwrap();
        assert_eq!(engine.list().len(), 1);

        // 清理
        let _ = std::fs::remove_file(&file_path);
        let _ = std::fs::remove_dir(&dir);
    }

    #[test]
    fn test_load_invalid_toml() {
        let mut engine = SopEngine::new();
        let result = engine.load("not valid toml {{{");
        assert!(result.is_err());
    }

    #[test]
    fn test_load_missing_sop_section() {
        let mut engine = SopEngine::new();
        let result = engine.load("[other]\nkey = \"value\"");
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("[sop]"));
    }

    #[test]
    fn test_load_file_not_found() {
        let mut engine = SopEngine::new();
        let result = engine.load_from_file(Path::new("/nonexistent/path.toml"));
        assert!(result.is_err());
    }

    #[test]
    fn test_sop_result_clone() {
        let mut engine = SopEngine::new();
        engine.load(SIMPLE_TOML).unwrap();

        let result = engine.execute("daily_report").unwrap();
        let cloned = result.clone();
        assert_eq!(result.name, cloned.name);
        assert_eq!(result.success, cloned.success);
        assert_eq!(result.steps.len(), cloned.steps.len());
    }

    #[test]
    fn test_trigger_clone() {
        let trigger = SopTrigger::Cron {
            schedule: "0 9 * * *".to_string(),
        };
        let cloned = trigger.clone();
        assert_eq!(trigger, cloned);
    }

    #[test]
    fn test_default_engine() {
        let engine = SopEngine::default();
        assert!(engine.list().is_empty());
        assert!(engine.history().is_empty());
    }

    #[test]
    fn test_serialize_trigger_roundtrip() {
        let triggers = vec![
            SopTrigger::Cron {
                schedule: "0 9 * * *".to_string(),
            },
            SopTrigger::Webhook {
                path: "/hooks/test".to_string(),
            },
            SopTrigger::Event {
                event_type: "deploy".to_string(),
            },
        ];

        for trigger in triggers {
            let json = serde_json::to_string(&trigger).unwrap();
            let deserialized: SopTrigger = serde_json::from_str(&json).unwrap();
            assert_eq!(trigger, deserialized);
        }
    }

    #[test]
    fn test_empty_steps() {
        let toml_str = r#"
[sop.noop]
trigger = { type = "cron", schedule = "0 0 1 1 *" }
steps = []
"#;

        let mut engine = SopEngine::new();
        engine.load(toml_str).unwrap();

        let sop = engine.get("noop").unwrap();
        assert!(sop.steps.is_empty());

        let result = engine.execute("noop").unwrap();
        assert!(result.success);
        assert!(result.steps.is_empty());
    }

    #[test]
    fn test_sop_step_failure() {
        let executor: StepExecutor = Box::new(|action, _| match action {
            "will_fail" => Err(ClawError::Execution("something went wrong".to_string())),
            "will_fail_too" => Err(ClawError::Execution("bad input".to_string())),
            _ => Ok("ok".to_string()),
        });

        let toml_str = r#"
[sop.test_fail]
trigger = { type = "webhook", path = "/test" }
steps = [
    { action = "will_fail", args = {} },
    { action = "ok_action", args = {} },
]
"#;

        let mut engine = SopEngine::new().with_executor(executor);
        engine.load(toml_str).unwrap();

        let result = engine.execute("test_fail").unwrap();
        // 第一步失败，第二步成功
        assert!(!result.steps[0].success);
        assert!(result.steps[1].success);
        // 整体结果应为失败
        assert!(!result.success);
    }

    #[test]
    fn test_sop_step_fail_prefix() {
        let executor: StepExecutor =
            Box::new(|_, _| Err(ClawError::Timeout("timeout".to_string())));

        let toml_str = r#"
[sop.test]
trigger = { type = "webhook", path = "/test" }
steps = [
    { action = "action", args = {} },
]
"#;

        let mut engine = SopEngine::new().with_executor(executor);
        engine.load(toml_str).unwrap();

        let result = engine.execute("test").unwrap();
        assert!(!result.steps[0].success);
        assert!(!result.success);
    }

    #[test]
    fn test_cron_field_matcher() {
        assert!(cron_field_matches("*", 0));
        assert!(cron_field_matches("*", 59));
        assert!(cron_field_matches("30", 30));
        assert!(!cron_field_matches("30", 31));
        assert!(cron_field_matches("*/5", 0));
        assert!(cron_field_matches("*/5", 15));
        assert!(!cron_field_matches("*/5", 7));
        assert!(!cron_field_matches("invalid", 0));
    }
}
