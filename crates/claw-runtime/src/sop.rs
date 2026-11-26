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
#[serde(tag = "type", deny_unknown_fields)]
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
#[serde(deny_unknown_fields)]
pub struct SopStep {
    /// 步骤执行的动作名称
    pub action: String,
    /// 动作参数
    #[serde(default)]
    pub args: HashMap<String, serde_json::Value>,
}

/// SOP 定义
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct SopDefinition {
    /// 触发器配置
    pub trigger: SopTrigger,
    /// 执行步骤列表
    pub steps: Vec<SopStep>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SopFile {
    sop: std::collections::BTreeMap<String, SopDefinition>,
}

/// Compile legacy fixed-step TOML into the existing skill contract at assembly.
pub(crate) fn load_sop_templates(path: &Path) -> claw_tools::SkillLoadReport {
    let result = (|| -> Result<Vec<claw_api::SkillTemplate>> {
        use sha2::{Digest, Sha256};
        let content = claw_tools::read_skill_source(path)
            .map_err(|error| ClawError::Config(error.to_string()))?;
        let file: SopFile = toml::from_str(&content)
            .map_err(|error| ClawError::Config(format!("invalid SOP source: {error}")))?;
        if file.sop.is_empty() {
            return Err(ClawError::Config("SOP source has no fixed skills".into()));
        }
        let source_fingerprint = format!("{:x}", Sha256::digest(content.as_bytes()));
        let mut templates = Vec::new();
        for (name, definition) in file.sop {
            let steps: Vec<_> = definition
                .steps
                .into_iter()
                .map(|step| claw_api::SkillExecutableStep {
                    action: step.action,
                    args: step
                        .args
                        .into_iter()
                        .map(|(name, value)| (name, claw_api::SkillArgument::Literal { value }))
                        .collect(),
                })
                .collect();
            let allowed_tools = steps
                .iter()
                .map(|step| step.action.clone())
                .collect::<std::collections::BTreeSet<_>>()
                .into_iter()
                .collect();
            let template = claw_api::SkillTemplate {
                id: name.clone(),
                description: format!("Fixed steps for {name}"),
                prompt: format!("Run the registered fixed steps for {name}."),
                input_schema: serde_json::json!({"type":"object","properties":{},"additionalProperties":false}),
                allowed_tools,
                required_capabilities: Vec::new(),
                require_confirmation: false,
                contract: None,
                execution: Some(claw_api::SkillExecution {
                    steps,
                    predicate: claw_api::SkillPredicate::StepsFinished,
                }),
                source: path.into(),
                fingerprint: source_fingerprint.clone(),
            };
            claw_tools::validate_skill_template(&template)
                .map_err(|error| ClawError::Config(error.to_string()))?;
            templates.push(template);
        }
        Ok(templates)
    })();
    match result {
        Ok(templates) => claw_tools::SkillLoadReport {
            templates,
            diagnostics: Vec::new(),
        },
        Err(error) => claw_tools::SkillLoadReport {
            templates: Vec::new(),
            diagnostics: vec![claw_tools::SkillDiagnostic {
                source: path.into(),
                message: error.to_string(),
            }],
        },
    }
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

/// 单个序列步骤的执行结果，由装配方（services）从执行内核映射得到
///
/// `FailedBeforeEffect` 表示可以证明没有任何外部副作用发生（策略拒绝、工具
/// 未注册、只读步骤失败）；`FailedAfterEffect` 表示外部副作用可能已经施加
/// 而完成状态未知，对应不确定终态，禁止自动重试。
#[derive(Debug, Clone)]
pub enum SopStepOutcome {
    /// 步骤完成
    Done {
        /// 步骤结果消息
        message: String,
    },
    /// 步骤失败，且未发生任何外部副作用
    FailedBeforeEffect {
        /// 失败原因
        message: String,
    },
    /// 步骤失败，且外部副作用可能已经施加（完成状态未知）
    FailedAfterEffect {
        /// 失败原因
        message: String,
    },
}

/// 技能序列终态
///
/// 官方 robotd 的技能请求是每 tick 一次性触发的有序掩码，优先级由技能列表
/// 顺序决定（microduck 仓库 robotd/src/intents.rs:75-96 与
/// robotd-params/src/registry.rs:170）。本枚举把"按顺序一次性执行"的结果
/// 收敛为三种终态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SopSequenceState {
    /// 所有步骤完成
    Succeeded,
    /// 某步在施加任何外部副作用之前失败，剩余步骤未执行
    Failed,
    /// 某步失败时外部副作用可能已经施加，剩余步骤未执行
    Uncertain,
}

/// 技能序列执行结果
#[derive(Debug, Clone)]
pub struct SopSequenceOutcome {
    /// SOP 名称
    pub name: String,
    /// 序列终态
    pub state: SopSequenceState,
    /// 实际尝试过的步骤记录（失败即停，失败步骤之后的步骤不出现在这里）
    pub steps: Vec<StepRecord>,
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
        let parsed: SopFile = toml::from_str(toml_str).map_err(|e| {
            ClawError::Config(format!("解析 SOP TOML 失败（需要 [sop] 定义）: {e}"))
        })?;

        for (name, def) in parsed.sop {
            info!(sop = %name, trigger = ?def.trigger, steps = def.steps.len(), "加载 SOP");
            self.active_triggers
                .insert(name.clone(), def.trigger.clone());
            self.definitions.insert(name, def);
        }

        Ok(())
    }

    /// 从文件加载 SOP 定义
    ///
    /// # Errors
    ///
    /// Returns an error if the file cannot be read or parsing fails.
    pub fn load_from_file(&mut self, path: &Path) -> Result<()> {
        let content = claw_tools::read_skill_source(path)
            .map_err(|error| ClawError::Config(error.to_string()))?;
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
        let executor = self.executor.as_ref().ok_or_else(|| {
            ClawError::Execution(
                "SOP executor unavailable; use the runtime skill execution path".into(),
            )
        })?;

        info!(sop = %name, steps = def.steps.len(), "执行 SOP");

        let mut steps = Vec::new();
        let mut all_success = true;

        for (i, step) in def.steps.iter().enumerate() {
            debug!(sop = %name, step = i, action = %step.action, "执行步骤");

            let result = executor(&step.action, &step.args);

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

    /// 按顺序执行一个技能序列（一次性、失败即停）
    ///
    /// 与 [`Self::execute`] 的"记录失败并继续"不同，技能序列对应真实设备
    /// 动作：每一步交给 `run_step`（由装配方接到执行内核），任何一步失败
    /// 立即停止，后续步骤不再尝试。终态映射：全部 [`SopStepOutcome::Done`]
    /// → [`SopSequenceState::Succeeded`]；出现 [`SopStepOutcome::FailedAfterEffect`]
    /// 或回调自身错误 → [`SopSequenceState::Uncertain`]；其余失败 →
    /// [`SopSequenceState::Failed`]。
    ///
    /// # Errors
    ///
    /// Returns an error if the SOP is not found.
    pub async fn execute_sequence<F, Fut>(
        &mut self,
        name: &str,
        mut run_step: F,
    ) -> Result<SopSequenceOutcome>
    where
        F: FnMut(usize, &SopStep) -> Fut,
        Fut: std::future::Future<Output = Result<SopStepOutcome>>,
    {
        let steps = match self.definitions.get(name) {
            Some(def) => def.steps.clone(),
            None => return Err(ClawError::Execution(format!("SOP '{name}' 未找到"))),
        };

        info!(sop = %name, steps = steps.len(), "执行技能序列");

        let mut records = Vec::with_capacity(steps.len());
        let mut state = SopSequenceState::Succeeded;

        for (index, step) in steps.iter().enumerate() {
            debug!(sop = %name, step = index, action = %step.action, "执行序列步骤");

            let record = match run_step(index, step).await {
                Ok(SopStepOutcome::Done { message }) => StepRecord {
                    index,
                    action: step.action.clone(),
                    success: true,
                    message,
                },
                Ok(SopStepOutcome::FailedBeforeEffect { message }) => {
                    state = SopSequenceState::Failed;
                    StepRecord {
                        index,
                        action: step.action.clone(),
                        success: false,
                        message,
                    }
                }
                Ok(SopStepOutcome::FailedAfterEffect { message }) => {
                    state = SopSequenceState::Uncertain;
                    StepRecord {
                        index,
                        action: step.action.clone(),
                        success: false,
                        message,
                    }
                }
                Err(error) => {
                    // 回调自身错误意味着该步骤的真实状态不可知，与
                    // FailedAfterEffect 同样保守：按不确定终态处理。
                    state = SopSequenceState::Uncertain;
                    StepRecord {
                        index,
                        action: step.action.clone(),
                        success: false,
                        message: error.to_string(),
                    }
                }
            };
            let failed = !record.success;
            records.push(record);
            if failed {
                break;
            }
        }

        let history_result = SopResult {
            name: name.to_string(),
            success: state == SopSequenceState::Succeeded,
            steps: records.clone(),
        };
        self.record_history(name, "sequence", &history_result);
        info!(sop = %name, state = ?state, "技能序列执行结束");

        Ok(SopSequenceOutcome {
            name: name.to_string(),
            state,
            steps: records,
        })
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
    #[test]
    fn sop_source_compiles_fixed_leaves_and_rejects_partial_or_recursive_plans() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("workflow.toml");
        std::fs::write(&path, "[sop.inspect]\ntrigger={type=\"event\",event_type=\"inspect\"}\nsteps=[{action=\"probe\",args={label=\"first\"}}]\n").unwrap();
        let report = super::load_sop_templates(&path);
        assert!(report.diagnostics.is_empty());
        assert_eq!(report.templates.len(), 1);
        assert_eq!(report.templates[0].allowed_tools, ["probe"]);
        assert!(matches!(
            report.templates[0].execution.as_ref().unwrap().steps[0].args["label"],
            claw_api::SkillArgument::Literal { .. }
        ));
        std::fs::write(&path, "[sop.inspect]\ntrigger={type=\"event\",event_type=\"inspect\"}\nsteps=[{action=\"skill_run\",args={}}]\n").unwrap();
        let report = super::load_sop_templates(&path);
        assert!(report.templates.is_empty());
        assert_eq!(report.diagnostics.len(), 1);
        std::fs::write(
            &path,
            "[sop.inspect]\ntrigger={type=\"event\",event_type=\"inspect\"}\nsteps=[]\n",
        )
        .unwrap();
        assert!(super::load_sop_templates(&path).templates.is_empty());
    }

    #[test]
    fn sop_parse_failure_keeps_all_preexisting_definitions() {
        let mut engine = super::SopEngine::new();
        engine
            .load("[sop.original]\ntrigger={type=\"event\",event_type=\"original\"}\nsteps=[]\n")
            .unwrap();
        assert!(engine.load("[sop.first]\ntrigger={type=\"event\",event_type=\"first\"}\nsteps=[]\n[sop.invalid]\ntrigger={type=\"event\",event_type=\"invalid\"}\nsteps=[]\ncode=\"not allowed\"\n").is_err());
        assert!(engine.get("original").is_some());
        assert!(engine.get("first").is_none());
    }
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

        let error = engine.execute("daily_report").unwrap_err();
        assert!(error.to_string().contains("executor unavailable"));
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
        let mut engine = SopEngine::new().with_executor(Box::new(|action, _| Ok(action.into())));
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
        let mut engine = SopEngine::new().with_executor(Box::new(|action, _| Ok(action.into())));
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
        let mut engine = SopEngine::new().with_executor(Box::new(|action, _| Ok(action.into())));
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
        let result = SopResult {
            name: "unexecuted".into(),
            success: false,
            steps: Vec::new(),
        };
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

        assert!(
            engine
                .execute("noop")
                .unwrap_err()
                .to_string()
                .contains("executor unavailable")
        );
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

    const SEQUENCE_TOML: &str = r#"
[sop.patrol]
trigger = { type = "event", event_type = "test" }
steps = [
    { action = "step_a", args = {} },
    { action = "step_b", args = {} },
    { action = "step_c", args = {} },
]
"#;

    /// 记录被尝试过的步骤动作名（含失败步骤，不含未执行步骤）
    struct Attempted(std::sync::Mutex<Vec<String>>);

    impl Attempted {
        fn push(&self, action: &str) {
            self.0.lock().unwrap().push(action.to_string());
        }

        fn snapshot(&self) -> Vec<String> {
            self.0.lock().unwrap().clone()
        }
    }

    #[tokio::test]
    async fn test_execute_sequence_success_in_order() {
        let attempted = std::sync::Arc::new(Attempted(Default::default()));
        let runner = {
            let attempted = std::sync::Arc::clone(&attempted);
            move |_index: usize, step: &SopStep| {
                let attempted = std::sync::Arc::clone(&attempted);
                let action = step.action.clone();
                async move {
                    attempted.push(&action);
                    Ok(SopStepOutcome::Done {
                        message: format!("{action} done"),
                    })
                }
            }
        };

        let mut engine = SopEngine::new();
        engine.load(SEQUENCE_TOML).unwrap();
        let outcome = engine.execute_sequence("patrol", runner).await.unwrap();

        assert_eq!(outcome.name, "patrol");
        assert_eq!(outcome.state, SopSequenceState::Succeeded);
        assert_eq!(outcome.steps.len(), 3);
        assert!(outcome.steps.iter().all(|record| record.success));
        assert_eq!(
            attempted.snapshot(),
            vec!["step_a", "step_b", "step_c"],
            "步骤必须按定义顺序执行"
        );
        assert_eq!(engine.history().len(), 1);
        assert_eq!(engine.history()[0].trigger_type, "sequence");
        assert!(engine.history()[0].result.success);
    }

    #[tokio::test]
    async fn test_execute_sequence_fail_before_effect_is_failed_terminal() {
        let attempted = std::sync::Arc::new(Attempted(Default::default()));
        let runner = {
            let attempted = std::sync::Arc::clone(&attempted);
            move |_index: usize, step: &SopStep| {
                let attempted = std::sync::Arc::clone(&attempted);
                let action = step.action.clone();
                async move {
                    attempted.push(&action);
                    if action == "step_b" {
                        Ok(SopStepOutcome::FailedBeforeEffect {
                            message: "policy denied".to_string(),
                        })
                    } else {
                        Ok(SopStepOutcome::Done {
                            message: format!("{action} done"),
                        })
                    }
                }
            }
        };

        let mut engine = SopEngine::new();
        engine.load(SEQUENCE_TOML).unwrap();
        let outcome = engine.execute_sequence("patrol", runner).await.unwrap();

        assert_eq!(outcome.state, SopSequenceState::Failed);
        assert_eq!(outcome.steps.len(), 2, "失败即停，step_c 不得尝试");
        assert!(!outcome.steps[1].success);
        assert_eq!(outcome.steps[1].message, "policy denied");
        assert_eq!(attempted.snapshot(), vec!["step_a", "step_b"]);
        assert!(!engine.history()[0].result.success);
    }

    #[tokio::test]
    async fn test_execute_sequence_fail_after_effect_is_uncertain_terminal() {
        let attempted = std::sync::Arc::new(Attempted(Default::default()));
        let runner = {
            let attempted = std::sync::Arc::clone(&attempted);
            move |_index: usize, step: &SopStep| {
                let attempted = std::sync::Arc::clone(&attempted);
                let action = step.action.clone();
                async move {
                    attempted.push(&action);
                    if action == "step_a" {
                        Ok(SopStepOutcome::FailedAfterEffect {
                            message: "effect completion unknown".to_string(),
                        })
                    } else {
                        Ok(SopStepOutcome::Done {
                            message: format!("{action} done"),
                        })
                    }
                }
            }
        };

        let mut engine = SopEngine::new();
        engine.load(SEQUENCE_TOML).unwrap();
        let outcome = engine.execute_sequence("patrol", runner).await.unwrap();

        assert_eq!(outcome.state, SopSequenceState::Uncertain);
        assert_eq!(outcome.steps.len(), 1);
        assert!(!outcome.steps[0].success);
        assert_eq!(attempted.snapshot(), vec!["step_a"]);
    }

    #[tokio::test]
    async fn test_execute_sequence_callback_error_is_uncertain_terminal() {
        let runner = |_index: usize, _step: &SopStep| async move {
            Err::<SopStepOutcome, ClawError>(ClawError::Execution(
                "kernel plumbing failed".to_string(),
            ))
        };

        let mut engine = SopEngine::new();
        engine.load(SEQUENCE_TOML).unwrap();
        let outcome = engine.execute_sequence("patrol", runner).await.unwrap();

        assert_eq!(outcome.state, SopSequenceState::Uncertain);
        assert_eq!(outcome.steps.len(), 1);
        assert!(outcome.steps[0].message.contains("kernel plumbing failed"));
    }

    #[tokio::test]
    async fn test_execute_sequence_not_found() {
        let mut engine = SopEngine::new();
        engine.load(SEQUENCE_TOML).unwrap();
        let runner = |_index: usize, _step: &SopStep| async move {
            Ok(SopStepOutcome::Done {
                message: "unused".to_string(),
            })
        };
        let error = engine
            .execute_sequence("missing", runner)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("未找到"));
        assert!(engine.history().is_empty());
    }
}
