//! 工具调用可视化器
//!
//! 提供工具调用的实时记录、渲染、历史查询和搜索功能。

use std::time::{Duration, Instant};

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, List, ListItem};

// ──────────────────────────── 工具调用状态 ────────────────────────────

/// 工具调用的执行状态
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolCallStatus {
    /// 正在执行中
    Running,
    /// 执行成功
    Success,
    /// 执行失败
    Error,
}

// ──────────────────────────── 工具调用记录 ────────────────────────────

/// 单次工具调用的完整记录
#[derive(Debug, Clone)]
pub struct ToolCallRecord {
    /// 调用 ID（由 LLM 返回）
    pub id: String,
    /// 工具名称
    pub name: String,
    /// 调用参数（JSON 字符串）
    pub arguments: String,
    /// 执行结果
    pub result: Option<String>,
    /// 是否为错误结果
    pub is_error: bool,
    /// 开始时间
    pub started_at: Instant,
    /// 完成时间
    pub completed_at: Option<Instant>,
}

impl ToolCallRecord {
    /// 创建新的工具调用记录（状态为 Running）
    #[must_use]
    pub fn new(id: String, name: String, arguments: String) -> Self {
        Self {
            id,
            name,
            arguments,
            result: None,
            is_error: false,
            started_at: Instant::now(),
            completed_at: None,
        }
    }

    /// 标记为已完成
    pub fn complete(&mut self, result: String, is_error: bool) {
        self.result = Some(result);
        self.is_error = is_error;
        self.completed_at = Some(Instant::now());
    }

    /// 获取当前状态
    #[must_use]
    pub fn status(&self) -> ToolCallStatus {
        if self.completed_at.is_some() {
            if self.is_error {
                ToolCallStatus::Error
            } else {
                ToolCallStatus::Success
            }
        } else {
            ToolCallStatus::Running
        }
    }

    /// 获取执行耗时
    pub fn duration(&self) -> Duration {
        let end = self.completed_at.unwrap_or_else(Instant::now);
        end.duration_since(self.started_at)
    }

    /// 获取结果的预览文本（截断到指定长度）
    #[must_use]
    pub fn result_preview(&self, max_len: usize) -> String {
        match &self.result {
            Some(r) if r.len() > max_len => format!("{}…", &r[..max_len]),
            Some(r) => r.clone(),
            None => "…".to_string(),
        }
    }
}

// ──────────────────────────── 工具调用可视化器 ────────────────────────────

/// 工具调用可视化器
///
/// 管理所有工具调用记录，提供记录、查询、搜索和渲染功能。
#[derive(Debug, Clone)]
pub struct ToolCallVisualizer {
    /// 所有工具调用记录
    records: Vec<ToolCallRecord>,
    /// 最大历史记录数
    max_history: usize,
}

impl ToolCallVisualizer {
    /// 创建新的可视化器（默认最大 100 条历史）
    #[must_use]
    pub fn new() -> Self {
        Self {
            records: Vec::new(),
            max_history: 100,
        }
    }

    /// 创建指定历史容量的可视化器
    #[must_use]
    pub fn with_max_history(max_history: usize) -> Self {
        Self {
            records: Vec::new(),
            max_history,
        }
    }

    // ─────────────── 记录操作 ───────────────

    /// 记录一次新的工具调用
    pub fn record(&mut self, id: String, name: String, arguments: String) {
        let record = ToolCallRecord::new(id, name, arguments);
        self.records.push(record);

        // 超出容量时移除最早的记录
        if self.records.len() > self.max_history {
            self.records.remove(0);
        }
    }

    /// 标记指定 ID 的工具调用为已完成
    pub fn complete(&mut self, id: &str, result: String, is_error: bool) {
        if let Some(record) = self.records.iter_mut().find(|r| r.id == id) {
            record.complete(result, is_error);
        }
    }

    /// 将仍在运行的工具调用收束为已取消。
    pub fn cancel_running(&mut self) -> usize {
        let mut cancelled = 0;
        for record in &mut self.records {
            if record.status() == ToolCallStatus::Running {
                record.complete("Cancelled".to_string(), true);
                cancelled += 1;
            }
        }
        cancelled
    }

    /// 清空所有记录
    pub fn clear(&mut self) {
        self.records.clear();
    }

    // ─────────────── 查询操作 ───────────────

    /// 获取全部历史记录
    #[must_use]
    pub fn history(&self) -> &[ToolCallRecord] {
        &self.records
    }

    /// 获取最近 N 条记录
    #[must_use]
    pub fn recent(&self, n: usize) -> &[ToolCallRecord] {
        let start = self.records.len().saturating_sub(n);
        &self.records[start..]
    }

    /// 获取正在执行中的工具调用
    #[must_use]
    pub fn running(&self) -> Vec<&ToolCallRecord> {
        self.records
            .iter()
            .filter(|r| r.status() == ToolCallStatus::Running)
            .collect()
    }

    /// 获取执行失败的工具调用
    #[must_use]
    pub fn errors(&self) -> Vec<&ToolCallRecord> {
        self.records
            .iter()
            .filter(|r| r.status() == ToolCallStatus::Error)
            .collect()
    }

    /// 按工具名称获取记录
    #[must_use]
    pub fn by_name(&self, name: &str) -> Vec<&ToolCallRecord> {
        self.records.iter().filter(|r| r.name == name).collect()
    }

    /// 获取总记录数
    #[must_use]
    pub fn count(&self) -> usize {
        self.records.len()
    }

    /// 是否有正在执行的工具调用
    #[must_use]
    pub fn has_running(&self) -> bool {
        self.records
            .iter()
            .any(|r| r.status() == ToolCallStatus::Running)
    }

    // ─────────────── 搜索操作 ───────────────

    /// 搜索工具调用（匹配名称、参数或结果）
    #[must_use]
    pub fn search(&self, query: &str) -> Vec<&ToolCallRecord> {
        let query_lower = query.to_lowercase();
        self.records
            .iter()
            .filter(|r| {
                r.name.to_lowercase().contains(&query_lower)
                    || r.arguments.to_lowercase().contains(&query_lower)
                    || r.result
                        .as_ref()
                        .is_some_and(|res| res.to_lowercase().contains(&query_lower))
            })
            .collect()
    }

    // ─────────────── 渲染操作 ───────────────

    /// 将工具调用列表渲染到指定区域
    pub fn render(&self, frame: &mut Frame, area: Rect) {
        let items: Vec<ListItem> = self
            .records
            .iter()
            .rev() // 最新的在前
            .map(|record| Self::render_record(record))
            .collect();

        let list = List::new(items).block(
            Block::default()
                .borders(Borders::ALL)
                .title(format!("Tool Calls ({})", self.records.len())),
        );

        frame.render_widget(list, area);
    }

    /// 渲染单条记录为 `ListItem`
    fn render_record(record: &ToolCallRecord) -> ListItem<'static> {
        let (icon, icon_color) = match record.status() {
            ToolCallStatus::Running => ("⏳", Color::Yellow),
            ToolCallStatus::Success => ("OK", Color::Green),
            ToolCallStatus::Error => ("ERR", Color::Red),
        };

        let duration_ms = record.duration().as_millis();
        let preview = record.result_preview(50);

        ListItem::new(Line::from(vec![
            Span::styled(format!("{icon} "), Style::default().fg(icon_color)),
            Span::styled(
                record.name.clone(),
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::raw(format!(" ({duration_ms}ms) ")),
            Span::styled(preview, Style::default().fg(Color::DarkGray)),
        ]))
    }

    /// 渲染正在执行中的工具调用（紧凑模式）
    pub fn render_running(&self, frame: &mut Frame, area: Rect) {
        let running: Vec<&ToolCallRecord> = self.running();

        if running.is_empty() {
            let empty = Paragraph::new("无正在执行的工具调用")
                .block(Block::default().borders(Borders::ALL).title("Running"));
            frame.render_widget(empty, area);
            return;
        }

        let items: Vec<ListItem> = running
            .iter()
            .map(|record| {
                let duration_ms = record.duration().as_millis();
                ListItem::new(Line::from(vec![
                    Span::styled("⏳ ", Style::default().fg(Color::Yellow)),
                    Span::styled(
                        record.name.clone(),
                        Style::default()
                            .fg(Color::Cyan)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        format!(" ({duration_ms}ms)"),
                        Style::default().fg(Color::DarkGray),
                    ),
                ]))
            })
            .collect();

        let list = List::new(items).block(
            Block::default()
                .borders(Borders::ALL)
                .title(format!("Running ({})", running.len())),
        );

        frame.render_widget(list, area);
    }
}

impl Default for ToolCallVisualizer {
    fn default() -> Self {
        Self::new()
    }
}

// ──────────────────────────── Paragraph 需要引入 ────────────────────────────

use ratatui::widgets::Paragraph;

// ──────────────────────────── 测试 ────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_record_new() {
        let viz = ToolCallVisualizer::new();
        assert_eq!(viz.count(), 0);
        assert!(viz.history().is_empty());
    }

    #[test]
    fn test_record_tool_call() {
        let mut viz = ToolCallVisualizer::new();
        viz.record("call_1".into(), "bash".into(), r#"{"command":"ls"}"#.into());

        assert_eq!(viz.count(), 1);
        assert_eq!(viz.history()[0].id, "call_1");
        assert_eq!(viz.history()[0].name, "bash");
        assert_eq!(viz.history()[0].status(), ToolCallStatus::Running);
    }

    #[test]
    fn test_complete_tool_call() {
        let mut viz = ToolCallVisualizer::new();
        viz.record("call_1".into(), "bash".into(), "{}".into());
        viz.complete("call_1", "output".into(), false);

        assert_eq!(viz.history()[0].status(), ToolCallStatus::Success);
        assert_eq!(viz.history()[0].result.as_deref(), Some("output"));
    }

    #[test]
    fn test_complete_tool_call_error() {
        let mut viz = ToolCallVisualizer::new();
        viz.record("call_1".into(), "bash".into(), "{}".into());
        viz.complete("call_1", "error msg".into(), true);

        assert_eq!(viz.history()[0].status(), ToolCallStatus::Error);
        assert!(viz.history()[0].is_error);
    }

    #[test]
    fn test_complete_nonexistent_id() {
        let mut viz = ToolCallVisualizer::new();
        viz.record("call_1".into(), "bash".into(), "{}".into());
        viz.complete("nonexistent", "result".into(), false);

        // 不应 panic，原记录不受影响
        assert_eq!(viz.history()[0].status(), ToolCallStatus::Running);
    }

    #[test]
    fn test_cancel_running_preserves_history_and_closes_active_calls() {
        let mut viz = ToolCallVisualizer::new();
        viz.record("done".into(), "bash".into(), "{}".into());
        viz.record("active".into(), "file".into(), "{}".into());
        viz.complete("done", "ok".into(), false);

        let cancelled = viz.cancel_running();

        assert_eq!(cancelled, 1);
        assert_eq!(viz.count(), 2);
        assert!(!viz.has_running());
        assert_eq!(viz.history()[0].status(), ToolCallStatus::Success);
        assert_eq!(viz.history()[1].status(), ToolCallStatus::Error);
        assert_eq!(viz.history()[1].result.as_deref(), Some("Cancelled"));
    }

    #[test]
    fn test_max_history_trims() {
        let mut viz = ToolCallVisualizer::with_max_history(3);
        for i in 0..5 {
            viz.record(format!("call_{i}"), "tool".into(), "{}".into());
        }

        assert_eq!(viz.count(), 3);
        // 最早的两条应被移除
        assert_eq!(viz.history()[0].id, "call_2");
        assert_eq!(viz.history()[2].id, "call_4");
    }

    #[test]
    fn test_recent() {
        let mut viz = ToolCallVisualizer::new();
        for i in 0..5 {
            viz.record(format!("call_{i}"), "tool".into(), "{}".into());
        }

        let recent = viz.recent(2);
        assert_eq!(recent.len(), 2);
        assert_eq!(recent[0].id, "call_3");
        assert_eq!(recent[1].id, "call_4");
    }

    #[test]
    fn test_running_filter() {
        let mut viz = ToolCallVisualizer::new();
        viz.record("c1".into(), "bash".into(), "{}".into());
        viz.record("c2".into(), "grep".into(), "{}".into());
        viz.complete("c1", "done".into(), false);

        assert_eq!(viz.running().len(), 1);
        assert_eq!(viz.running()[0].id, "c2");
        assert!(viz.has_running());
    }

    #[test]
    fn test_errors_filter() {
        let mut viz = ToolCallVisualizer::new();
        viz.record("c1".into(), "bash".into(), "{}".into());
        viz.record("c2".into(), "grep".into(), "{}".into());
        viz.complete("c1", "ok".into(), false);
        viz.complete("c2", "fail".into(), true);

        assert_eq!(viz.errors().len(), 1);
        assert_eq!(viz.errors()[0].id, "c2");
    }

    #[test]
    fn test_by_name() {
        let mut viz = ToolCallVisualizer::new();
        viz.record("c1".into(), "bash".into(), "{}".into());
        viz.record("c2".into(), "grep".into(), "{}".into());
        viz.record("c3".into(), "bash".into(), "{}".into());

        let bash_calls = viz.by_name("bash");
        assert_eq!(bash_calls.len(), 2);
        assert!(bash_calls.iter().all(|r| r.name == "bash"));
    }

    #[test]
    fn test_search_by_name() {
        let mut viz = ToolCallVisualizer::new();
        viz.record("c1".into(), "bash_command".into(), "{}".into());
        viz.record("c2".into(), "grep_search".into(), "{}".into());

        let results = viz.search("bash");
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].id, "c1");
    }

    #[test]
    fn test_search_by_arguments() {
        let mut viz = ToolCallVisualizer::new();
        viz.record("c1".into(), "bash".into(), r#"{"command":"ls -la"}"#.into());
        viz.record(
            "c2".into(),
            "bash".into(),
            r#"{"command":"cat file.txt"}"#.into(),
        );

        let results = viz.search("ls -la");
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].id, "c1");
    }

    #[test]
    fn test_search_by_result() {
        let mut viz = ToolCallVisualizer::new();
        viz.record("c1".into(), "bash".into(), "{}".into());
        viz.record("c2".into(), "bash".into(), "{}".into());
        viz.complete("c1", "hello world".into(), false);
        viz.complete("c2", "goodbye".into(), false);

        let results = viz.search("hello");
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].id, "c1");
    }

    #[test]
    fn test_search_case_insensitive() {
        let mut viz = ToolCallVisualizer::new();
        viz.record("c1".into(), "Bash".into(), "{}".into());

        assert_eq!(viz.search("bash").len(), 1);
        assert_eq!(viz.search("BASH").len(), 1);
        assert_eq!(viz.search("Bash").len(), 1);
    }

    #[test]
    fn test_clear() {
        let mut viz = ToolCallVisualizer::new();
        viz.record("c1".into(), "bash".into(), "{}".into());
        viz.record("c2".into(), "grep".into(), "{}".into());

        viz.clear();
        assert_eq!(viz.count(), 0);
        assert!(viz.history().is_empty());
    }

    #[test]
    fn test_record_duration() {
        let record = ToolCallRecord {
            id: "test".into(),
            name: "bash".into(),
            arguments: "{}".into(),
            result: None,
            is_error: false,
            started_at: Instant::now(),
            completed_at: None,
        };

        // 未完成的记录 duration 不应 panic
        let _d = record.duration();
    }

    #[test]
    fn test_result_preview_truncate() {
        let record = ToolCallRecord {
            id: "test".into(),
            name: "bash".into(),
            arguments: "{}".into(),
            result: Some("a".repeat(100)),
            is_error: false,
            started_at: Instant::now(),
            completed_at: Some(Instant::now()),
        };

        let preview = record.result_preview(10);
        // 10 bytes of 'a' + '…' (3 bytes UTF-8) = 13 bytes
        assert!(preview.len() <= 13);
        assert!(preview.ends_with('…'));
        assert!(preview.starts_with("aaaaaaaaaa"));
    }

    #[test]
    fn test_result_preview_no_result() {
        let record = ToolCallRecord::new("test".into(), "bash".into(), "{}".into());
        assert_eq!(record.result_preview(50), "…");
    }

    #[test]
    fn test_default_impl() {
        let viz = ToolCallVisualizer::default();
        assert_eq!(viz.count(), 0);
        assert_eq!(viz.max_history, 100);
    }

    #[test]
    fn test_tool_call_status_clone_eq() {
        let s1 = ToolCallStatus::Running;
        let s2 = s1.clone();
        assert_eq!(s1, s2);
        assert_ne!(ToolCallStatus::Success, ToolCallStatus::Error);
    }
}
