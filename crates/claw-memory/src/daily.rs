//! 每日记忆管理：memory/YYYY-MM-DD.md 格式
//!
//! 管理基于日期的记忆文件，支持创建、读取、追加、列出和清理过期记忆。

use std::fs;
use std::path::{Path, PathBuf};

use chrono::{NaiveDate, Utc};
use claw_api::{ClawError, Result};

/// 每日记忆文件的默认保留天数
const DEFAULT_RETENTION_DAYS: u64 = 30;

/// 记忆文件中的默认章节
const SECTIONS: &[&str] = &["Conversations", "Tasks", "Learnings"];

/// 每日记忆管理器
///
/// 管理 `memory/YYYY-MM-DD.md` 格式的每日记忆文件。
/// 支持创建、读取、追加、列出和清理过期记忆。
pub struct DailyMemoryManager {
    /// 记忆文件存储的基础目录
    base_dir: PathBuf,
    /// 过期记忆保留天数
    retention_days: u64,
}

impl DailyMemoryManager {
    /// 创建新的 `DailyMemoryManager` 实例
    ///
    /// # 参数
    /// - `base_dir`: 记忆文件存储的基础目录
    ///
    /// # 示例
    /// ```rust
    /// use claw_memory::daily::DailyMemoryManager;
    ///
    /// let manager = DailyMemoryManager::new("memory");
    /// ```
    pub fn new(base_dir: impl AsRef<Path>) -> Self {
        Self {
            base_dir: base_dir.as_ref().to_path_buf(),
            retention_days: DEFAULT_RETENTION_DAYS,
        }
    }

    /// 创建带有自定义保留天数的 `DailyMemoryManager` 实例
    ///
    /// # 参数
    /// - `base_dir`: 记忆文件存储的基础目录
    /// - `retention_days`: 过期记忆保留天数
    pub fn with_retention(base_dir: impl AsRef<Path>, retention_days: u64) -> Self {
        Self {
            base_dir: base_dir.as_ref().to_path_buf(),
            retention_days,
        }
    }

    /// 获取指定日期的记忆文件路径
    fn file_path(&self, date: NaiveDate) -> PathBuf {
        self.base_dir
            .join(format!("{}.md", date.format("%Y-%m-%d")))
    }

    /// 创建今日记忆文件
    ///
    /// 如果文件已存在，则不覆盖。返回文件路径。
    ///
    /// # 返回
    /// 创建或已存在的记忆文件路径
    ///
    /// # Errors
    ///
    /// Returns an error if the directory or file cannot be created.
    pub fn create(&self) -> Result<PathBuf> {
        let today = Utc::now().date_naive();
        self.create_for_date(today)
    }

    /// 为指定日期创建记忆文件
    ///
    /// 如果文件已存在，则不覆盖。返回文件路径。
    ///
    /// # 参数
    /// - `date`: 目标日期
    ///
    /// # 返回
    /// 创建或已存在的记忆文件路径
    ///
    /// # Errors
    ///
    /// Returns an error if the directory cannot be created or the file cannot be written.
    pub fn create_for_date(&self, date: NaiveDate) -> Result<PathBuf> {
        let path = self.file_path(date);

        // 确保基础目录存在
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| ClawError::Io(format!("无法创建目录: {}: {e}", parent.display())))?;
        }

        // 仅在文件不存在时创建
        if !path.exists() {
            let content = format_template(date);
            fs::write(&path, &content)
                .map_err(|e| ClawError::Io(format!("无法创建记忆文件: {}: {e}", path.display())))?;
        }

        Ok(path)
    }

    /// 读取指定日期的记忆内容
    ///
    /// # 参数
    /// - `date`: 目标日期
    ///
    /// # 返回
    /// 记忆文件内容，如果文件不存在则返回 None
    ///
    /// # Errors
    ///
    /// Returns an error if the file exists but cannot be read.
    pub fn read(&self, date: NaiveDate) -> Result<Option<String>> {
        let path = self.file_path(date);

        if !path.exists() {
            return Ok(None);
        }

        let content = fs::read_to_string(&path)
            .map_err(|e| ClawError::Io(format!("无法读取记忆文件: {}: {e}", path.display())))?;

        Ok(Some(content))
    }

    /// 读取今日记忆内容
    ///
    /// # 返回
    /// 今日记忆文件内容，如果文件不存在则返回 None
    ///
    /// # Errors
    ///
    /// Returns an error if the file exists but cannot be read.
    pub fn read_today(&self) -> Result<Option<String>> {
        let today = Utc::now().date_naive();
        self.read(today)
    }

    /// 追加内容到指定日期的记忆文件
    ///
    /// 如果文件不存在，会先创建。内容将追加到文件末尾。
    ///
    /// # 参数
    /// - `date`: 目标日期
    /// - `section`: 章节名称（如 "Conversations"、"Tasks"、"Learnings"）
    /// - `content`: 要追加的内容
    ///
    /// # Errors
    ///
    /// Returns an error if the file cannot be read or written.
    pub fn append(&self, date: NaiveDate, section: &str, content: &str) -> Result<()> {
        let path = self.file_path(date);

        // 确保文件存在
        if !path.exists() {
            self.create_for_date(date)?;
        }

        let mut file_content = fs::read_to_string(&path)
            .map_err(|e| ClawError::Io(format!("无法读取记忆文件: {}: {e}", path.display())))?;

        // 查找章节位置
        let section_header = format!("## {section}");
        let insert_pos = if let Some(pos) = file_content.find(&section_header) {
            // 找到章节，查找章节内容的末尾位置（下一个 ## 标题或文件末尾）
            let after_header_start = pos + section_header.len();
            let after_header = &file_content[after_header_start..];

            // 查找下一个章节标题
            match after_header.find("\n## ") {
                Some(next_section_offset) => {
                    // 在下一个章节标题之前插入（保留标题前的换行）
                    after_header_start + next_section_offset + 1
                }
                None => {
                    // 没有更多章节，在文件末尾插入
                    file_content.len()
                }
            }
        } else {
            // 章节不存在，在文件末尾添加
            if !file_content.ends_with('\n') {
                file_content.push('\n');
            }
            file_content.push_str("\n## ");
            file_content.push_str(section);
            file_content.push('\n');
            file_content.len()
        };

        // 格式化要追加的内容
        let formatted = if content.starts_with("- ") || content.starts_with("* ") {
            format!("{content}\n")
        } else {
            format!("- {content}\n")
        };

        // 插入内容
        file_content.insert_str(insert_pos, &formatted);

        fs::write(&path, &file_content)
            .map_err(|e| ClawError::Io(format!("无法写入记忆文件: {}: {e}", path.display())))?;

        Ok(())
    }

    /// 追加内容到今日记忆文件
    ///
    /// # 参数
    /// - `section`: 章节名称
    /// - `content`: 要追加的内容
    ///
    /// # Errors
    ///
    /// Returns an error if the file cannot be read or written.
    pub fn append_today(&self, section: &str, content: &str) -> Result<()> {
        let today = Utc::now().date_naive();
        self.append(today, section, content)
    }

    /// 列出所有记忆文件的日期
    ///
    /// # 返回
    /// 按日期排序的记忆文件日期列表
    ///
    /// # Errors
    ///
    /// Returns an error if the base directory cannot be read.
    pub fn list(&self) -> Result<Vec<NaiveDate>> {
        let mut dates = Vec::new();

        if !self.base_dir.exists() {
            return Ok(dates);
        }

        let entries = fs::read_dir(&self.base_dir).map_err(|e| {
            ClawError::Io(format!("无法读取目录: {}: {e}", self.base_dir.display()))
        })?;

        for entry in entries {
            let entry = entry.map_err(|e| ClawError::Io(format!("读取目录条目失败: {e}")))?;
            let path = entry.path();

            // 只处理 .md 文件
            if path.extension().is_none_or(|ext| ext != "md") {
                continue;
            }

            // 解析文件名为日期
            if let Some(stem) = path.file_stem()
                && let Some(name) = stem.to_str()
                && let Ok(date) = NaiveDate::parse_from_str(name, "%Y-%m-%d")
            {
                dates.push(date);
            }
        }

        dates.sort();
        Ok(dates)
    }

    /// 清理过期记忆文件
    ///
    /// 删除超过保留天数的记忆文件。
    ///
    /// # 返回
    /// 删除的文件数量
    ///
    /// # Errors
    ///
    /// Returns an error if files cannot be deleted or the directory cannot be read.
    pub fn cleanup(&self) -> Result<usize> {
        let today = Utc::now().date_naive();
        let cutoff =
            today - chrono::Duration::days(i64::try_from(self.retention_days).unwrap_or(i64::MAX));
        let dates = self.list()?;
        let mut removed = 0;

        for date in dates {
            if date < cutoff {
                let path = self.file_path(date);
                fs::remove_file(&path).map_err(|e| {
                    ClawError::Io(format!("无法删除过期记忆文件: {}: {e}", path.display()))
                })?;
                removed += 1;
            }
        }

        Ok(removed)
    }

    /// 获取保留天数
    #[must_use]
    pub fn retention_days(&self) -> u64 {
        self.retention_days
    }

    /// 获取基础目录
    #[must_use]
    pub fn base_dir(&self) -> &Path {
        &self.base_dir
    }
}

/// 格式化记忆文件模板
fn format_template(date: NaiveDate) -> String {
    let mut content = format!("# {}\n", date.format("%Y-%m-%d"));

    for section in SECTIONS {
        content.push_str("\n## ");
        content.push_str(section);
        content.push_str("\n\n");
    }

    content
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    fn setup_manager() -> (DailyMemoryManager, TempDir) {
        let tmp_dir = TempDir::new().expect("无法创建临时目录");
        let manager = DailyMemoryManager::new(tmp_dir.path());
        (manager, tmp_dir)
    }

    #[test]
    fn test_create_daily_file() {
        let (manager, _tmp) = setup_manager();
        let path = manager.create().unwrap();

        assert!(path.exists());
        let content = fs::read_to_string(&path).unwrap();
        let today = Utc::now().date_naive();
        assert!(content.contains(&today.format("%Y-%m-%d").to_string()));
        assert!(content.contains("## Conversations"));
        assert!(content.contains("## Tasks"));
        assert!(content.contains("## Learnings"));
    }

    #[test]
    fn test_create_for_specific_date() {
        let (manager, _tmp) = setup_manager();
        let date = NaiveDate::from_ymd_opt(2026, 5, 29).unwrap();

        let path = manager.create_for_date(date).unwrap();
        assert!(path.exists());
        assert!(path.to_str().unwrap().contains("2026-05-29"));
    }

    #[test]
    fn test_create_idempotent() {
        let (manager, _tmp) = setup_manager();

        let path1 = manager.create().unwrap();
        let content1 = fs::read_to_string(&path1).unwrap();

        let path2 = manager.create().unwrap();
        let content2 = fs::read_to_string(&path2).unwrap();

        assert_eq!(path1, path2);
        assert_eq!(content1, content2);
    }

    #[test]
    fn test_read_existing() {
        let (manager, _tmp) = setup_manager();
        let date = NaiveDate::from_ymd_opt(2026, 5, 29).unwrap();

        manager.create_for_date(date).unwrap();
        let content = manager.read(date).unwrap();

        assert!(content.is_some());
        assert!(content.unwrap().contains("2026-05-29"));
    }

    #[test]
    fn test_read_nonexistent() {
        let (manager, _tmp) = setup_manager();
        let date = NaiveDate::from_ymd_opt(2026, 1, 1).unwrap();

        let content = manager.read(date).unwrap();
        assert!(content.is_none());
    }

    #[test]
    fn test_append_to_section() {
        let (manager, _tmp) = setup_manager();
        let date = NaiveDate::from_ymd_opt(2026, 5, 29).unwrap();

        manager.create_for_date(date).unwrap();
        manager
            .append(date, "Tasks", "完成了每日记忆管理模块")
            .unwrap();

        let content = manager.read(date).unwrap().unwrap();
        assert!(content.contains("- 完成了每日记忆管理模块"));
    }

    #[test]
    fn test_append_creates_file_if_missing() {
        let (manager, _tmp) = setup_manager();
        let date = NaiveDate::from_ymd_opt(2026, 5, 29).unwrap();

        manager.append(date, "Tasks", "自动创建文件").unwrap();

        let content = manager.read(date).unwrap().unwrap();
        assert!(content.contains("- 自动创建文件"));
    }

    #[test]
    fn test_append_creates_section_if_missing() {
        let (manager, _tmp) = setup_manager();
        let date = NaiveDate::from_ymd_opt(2026, 5, 29).unwrap();

        manager.create_for_date(date).unwrap();
        manager.append(date, "CustomSection", "自定义内容").unwrap();

        let content = manager.read(date).unwrap().unwrap();
        assert!(content.contains("## CustomSection"));
        assert!(content.contains("- 自定义内容"));
    }

    #[test]
    fn test_list_dates() {
        let (manager, _tmp) = setup_manager();

        let date1 = NaiveDate::from_ymd_opt(2026, 5, 27).unwrap();
        let date2 = NaiveDate::from_ymd_opt(2026, 5, 28).unwrap();
        let date3 = NaiveDate::from_ymd_opt(2026, 5, 29).unwrap();

        manager.create_for_date(date1).unwrap();
        manager.create_for_date(date2).unwrap();
        manager.create_for_date(date3).unwrap();

        let dates = manager.list().unwrap();
        assert_eq!(dates.len(), 3);
        assert_eq!(dates[0], date1);
        assert_eq!(dates[1], date2);
        assert_eq!(dates[2], date3);
    }

    #[test]
    fn test_list_empty() {
        let (manager, _tmp) = setup_manager();
        let dates = manager.list().unwrap();
        assert!(dates.is_empty());
    }

    #[test]
    fn test_cleanup_removes_old_files() {
        let (manager, _tmp) = setup_manager();

        // 创建一些旧的记忆文件
        let old_date1 = NaiveDate::from_ymd_opt(2026, 4, 1).unwrap();
        let old_date2 = NaiveDate::from_ymd_opt(2026, 4, 15).unwrap();
        let recent_date = Utc::now().date_naive();

        manager.create_for_date(old_date1).unwrap();
        manager.create_for_date(old_date2).unwrap();
        manager.create_for_date(recent_date).unwrap();

        let removed = manager.cleanup().unwrap();

        // 应该删除旧文件
        assert_eq!(removed, 2);

        // 近期文件应该保留
        let remaining = manager.list().unwrap();
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0], recent_date);
    }

    #[test]
    fn test_cleanup_custom_retention() {
        let tmp_dir = TempDir::new().expect("无法创建临时目录");
        let manager = DailyMemoryManager::with_retention(tmp_dir.path(), 7);

        // 创建 10 天前的文件（应该被删除）
        let old_date = Utc::now().date_naive() - chrono::Duration::days(10);
        manager.create_for_date(old_date).unwrap();

        // 创建 5 天前的文件（应该保留）
        let recent_date = Utc::now().date_naive() - chrono::Duration::days(5);
        manager.create_for_date(recent_date).unwrap();

        let removed = manager.cleanup().unwrap();
        assert_eq!(removed, 1);

        let remaining = manager.list().unwrap();
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0], recent_date);
    }

    #[test]
    fn test_cleanup_no_files() {
        let (manager, _tmp) = setup_manager();
        let removed = manager.cleanup().unwrap();
        assert_eq!(removed, 0);
    }

    #[test]
    fn test_retention_days() {
        let (manager, _tmp) = setup_manager();
        assert_eq!(manager.retention_days(), 30);

        let tmp_dir = TempDir::new().expect("无法创建临时目录");
        let custom_manager = DailyMemoryManager::with_retention(tmp_dir.path(), 7);
        assert_eq!(custom_manager.retention_days(), 7);
    }

    #[test]
    fn test_base_dir() {
        let (manager, tmp) = setup_manager();
        assert_eq!(manager.base_dir(), tmp.path());
    }

    #[test]
    fn test_format_template() {
        let date = NaiveDate::from_ymd_opt(2026, 5, 29).unwrap();
        let template = format_template(date);

        assert!(template.contains("# 2026-05-29"));
        assert!(template.contains("## Conversations"));
        assert!(template.contains("## Tasks"));
        assert!(template.contains("## Learnings"));
    }

    #[test]
    fn test_read_today() {
        let (manager, _tmp) = setup_manager();
        manager.create().unwrap();

        let content = manager.read_today().unwrap();
        assert!(content.is_some());

        let today = Utc::now().date_naive();
        assert!(
            content
                .unwrap()
                .contains(&today.format("%Y-%m-%d").to_string())
        );
    }

    #[test]
    fn test_append_today() {
        let (manager, _tmp) = setup_manager();
        manager.create().unwrap();

        manager.append_today("Tasks", "今日任务").unwrap();

        let content = manager.read_today().unwrap().unwrap();
        assert!(content.contains("- 今日任务"));
    }

    #[test]
    fn test_multiple_appends() {
        let (manager, _tmp) = setup_manager();
        let date = NaiveDate::from_ymd_opt(2026, 5, 29).unwrap();

        manager.create_for_date(date).unwrap();
        manager.append(date, "Tasks", "第一个任务").unwrap();
        manager.append(date, "Tasks", "第二个任务").unwrap();
        manager.append(date, "Learnings", "学到的知识").unwrap();

        let content = manager.read(date).unwrap().unwrap();
        assert!(content.contains("- 第一个任务"));
        assert!(content.contains("- 第二个任务"));
        assert!(content.contains("- 学到的知识"));
    }

    #[test]
    fn test_append_preserves_order() {
        let (manager, _tmp) = setup_manager();
        let date = NaiveDate::from_ymd_opt(2026, 5, 29).unwrap();

        manager.create_for_date(date).unwrap();
        manager.append(date, "Tasks", "任务一").unwrap();
        manager.append(date, "Tasks", "任务二").unwrap();
        manager.append(date, "Tasks", "任务三").unwrap();

        let content = manager.read(date).unwrap().unwrap();

        // 验证顺序正确：先追加的在前
        let pos1 = content.find("- 任务一").unwrap();
        let pos2 = content.find("- 任务二").unwrap();
        let pos3 = content.find("- 任务三").unwrap();
        assert!(pos1 < pos2, "任务一应该在任务二之前");
        assert!(pos2 < pos3, "任务二应该在任务三之前");
    }

    #[test]
    fn test_append_to_different_sections() {
        let (manager, _tmp) = setup_manager();
        let date = NaiveDate::from_ymd_opt(2026, 5, 29).unwrap();

        manager.create_for_date(date).unwrap();
        manager.append(date, "Tasks", "任务内容").unwrap();
        manager.append(date, "Learnings", "学习内容").unwrap();
        manager.append(date, "Conversations", "对话内容").unwrap();

        let content = manager.read(date).unwrap().unwrap();

        // 各 section 的内容应在正确位置
        let tasks_pos = content.find("- 任务内容").unwrap();
        let learnings_pos = content.find("- 学习内容").unwrap();
        let conv_pos = content.find("- 对话内容").unwrap();

        // Conversations section 在 Tasks 之前（模板顺序）
        assert!(conv_pos < tasks_pos, "Conversations 应在 Tasks 之前");
        // Tasks section 在 Learnings 之前（模板顺序）
        assert!(tasks_pos < learnings_pos, "Tasks 应在 Learnings 之前");
    }
}
