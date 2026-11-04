#![allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap
)]
use std::collections::{HashMap, VecDeque};

#[derive(Debug, Clone)]
pub struct CommandDef {
    pub name: String,
    pub description: String,
    pub usage: String,
    pub aliases: Vec<String>,
    /// 使用次数（用于命令面板排序：高频命令优先）
    pub use_count: u32,
    /// 命令分类（用于命令面板分组显示）
    pub category: String,
    /// 快捷键提示（用于命令面板显示）
    pub keybinding: Option<String>,
    /// 是否为推荐命令（优先显示）
    pub suggested: bool,
    /// Slash 命令名（用于 :command 模式）
    pub slash_name: Option<String>,
    /// Slash 命令别名
    pub slash_aliases: Vec<String>,
    /// 命令是否启用（动态控制）
    pub enabled: bool,
    /// 命令是否隐藏（不在命令面板显示，但可通过快捷键触发）
    pub hidden: bool,
}

impl CommandDef {
    pub fn new(
        name: impl Into<String>,
        description: impl Into<String>,
        usage: impl Into<String>,
    ) -> Self {
        Self {
            name: name.into(),
            description: description.into(),
            usage: usage.into(),
            aliases: Vec::new(),
            use_count: 0,
            category: "General".to_string(),
            keybinding: None,
            suggested: false,
            slash_name: None,
            slash_aliases: Vec::new(),
            enabled: true,
            hidden: false,
        }
    }

    #[must_use]
    pub fn alias(mut self, alias: impl Into<String>) -> Self {
        self.aliases.push(alias.into());
        self
    }

    #[must_use]
    pub fn category(mut self, category: impl Into<String>) -> Self {
        self.category = category.into();
        self
    }

    #[must_use]
    pub fn keybinding(mut self, key: impl Into<String>) -> Self {
        self.keybinding = Some(key.into());
        self
    }

    #[must_use]
    pub fn suggested(mut self) -> Self {
        self.suggested = true;
        self
    }

    #[must_use]
    pub fn slash(mut self, name: impl Into<String>) -> Self {
        self.slash_name = Some(name.into());
        self
    }

    #[must_use]
    pub fn slash_aliases(mut self, aliases: Vec<&str>) -> Self {
        self.slash_aliases = aliases.into_iter().map(String::from).collect();
        self
    }

    #[must_use]
    pub fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    #[must_use]
    pub fn hidden(mut self) -> Self {
        self.hidden = true;
        self
    }

    /// 获取显示标题（包含 slash 命令名）
    pub fn display_title(&self) -> String {
        if let Some(ref slash) = self.slash_name {
            format!("{} (:{})", self.description, slash)
        } else {
            self.description.clone()
        }
    }

    /// 获取 footer 提示（keybinding + slash）
    pub fn footer_hint(&self) -> Option<String> {
        let mut parts = Vec::new();
        if let Some(ref key) = self.keybinding {
            parts.push(key.clone());
        }
        if let Some(ref slash) = self.slash_name {
            parts.push(format!(":{}", slash));
        }
        if parts.is_empty() {
            None
        } else {
            Some(parts.join(" / "))
        }
    }
}

pub struct CommandManager {
    pub history: VecDeque<String>,
    pub history_index: Option<usize>,
    pub commands: HashMap<String, CommandDef>,
    pub current_suggestions: Vec<String>,
    pub suggestion_index: Option<usize>,
}

impl CommandManager {
    #[must_use]
    pub fn new() -> Self {
        let mut manager = Self {
            history: VecDeque::new(),
            history_index: None,
            commands: HashMap::new(),
            current_suggestions: Vec::new(),
            suggestion_index: None,
        };
        manager.register_defaults();
        manager
    }

    fn register_defaults(&mut self) {
        // Chat commands (参考 opencode 的 session commands)
        self.register(
            CommandDef::new("help", "显示可用命令", ":help")
                .alias("h")
                .category("General")
                .keybinding("?")
                .suggested()
                .slash("help"),
        );
        self.register(
            CommandDef::new("quit", "退出应用程序", ":quit")
                .alias("q")
                .category("General")
                .keybinding("q")
                .slash("quit"),
        );
        self.register(
            CommandDef::new("clear", "清除聊天记录", ":clear")
                .category("Chat")
                .keybinding("c")
                .slash("clear"),
        );
        self.register(
            CommandDef::new("model", "切换 AI 模型", ":model <name>")
                .category("Chat")
                .keybinding("Ctrl+M")
                .suggested()
                .slash("model"),
        );
        self.register(
            CommandDef::new("agent", "选择运行智能体", ":agent [id]")
                .category("Chat")
                .suggested()
                .slash("agent"),
        );
        self.register(
            CommandDef::new("memory", "显示记忆管理", ":memory [clear|stats]")
                .category("Memory")
                .keybinding("m")
                .slash("memory"),
        );
        self.register(
            CommandDef::new("tool", "运行工具", ":tool <name> [args]")
                .category("Tools")
                .keybinding("t")
                .slash("tool"),
        );
        self.register(
            CommandDef::new("status", "显示系统状态", ":status")
                .category("General")
                .suggested()
                .slash("status"),
        );
        self.register(
            CommandDef::new("history", "显示命令历史", ":history")
                .category("General")
                .slash("history"),
        );
        self.register(
            CommandDef::new("setup", "配置 API 密钥和 Provider", ":setup")
                .category("Config")
                .suggested()
                .slash("setup"),
        );
        // Session commands (参考 opencode 的 session.share/rename/fork/compact)
        self.register(
            CommandDef::new("session.share", "分享当前会话", "")
                .category("Session")
                .slash("share"),
        );
        self.register(
            CommandDef::new("session.rename", "重命名当前会话", "")
                .category("Session")
                .slash("rename"),
        );
        self.register(
            CommandDef::new("session.export", "导出会话记录", "")
                .category("Session")
                .slash("export"),
        );
        self.register(
            CommandDef::new("session.copy", "复制会话内容", "")
                .category("Session")
                .slash("copy"),
        );

        // Navigation commands (vim-style)
        self.register(
            CommandDef::new("panel.chat", "切换到聊天面板", "")
                .category("Navigation")
                .keybinding("1")
                .hidden(),
        );
        self.register(
            CommandDef::new("panel.tools", "切换到工具面板", "")
                .category("Navigation")
                .keybinding("2")
                .hidden(),
        );
        self.register(
            CommandDef::new("panel.memory", "切换到记忆面板", "")
                .category("Navigation")
                .keybinding("3")
                .hidden(),
        );
        self.register(
            CommandDef::new("panel.logs", "切换到日志面板", "")
                .category("Navigation")
                .keybinding("4")
                .hidden(),
        );
        self.register(
            CommandDef::new("panel.files", "切换到文件面板", "")
                .category("Navigation")
                .keybinding("5")
                .hidden(),
        );

        // View commands
        self.register(
            CommandDef::new("sidebar.toggle", "切换侧边栏", "")
                .category("View")
                .keybinding("b")
                .slash("sidebar"),
        );
        self.register(
            CommandDef::new("split.cycle", "循环分屏模式", "")
                .category("View")
                .keybinding("s")
                .slash("split"),
        );
        self.register(
            CommandDef::new("diff.toggle", "切换差异查看器", "")
                .category("View")
                .keybinding("d"),
        );
        self.register(
            CommandDef::new("resource.toggle", "切换资源监控", "")
                .category("View")
                .keybinding("r"),
        );

        // Scroll commands (hidden, triggered by keybindings)
        self.register(
            CommandDef::new("scroll.page.up", "向上翻页", "")
                .category("Scroll")
                .keybinding("PageUp")
                .hidden(),
        );
        self.register(
            CommandDef::new("scroll.page.down", "向下翻页", "")
                .category("Scroll")
                .keybinding("PageDown")
                .hidden(),
        );
        self.register(
            CommandDef::new("scroll.half.up", "向上半页", "")
                .category("Scroll")
                .keybinding("Ctrl+U")
                .hidden(),
        );
        self.register(
            CommandDef::new("scroll.half.down", "向下半页", "")
                .category("Scroll")
                .keybinding("Ctrl+D")
                .hidden(),
        );
        self.register(
            CommandDef::new("scroll.top", "跳到顶部", "")
                .category("Scroll")
                .keybinding("g")
                .hidden(),
        );
        self.register(
            CommandDef::new("scroll.bottom", "跳到底部", "")
                .category("Scroll")
                .keybinding("G")
                .hidden(),
        );
    }

    pub fn register(&mut self, cmd: CommandDef) {
        self.commands.insert(cmd.name.clone(), cmd);
    }

    pub fn add_to_history(&mut self, cmd: String) {
        if !cmd.is_empty() {
            self.history.push_back(cmd);
            if self.history.len() > 100 {
                self.history.pop_front();
            }
        }
        self.history_index = None;
    }

    /// 记录命令使用（增加 use_count，用于命令面板排序）
    pub fn record_use(&mut self, name: &str) {
        if let Some(cmd) = self.commands.get_mut(name) {
            cmd.use_count += 1;
        }
        // Also try aliases
        let alias_name: Option<String> = self
            .commands
            .iter()
            .find(|(_, cmd)| cmd.aliases.contains(&name.to_string()))
            .map(|(n, _)| n.clone());
        if let Some(real_name) = alias_name
            && let Some(cmd) = self.commands.get_mut(&real_name)
        {
            cmd.use_count += 1;
        }
    }

    pub fn history_up(&mut self) -> Option<&str> {
        if self.history.is_empty() {
            return None;
        }

        let index = match self.history_index {
            Some(i) => i.saturating_sub(1),
            None => self.history.len() - 1,
        };

        self.history_index = Some(index);
        self.history.get(index).map(String::as_str)
    }

    pub fn history_down(&mut self) -> Option<&str> {
        match self.history_index {
            Some(i) => {
                if i + 1 >= self.history.len() {
                    self.history_index = None;
                    Some("")
                } else {
                    self.history_index = Some(i + 1);
                    self.history.get(i + 1).map(String::as_str)
                }
            }
            None => None,
        }
    }

    pub fn get_suggestions(&mut self, input: &str) -> &[String] {
        self.current_suggestions.clear();
        self.suggestion_index = None;

        if !input.starts_with(':') {
            return &self.current_suggestions;
        }

        let query = &input[1..];
        if query.is_empty() {
            // Show all commands when just ':' is typed
            let mut all: Vec<String> = self.commands.keys().map(|k| format!(":{k}")).collect();
            all.sort();
            self.current_suggestions = all;
            return &self.current_suggestions;
        }

        // Use fuzzy matcher for better matching
        let matcher = crate::fuzzy::FuzzyMatcher::new();
        let max_use = self
            .commands
            .values()
            .map(|c| c.use_count)
            .max()
            .unwrap_or(1);
        let mut scored: Vec<(f64, String)> = self
            .commands
            .iter()
            .filter_map(|(name, cmd)| {
                let mut best_score: f64 = 0.0;
                // Try fuzzy match on name
                if let Some(result) = matcher.match_pattern(query, name) {
                    best_score = best_score.max(result.score);
                }
                // Try fuzzy match on aliases
                for alias in &cmd.aliases {
                    if let Some(result) = matcher.match_pattern(query, alias) {
                        best_score = best_score.max(result.score);
                    }
                }
                // Try fuzzy match on description (lower weight)
                if let Some(result) = matcher.match_pattern(query, &cmd.description) {
                    best_score = best_score.max(result.score * 0.5);
                }
                if best_score > 0.0 {
                    // 高频使用加分（最多 +0.3）
                    let freq_bonus = if max_use > 0 {
                        (f64::from(cmd.use_count) / f64::from(max_use)) * 0.3
                    } else {
                        0.0
                    };
                    Some((best_score + freq_bonus, format!(":{name}")))
                } else {
                    None
                }
            })
            .collect();

        scored.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
        self.current_suggestions = scored.into_iter().map(|(_, s)| s).collect();
        &self.current_suggestions
    }

    pub fn next_suggestion(&mut self) -> Option<&str> {
        if self.current_suggestions.is_empty() {
            return None;
        }

        let index = match self.suggestion_index {
            Some(i) => (i + 1) % self.current_suggestions.len(),
            None => 0,
        };

        self.suggestion_index = Some(index);
        self.current_suggestions.get(index).map(String::as_str)
    }

    pub fn prev_suggestion(&mut self) -> Option<&str> {
        if self.current_suggestions.is_empty() {
            return None;
        }

        let index = match self.suggestion_index {
            Some(i) => {
                if i == 0 {
                    self.current_suggestions.len() - 1
                } else {
                    i - 1
                }
            }
            None => self.current_suggestions.len() - 1,
        };

        self.suggestion_index = Some(index);
        self.current_suggestions.get(index).map(String::as_str)
    }

    #[must_use]
    pub fn get_help_text(&self) -> String {
        let mut cmds: Vec<&CommandDef> = self.commands.values().collect();
        cmds.sort_by(|a, b| a.name.cmp(&b.name));

        let mut lines = vec!["可用命令:".to_string(), String::new()];

        for cmd in cmds {
            let aliases = if cmd.aliases.is_empty() {
                String::new()
            } else {
                format!(" ({})", cmd.aliases.join(", "))
            };
            lines.push(format!(
                "  {:<12} {}{}",
                cmd.usage, cmd.description, aliases
            ));
        }

        lines.push(String::new());
        lines.push("导航:".to_string());
        lines.push("  ↑/↓        命令历史".to_string());
        lines.push("  Tab         自动补全".to_string());
        lines.push("  Esc         取消".to_string());

        lines.join("\n")
    }

    #[must_use]
    pub fn get_command(&self, name: &str) -> Option<&CommandDef> {
        self.commands.get(name).or_else(|| {
            self.commands
                .values()
                .find(|cmd| cmd.aliases.contains(&name.to_string()))
        })
    }
}

impl Default for CommandManager {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_command_manager_new() {
        let cm = CommandManager::new();
        assert!(cm.commands.contains_key("help"));
        assert!(cm.commands.contains_key("quit"));
        assert!(cm.commands.contains_key("clear"));
        assert!(cm.commands.contains_key("model"));
        assert!(cm.commands.contains_key("agent"));
        assert!(cm.commands.contains_key("memory"));
        assert!(cm.commands.contains_key("tool"));
    }

    #[test]
    fn test_command_history() {
        let mut cm = CommandManager::new();
        cm.add_to_history(":help".to_string());
        cm.add_to_history(":clear".to_string());
        cm.add_to_history(":model gpt-4".to_string());

        assert_eq!(cm.history.len(), 3);
        assert_eq!(cm.history_up(), Some(":model gpt-4"));
        assert_eq!(cm.history_up(), Some(":clear"));
        assert_eq!(cm.history_up(), Some(":help"));
        assert_eq!(cm.history_up(), Some(":help"));
        assert_eq!(cm.history_down(), Some(":clear"));
        assert_eq!(cm.history_down(), Some(":model gpt-4"));
        assert_eq!(cm.history_down(), Some(""));
        assert_eq!(cm.history_down(), None);
    }

    #[test]
    fn test_command_suggestions() {
        let mut cm = CommandManager::new();

        let suggestions = cm.get_suggestions(":m").to_vec();
        assert!(suggestions.contains(&":model".to_string()));
        assert!(suggestions.contains(&":memory".to_string()));

        let suggestions = cm.get_suggestions(":h").to_vec();
        assert!(suggestions.contains(&":help".to_string()));
        assert!(suggestions.contains(&":history".to_string()));

        let suggestions = cm.get_suggestions(":q").to_vec();
        assert!(suggestions.contains(&":quit".to_string()));
    }

    #[test]
    fn test_command_suggestion_navigation() {
        let mut cm = CommandManager::new();
        cm.get_suggestions(":m");

        assert!(!cm.current_suggestions.is_empty());
        let first = cm.next_suggestion().map(|s| s.to_string());
        assert!(first.is_some());
        let second = cm.next_suggestion().map(|s| s.to_string());
        assert!(second.is_some());
    }

    #[test]
    fn test_command_aliases() {
        let cm = CommandManager::new();
        assert!(cm.get_command("q").is_some());
        assert!(cm.get_command("h").is_some());
        assert_eq!(cm.get_command("q").unwrap().name, "quit");
        assert_eq!(cm.get_command("h").unwrap().name, "help");
    }

    #[test]
    fn test_help_text() {
        let cm = CommandManager::new();
        let help = cm.get_help_text();
        assert!(help.contains("可用命令:"));
        assert!(help.contains(":help"));
        assert!(help.contains(":quit"));
        assert!(help.contains("导航:"));
    }

    #[test]
    fn test_history_limit_at_100() {
        let mut cm = CommandManager::new();
        for i in 0..100 {
            cm.add_to_history(format!(":cmd_{}", i));
        }
        assert_eq!(cm.history.len(), 100);
        assert_eq!(cm.history.front().map(String::as_str), Some(":cmd_0"));
        assert_eq!(cm.history.back().map(String::as_str), Some(":cmd_99"));
    }

    #[test]
    fn test_history_limit_exceeds_100() {
        let mut cm = CommandManager::new();
        for i in 0..101 {
            cm.add_to_history(format!(":cmd_{}", i));
        }
        assert_eq!(cm.history.len(), 100);
        // 最旧的 :cmd_0 应该被丢弃
        assert_eq!(cm.history.front().map(String::as_str), Some(":cmd_1"));
        assert_eq!(cm.history.back().map(String::as_str), Some(":cmd_100"));
    }

    #[test]
    fn test_history_limit_exactly_100() {
        let mut cm = CommandManager::new();
        // 先填 99 条
        for i in 0..99 {
            cm.add_to_history(format!(":cmd_{}", i));
        }
        assert_eq!(cm.history.len(), 99);

        // 添加第 100 条，未超过限制
        cm.add_to_history(":cmd_99".to_string());
        assert_eq!(cm.history.len(), 100);

        // 添加第 101 条，触发淘汰
        cm.add_to_history(":cmd_100".to_string());
        assert_eq!(cm.history.len(), 100);
        assert_eq!(cm.history.front().map(String::as_str), Some(":cmd_1"));
        assert_eq!(cm.history.back().map(String::as_str), Some(":cmd_100"));
    }

    #[test]
    fn test_empty_history() {
        let mut cm = CommandManager::new();
        assert!(cm.history.is_empty());
        assert_eq!(cm.history_up(), None);
        assert_eq!(cm.history_down(), None);

        // 空字符串不应加入历史
        cm.add_to_history(String::new());
        assert!(cm.history.is_empty());
    }

    #[test]
    fn test_record_use_increments_count() {
        let mut cm = CommandManager::new();
        assert_eq!(cm.commands.get("help").unwrap().use_count, 0);
        cm.record_use("help");
        cm.record_use("help");
        assert_eq!(cm.commands.get("help").unwrap().use_count, 2);
    }

    #[test]
    fn test_record_use_via_alias() {
        let mut cm = CommandManager::new();
        cm.record_use("h"); // alias for help
        assert_eq!(cm.commands.get("help").unwrap().use_count, 1);
    }

    #[test]
    fn test_use_count_boosts_suggestions() {
        let mut cm = CommandManager::new();
        // Use "help" 5 times
        for _ in 0..5 {
            cm.record_use("help");
        }
        // Use "history" 0 times
        let suggestions = cm.get_suggestions(":h").to_vec();
        // help should rank higher than history due to use_count boost
        let help_pos = suggestions.iter().position(|s| s == ":help");
        let history_pos = suggestions.iter().position(|s| s == ":history");
        if let (Some(hp), Some(histp)) = (help_pos, history_pos) {
            assert!(
                hp < histp,
                "help (used 5x) should rank above history (unused)"
            );
        }
    }
}
