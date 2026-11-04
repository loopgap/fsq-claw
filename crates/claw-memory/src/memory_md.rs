//! MEMORY.md 管理器
//!
//! 提供 MEMORY.md 文件的读取、写入、追加、压缩和备份功能。
//! MEMORY.md 用于存储 Agent 的短期和长期记忆。

use chrono::Local;
use claw_api::ClawError;
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use tracing::{debug, info};

/// MEMORY.md 格式版本号，用于迁移控制
const MEMORY_FORMAT_VERSION: u32 = 1;

/// 版本注释前缀
const VERSION_COMMENT_PREFIX: &str = "<!-- memory_format_version: ";

/// 记忆段落类型
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub enum MemorySection {
    /// 短期记忆 - 最近的对话摘要
    ShortTerm,
    /// 长期记忆 - 持久化的重要信息
    LongTerm,
    /// 事实性知识
    Facts,
    /// 自定义段落
    Custom(String),
}

impl MemorySection {
    /// 获取段落标题
    #[must_use]
    pub fn title(&self) -> String {
        match self {
            MemorySection::ShortTerm => "Short-term".to_string(),
            MemorySection::LongTerm => "Long-term".to_string(),
            MemorySection::Facts => "Facts".to_string(),
            MemorySection::Custom(name) => name.clone(),
        }
    }

    /// 从标题解析段落类型
    #[must_use]
    pub fn from_title(title: &str) -> Self {
        match title.trim() {
            "Short-term" => MemorySection::ShortTerm,
            "Long-term" => MemorySection::LongTerm,
            "Facts" => MemorySection::Facts,
            other => MemorySection::Custom(other.to_string()),
        }
    }
}

/// MEMORY.md 内容结构
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryMdContent {
    /// 标题
    pub title: String,
    /// 段落内容 (段落类型 -> 内容行)
    pub sections: Vec<(MemorySection, Vec<String>)>,
}

impl Default for MemoryMdContent {
    fn default() -> Self {
        Self {
            title: "Memory".to_string(),
            sections: vec![
                (MemorySection::ShortTerm, Vec::new()),
                (MemorySection::LongTerm, Vec::new()),
                (MemorySection::Facts, Vec::new()),
            ],
        }
    }
}

impl MemoryMdContent {
    /// 获取指定段落的内容
    #[must_use]
    pub fn get_section(&self, section: &MemorySection) -> Option<&Vec<String>> {
        self.sections
            .iter()
            .find(|(s, _)| s == section)
            .map(|(_, content)| content)
    }

    /// 获取指定段落的可变引用
    pub fn get_section_mut(&mut self, section: &MemorySection) -> Option<&mut Vec<String>> {
        self.sections
            .iter_mut()
            .find(|(s, _)| s == section)
            .map(|(_, content)| content)
    }

    /// 添加内容到指定段落
    pub fn append_to_section(&mut self, section: &MemorySection, lines: Vec<String>) {
        if let Some(content) = self.get_section_mut(section) {
            content.extend(lines);
        } else {
            self.sections.push((section.clone(), lines));
        }
    }

    /// 清空指定段落
    pub fn clear_section(&mut self, section: &MemorySection) {
        if let Some(content) = self.get_section_mut(section) {
            content.clear();
        }
    }

    /// 序列化为 Markdown 格式
    #[must_use]
    pub fn to_markdown(&self) -> String {
        let mut result = format!(
            "<!-- memory_format_version: {} -->\n# {}\n",
            MEMORY_FORMAT_VERSION, self.title
        );

        for (section, lines) in &self.sections {
            result.push_str("\n## ");
            result.push_str(&section.title());
            result.push('\n');
            Self::push_section_lines(&mut result, lines);
        }

        result
    }

    fn push_section_lines(result: &mut String, lines: &[String]) {
        if lines.is_empty() {
            result.push('\n');
        } else {
            for line in lines {
                result.push_str(line);
                result.push('\n');
            }
        }
    }

    /// 从 Markdown 解析
    ///
    /// # Errors
    ///
    /// Returns `ClawError` if the content cannot be parsed as valid Markdown.
    pub fn from_markdown(content: &str) -> Result<Self, ClawError> {
        let lines: Vec<&str> = content.lines().collect();
        if lines.is_empty() {
            return Ok(Self::default());
        }

        // 跳过版本注释行（向后兼容）
        let (start_idx, _version) = if lines[0].starts_with(VERSION_COMMENT_PREFIX) {
            let v = lines[0]
                .trim_start_matches(VERSION_COMMENT_PREFIX)
                .trim_end_matches("-->")
                .trim()
                .parse::<u32>()
                .unwrap_or(0);
            (1, v)
        } else {
            (0, 0)
        };

        let lines = &lines[start_idx..];
        if lines.is_empty() {
            return Ok(Self::default());
        }

        // 解析标题
        let title = if lines[0].starts_with("# ") {
            lines[0][2..].trim().to_string()
        } else {
            "Memory".to_string()
        };

        let mut sections = Vec::new();
        let mut current_section: Option<MemorySection> = None;
        let mut current_lines: Vec<String> = Vec::new();

        for line in &lines[1..] {
            if let Some(section_title) = line.strip_prefix("## ") {
                // 保存之前的段落
                if let Some(section) = current_section.take() {
                    sections.push((section, current_lines.clone()));
                    current_lines.clear();
                }
                // 开始新段落
                let section_title = section_title.trim();
                current_section = Some(MemorySection::from_title(section_title));
            } else if current_section.is_some() {
                let trimmed = line.trim();
                if !trimmed.is_empty() {
                    current_lines.push(trimmed.to_string());
                }
            }
        }

        // 保存最后一个段落
        if let Some(section) = current_section {
            sections.push((section, current_lines));
        }

        // 确保默认段落存在
        let default_sections = vec![
            MemorySection::ShortTerm,
            MemorySection::LongTerm,
            MemorySection::Facts,
        ];
        for default in default_sections {
            if !sections.iter().any(|(s, _)| s == &default) {
                sections.push((default, Vec::new()));
            }
        }

        Ok(Self { title, sections })
    }
}

/// MEMORY.md 管理器配置
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryMdConfig {
    /// MEMORY.md 文件路径
    pub path: PathBuf,
    /// 备份目录路径
    pub backup_dir: Option<PathBuf>,
    /// 短期记忆最大行数 (超过后自动压缩)
    pub max_short_term_lines: usize,
    /// 启用自动压缩
    pub auto_compress: bool,
}

impl Default for MemoryMdConfig {
    fn default() -> Self {
        Self {
            path: PathBuf::from("MEMORY.md"),
            backup_dir: Some(PathBuf::from(".memory_backups")),
            max_short_term_lines: 100,
            auto_compress: true,
        }
    }
}

/// MEMORY.md 管理器
pub struct MemoryMdManager {
    config: MemoryMdConfig,
}

impl MemoryMdManager {
    /// 创建新的管理器
    #[must_use]
    pub fn new(config: MemoryMdConfig) -> Self {
        Self { config }
    }

    /// 使用默认配置创建
    pub fn with_path(path: impl Into<PathBuf>) -> Self {
        let config = MemoryMdConfig {
            path: path.into(),
            ..Default::default()
        };
        Self::new(config)
    }

    /// 读取 MEMORY.md 文件
    ///
    /// # Errors
    ///
    /// Returns `ClawError` if the file cannot be read or parsed.
    pub fn read(&self) -> Result<MemoryMdContent, ClawError> {
        debug!("Reading MEMORY.md from {:?}", self.config.path);

        if !self.config.path.exists() {
            info!("MEMORY.md not found, returning default content");
            return Ok(MemoryMdContent::default());
        }

        let content =
            fs::read_to_string(&self.config.path).map_err(|e| ClawError::Io(e.to_string()))?;
        MemoryMdContent::from_markdown(&content)
    }

    /// 写入 MEMORY.md 文件
    ///
    /// # Errors
    ///
    /// Returns `ClawError` if the file cannot be written.
    pub fn write(&self, content: &MemoryMdContent) -> Result<(), ClawError> {
        debug!("Writing MEMORY.md to {:?}", self.config.path);

        // 确保父目录存在
        if let Some(parent) = self.config.path.parent()
            && !parent.exists()
        {
            fs::create_dir_all(parent).map_err(|e| ClawError::Io(e.to_string()))?;
        }

        let markdown = content.to_markdown();
        self.atomic_write(&markdown)?;

        info!("MEMORY.md written successfully");
        Ok(())
    }

    /// 原子写入：先写入临时文件，再通过 rename 覆盖目标文件
    ///
    /// 这保证了写入过程的原子性，避免并发写入导致文件损坏。
    fn atomic_write(&self, content: &str) -> Result<(), ClawError> {
        // 临时文件路径：使用唯一后缀避免并发写入冲突
        // 在同一目录下创建，确保同一文件系统以支持原子 rename
        let unique_id = uuid::Uuid::new_v4().as_simple().to_string();
        let file_name = self
            .config
            .path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy();
        let tmp_path = self
            .config
            .path
            .with_file_name(format!("{file_name}.{unique_id}.tmp"));

        // 写入临时文件
        let mut tmp_file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&tmp_path)
            .map_err(|e| ClawError::Io(e.to_string()))?;

        tmp_file
            .write_all(content.as_bytes())
            .map_err(|e| ClawError::Io(e.to_string()))?;

        tmp_file.flush().map_err(|e| ClawError::Io(e.to_string()))?;

        // 显式关闭文件后再 rename（Windows 要求文件句柄关闭）
        drop(tmp_file);

        // 原子 rename 覆盖目标文件
        // Unix: rename 是原子操作，可直接覆盖已有文件
        // Windows: rename 会替换已有文件（MOVEFILE_REPLACE_EXISTING）
        if let Err(e) = fs::rename(&tmp_path, &self.config.path) {
            // rename 失败时清理临时文件
            let _ = fs::remove_file(&tmp_path);
            return Err(ClawError::Io(format!("Atomic rename failed: {e}")));
        }

        Ok(())
    }

    /// 追加内容到指定段落
    ///
    /// # Errors
    ///
    /// Returns `ClawError` if the file cannot be read or written.
    pub fn append(&self, section: &MemorySection, lines: Vec<String>) -> Result<(), ClawError> {
        debug!("Appending to section {:?}: {} lines", section, lines.len());

        let mut content = self.read()?;
        content.append_to_section(section, lines);

        // 自动压缩检查
        if self.config.auto_compress
            && let Some(short_term) = content.get_section(&MemorySection::ShortTerm)
            && short_term.len() > self.config.max_short_term_lines
        {
            info!("Auto-compressing short-term memory");
            let compressed = self.compress_short_term(short_term);
            content.clear_section(&MemorySection::ShortTerm);
            content.append_to_section(&MemorySection::ShortTerm, compressed);
        }

        self.write(&content)
    }

    /// 压缩短期记忆
    ///
    /// # Errors
    ///
    /// Returns `ClawError` if the file cannot be read or written.
    pub fn compress(&self) -> Result<MemoryMdContent, ClawError> {
        debug!("Compressing MEMORY.md");

        let mut content = self.read()?;

        if let Some(short_term) = content.get_section(&MemorySection::ShortTerm)
            && short_term.len() > self.config.max_short_term_lines
        {
            let compressed = self.compress_short_term(short_term);
            content.clear_section(&MemorySection::ShortTerm);
            content.append_to_section(&MemorySection::ShortTerm, compressed);
            self.write(&content)?;
        }

        Ok(content)
    }

    /// 压缩短期记忆内容
    fn compress_short_term(&self, lines: &[String]) -> Vec<String> {
        let max_lines = self.config.max_short_term_lines;
        if lines.len() <= max_lines {
            return lines.to_vec();
        }

        // 保留最近的条目
        let keep_count = max_lines / 2;
        let mut compressed = Vec::new();

        // 添加压缩标记
        compressed.push(format!(
            "- [压缩于 {}] 保留最近 {} 条记录",
            Local::now().format("%Y-%m-%d %H:%M:%S"),
            keep_count
        ));

        // 保留最后的条目
        let start = lines.len().saturating_sub(keep_count);
        compressed.extend_from_slice(&lines[start..]);

        compressed
    }

    /// 备份 MEMORY.md 文件
    ///
    /// # Errors
    ///
    /// Returns `ClawError` if the source file does not exist or cannot be copied.
    pub fn backup(&self) -> Result<PathBuf, ClawError> {
        debug!("Backing up MEMORY.md");

        if !self.config.path.exists() {
            return Err(ClawError::Internal("MEMORY.md does not exist".to_string()));
        }

        let backup_dir = self
            .config
            .backup_dir
            .clone()
            .unwrap_or_else(|| PathBuf::from(".memory_backups"));

        // 创建备份目录
        if !backup_dir.exists() {
            fs::create_dir_all(&backup_dir).map_err(|e| ClawError::Io(e.to_string()))?;
        }

        // 生成备份文件名（含毫秒避免冲突）
        let now = Local::now();
        let timestamp = now.format("%Y%m%d_%H%M%S");
        let millis = now.timestamp_subsec_millis();
        let backup_filename = format!("MEMORY_{timestamp}_{millis:03}.md");
        let backup_path = backup_dir.join(backup_filename);

        // 复制文件
        fs::copy(&self.config.path, &backup_path).map_err(|e| ClawError::Io(e.to_string()))?;

        info!("MEMORY.md backed up to {:?}", backup_path);
        Ok(backup_path)
    }

    /// 从备份恢复
    ///
    /// # Errors
    ///
    /// Returns `ClawError` if the backup file does not exist or cannot be copied.
    pub fn restore(&self, backup_path: &Path) -> Result<(), ClawError> {
        debug!("Restoring MEMORY.md from {:?}", backup_path);

        if !backup_path.exists() {
            return Err(ClawError::Internal(format!(
                "Backup file not found: {}",
                backup_path.display()
            )));
        }

        fs::copy(backup_path, &self.config.path).map_err(|e| ClawError::Io(e.to_string()))?;
        info!("MEMORY.md restored from {:?}", backup_path);
        Ok(())
    }

    /// 获取备份列表
    ///
    /// # Errors
    ///
    /// Returns `ClawError` if the backup directory cannot be read.
    pub fn list_backups(&self) -> Result<Vec<PathBuf>, ClawError> {
        let backup_dir = self
            .config
            .backup_dir
            .clone()
            .unwrap_or_else(|| PathBuf::from(".memory_backups"));

        if !backup_dir.exists() {
            return Ok(Vec::new());
        }

        let mut backups: Vec<PathBuf> = fs::read_dir(&backup_dir)
            .map_err(|e| ClawError::Io(e.to_string()))?
            .filter_map(Result::ok)
            .filter(|entry| {
                entry.file_name().to_string_lossy().starts_with("MEMORY_")
                    && entry.file_name().to_string_lossy().ends_with(".md")
            })
            .map(|entry| entry.path())
            .collect();

        // 按修改时间排序 (最新的在前)
        backups.sort_by(|a, b| {
            let a_meta = fs::metadata(a).ok();
            let b_meta = fs::metadata(b).ok();
            match (a_meta, b_meta) {
                (Some(a_meta), Some(b_meta)) => b_meta
                    .modified()
                    .unwrap_or(std::time::SystemTime::UNIX_EPOCH)
                    .cmp(
                        &a_meta
                            .modified()
                            .unwrap_or(std::time::SystemTime::UNIX_EPOCH),
                    ),
                _ => std::cmp::Ordering::Equal,
            }
        });

        Ok(backups)
    }

    /// 清理旧备份
    ///
    /// # Errors
    ///
    /// Returns `ClawError` if backups cannot be read or deleted.
    pub fn cleanup_backups(&self, keep_count: usize) -> Result<usize, ClawError> {
        let backups = self.list_backups()?;
        let mut removed = 0;

        if backups.len() > keep_count {
            for backup in &backups[keep_count..] {
                if fs::remove_file(backup).is_ok() {
                    removed += 1;
                    debug!("Removed old backup: {:?}", backup);
                }
            }
        }

        info!("Cleaned up {} old backups", removed);
        Ok(removed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    fn setup() -> (TempDir, PathBuf) {
        let temp_dir = TempDir::new().unwrap();
        let memory_path = temp_dir.path().join("MEMORY.md");
        (temp_dir, memory_path)
    }

    #[test]
    fn test_default_content() {
        let content = MemoryMdContent::default();
        assert_eq!(content.title, "Memory");
        assert_eq!(content.sections.len(), 3);
        assert_eq!(content.sections[0].0, MemorySection::ShortTerm);
        assert_eq!(content.sections[1].0, MemorySection::LongTerm);
        assert_eq!(content.sections[2].0, MemorySection::Facts);
    }

    #[test]
    fn test_markdown_serialization() {
        let mut content = MemoryMdContent::default();
        content.append_to_section(
            &MemorySection::ShortTerm,
            vec![
                "- 今天学习了 Rust".to_string(),
                "- 完成了项目初始化".to_string(),
            ],
        );
        content.append_to_section(
            &MemorySection::Facts,
            vec!["- Rust 是系统编程语言".to_string()],
        );

        let markdown = content.to_markdown();
        assert!(markdown.contains("# Memory"));
        assert!(markdown.contains("## Short-term"));
        assert!(markdown.contains("- 今天学习了 Rust"));
        assert!(markdown.contains("## Facts"));
        assert!(markdown.contains("- Rust 是系统编程语言"));
    }

    #[test]
    fn test_markdown_deserialization() {
        let markdown = r#"# Memory

## Short-term
- 今天学习了 Rust
- 完成了项目初始化

## Long-term

## Facts
- Rust 是系统编程语言
"#;

        let content = MemoryMdContent::from_markdown(markdown).unwrap();
        assert_eq!(content.title, "Memory");
        assert_eq!(content.sections.len(), 3);

        let short_term = content.get_section(&MemorySection::ShortTerm).unwrap();
        assert_eq!(short_term.len(), 2);
        assert_eq!(short_term[0], "- 今天学习了 Rust");

        let facts = content.get_section(&MemorySection::Facts).unwrap();
        assert_eq!(facts.len(), 1);
    }

    #[test]
    fn test_read_nonexistent() {
        let (_temp_dir, memory_path) = setup();
        let manager = MemoryMdManager::with_path(memory_path);

        let content = manager.read().unwrap();
        assert_eq!(content.title, "Memory");
        assert_eq!(content.sections.len(), 3);
    }

    #[test]
    fn test_write_and_read() {
        let (_temp_dir, memory_path) = setup();
        let manager = MemoryMdManager::with_path(memory_path);

        let mut content = MemoryMdContent::default();
        content.append_to_section(
            &MemorySection::ShortTerm,
            vec!["- 测试条目 1".to_string(), "- 测试条目 2".to_string()],
        );

        manager.write(&content).unwrap();
        let read_content = manager.read().unwrap();

        assert_eq!(read_content.title, "Memory");
        let short_term = read_content.get_section(&MemorySection::ShortTerm).unwrap();
        assert_eq!(short_term.len(), 2);
    }

    #[test]
    fn test_append() {
        let (_temp_dir, memory_path) = setup();
        let manager = MemoryMdManager::with_path(memory_path);

        // 初始写入
        let content = MemoryMdContent::default();
        manager.write(&content).unwrap();

        // 追加内容
        manager
            .append(&MemorySection::ShortTerm, vec!["- 第一条".to_string()])
            .unwrap();

        manager
            .append(&MemorySection::ShortTerm, vec!["- 第二条".to_string()])
            .unwrap();

        let read_content = manager.read().unwrap();
        let short_term = read_content.get_section(&MemorySection::ShortTerm).unwrap();
        assert_eq!(short_term.len(), 2);
    }

    #[test]
    fn test_compress() {
        let (_temp_dir, memory_path) = setup();
        let config = MemoryMdConfig {
            path: memory_path,
            max_short_term_lines: 5,
            auto_compress: false,
            ..Default::default()
        };
        let manager = MemoryMdManager::new(config);

        // 写入超过限制的内容
        let mut content = MemoryMdContent::default();
        let lines: Vec<String> = (0..10).map(|i| format!("- 条目 {}", i)).collect();
        content.append_to_section(&MemorySection::ShortTerm, lines);
        manager.write(&content).unwrap();

        // 压缩
        let compressed = manager.compress().unwrap();
        let short_term = compressed.get_section(&MemorySection::ShortTerm).unwrap();

        // 应该被压缩到 <= max_short_term_lines
        assert!(short_term.len() <= 5);
        assert!(short_term[0].contains("压缩于"));
    }

    #[test]
    fn test_auto_compress() {
        let (_temp_dir, memory_path) = setup();
        let config = MemoryMdConfig {
            path: memory_path,
            max_short_term_lines: 5,
            auto_compress: true,
            ..Default::default()
        };
        let manager = MemoryMdManager::new(config);

        // 写入初始内容
        let content = MemoryMdContent::default();
        manager.write(&content).unwrap();

        // 追加超过限制的内容
        for i in 0..10 {
            manager
                .append(
                    &MemorySection::ShortTerm,
                    vec![format!("- 自动压缩条目 {}", i)],
                )
                .unwrap();
        }

        let read_content = manager.read().unwrap();
        let short_term = read_content.get_section(&MemorySection::ShortTerm).unwrap();

        // 应该被自动压缩
        assert!(short_term.len() <= 5);
    }

    #[test]
    fn test_backup_and_restore() {
        let (temp_dir, memory_path) = setup();
        let backup_dir = temp_dir.path().join("backups");
        let config = MemoryMdConfig {
            path: memory_path.clone(),
            backup_dir: Some(backup_dir.clone()),
            ..Default::default()
        };
        let manager = MemoryMdManager::new(config);

        // 写入内容
        let mut content = MemoryMdContent::default();
        content.append_to_section(&MemorySection::ShortTerm, vec!["- 原始内容".to_string()]);
        manager.write(&content).unwrap();

        // 备份
        let backup_path = manager.backup().unwrap();
        assert!(backup_path.exists());

        // 修改原始内容
        let mut new_content = MemoryMdContent::default();
        new_content.append_to_section(&MemorySection::ShortTerm, vec!["- 新内容".to_string()]);
        manager.write(&new_content).unwrap();

        // 验证内容已更改
        let read_content = manager.read().unwrap();
        let short_term = read_content.get_section(&MemorySection::ShortTerm).unwrap();
        assert_eq!(short_term[0], "- 新内容");

        // 恢复备份
        manager.restore(&backup_path).unwrap();

        // 验证内容已恢复
        let restored_content = manager.read().unwrap();
        let short_term = restored_content
            .get_section(&MemorySection::ShortTerm)
            .unwrap();
        assert_eq!(short_term[0], "- 原始内容");
    }

    #[test]
    fn test_list_backups() {
        let (temp_dir, memory_path) = setup();
        let backup_dir = temp_dir.path().join("backups");
        let config = MemoryMdConfig {
            path: memory_path,
            backup_dir: Some(backup_dir),
            ..Default::default()
        };
        let manager = MemoryMdManager::new(config);

        // 写入初始内容
        let content = MemoryMdContent::default();
        manager.write(&content).unwrap();

        // 创建多个备份
        manager.backup().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(100));
        manager.backup().unwrap();

        let backups = manager.list_backups().unwrap();
        assert_eq!(backups.len(), 2);
    }

    #[test]
    fn test_cleanup_backups() {
        let (temp_dir, memory_path) = setup();
        let backup_dir = temp_dir.path().join("backups");
        let config = MemoryMdConfig {
            path: memory_path,
            backup_dir: Some(backup_dir),
            ..Default::default()
        };
        let manager = MemoryMdManager::new(config);

        // 写入初始内容
        let content = MemoryMdContent::default();
        manager.write(&content).unwrap();

        // 创建多个备份
        for _ in 0..5 {
            manager.backup().unwrap();
            std::thread::sleep(std::time::Duration::from_millis(50));
        }

        let backups = manager.list_backups().unwrap();
        assert_eq!(backups.len(), 5);

        // 清理，只保留 2 个
        let removed = manager.cleanup_backups(2).unwrap();
        assert_eq!(removed, 3);

        let backups = manager.list_backups().unwrap();
        assert_eq!(backups.len(), 2);
    }

    #[test]
    fn test_custom_section() {
        let markdown = r#"# Memory

## Short-term
- 短期记忆

## Long-term

## Facts

## Custom Section
- 自定义内容
"#;

        let content = MemoryMdContent::from_markdown(markdown).unwrap();
        assert_eq!(content.sections.len(), 4);

        let custom = content
            .get_section(&MemorySection::Custom("Custom Section".to_string()))
            .unwrap();
        assert_eq!(custom.len(), 1);
        assert_eq!(custom[0], "- 自定义内容");
    }

    #[test]
    fn test_empty_file() {
        let (_temp_dir, memory_path) = setup();
        fs::write(&memory_path, "").unwrap();

        let manager = MemoryMdManager::with_path(memory_path);
        let content = manager.read().unwrap();

        // 空文件应该返回默认内容
        assert_eq!(content.title, "Memory");
    }

    #[test]
    fn test_version_header_roundtrip() {
        let mut content = MemoryMdContent::default();
        content.append_to_section(&MemorySection::ShortTerm, vec!["- 版本测试".to_string()]);

        let markdown = content.to_markdown();
        assert!(
            markdown.starts_with("<!-- memory_format_version:"),
            "Markdown 应该以版本注释开头"
        );

        // 解析带版本头的 markdown
        let parsed = MemoryMdContent::from_markdown(&markdown).unwrap();
        assert_eq!(parsed.title, "Memory");
        let short_term = parsed.get_section(&MemorySection::ShortTerm).unwrap();
        assert_eq!(short_term.len(), 1);
        assert_eq!(short_term[0], "- 版本测试");
    }

    #[test]
    fn test_backward_compat_no_version_header() {
        // 测试没有版本头的旧格式可以正常解析
        let markdown = "# Memory\n\n## Short-term\n- old entry\n";
        let content = MemoryMdContent::from_markdown(markdown).unwrap();
        assert_eq!(content.title, "Memory");
        let short_term = content.get_section(&MemorySection::ShortTerm).unwrap();
        assert_eq!(short_term.len(), 1);
        assert_eq!(short_term[0], "- old entry");
    }

    #[test]
    fn test_concurrent_append() {
        let (_temp_dir, memory_path) = setup();
        let manager = std::sync::Arc::new(MemoryMdManager::with_path(memory_path));

        // 先写入初始内容
        let content = MemoryMdContent::default();
        manager.write(&content).unwrap();

        let num_threads = 8;
        let entries_per_thread = 20;
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(num_threads));

        let handles: Vec<_> = (0..num_threads)
            .map(|t| {
                let mgr = manager.clone();
                let barrier = barrier.clone();
                std::thread::spawn(move || {
                    barrier.wait();
                    for i in 0..entries_per_thread {
                        let line = format!("- thread-{t}-entry-{i}");
                        // 并发写入可能丢失条目（read-modify-write 竞态），但不应损坏文件
                        let _ = mgr.append(&MemorySection::ShortTerm, vec![line]);
                    }
                })
            })
            .collect();

        for h in handles {
            h.join().unwrap();
        }

        // 关键验证：文件未损坏，可以正常解析
        let content = manager.read().unwrap();
        let short_term = content.get_section(&MemorySection::ShortTerm).unwrap();

        // 文件应至少包含部分条目（不是空的）
        assert!(!short_term.is_empty(), "并发写入后文件不应为空");

        // 所有条目格式应正确（以 '- ' 开头）
        for entry in short_term {
            assert!(entry.starts_with("- thread-"), "条目格式异常: {entry}");
        }

        // 验证文件可以被序列化和反序列化（完整性检查）
        let markdown = content.to_markdown();
        let reparsed = MemoryMdContent::from_markdown(&markdown).unwrap();
        let reparsed_st = reparsed.get_section(&MemorySection::ShortTerm).unwrap();
        assert_eq!(
            short_term.len(),
            reparsed_st.len(),
            "序列化/反序列化后条目数应一致"
        );
    }
}
