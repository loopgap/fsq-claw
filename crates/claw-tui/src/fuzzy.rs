#![allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap
)]
//! 模糊搜索引擎
//!
//! 提供高性能的模糊匹配功能，支持：
//! - 前缀匹配
//! - 子串匹配
//! - 首字母匹配
//! - 匹配分数计算
//! - 匹配位置高亮

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};

/// 匹配结果
#[derive(Debug, Clone, PartialEq)]
pub struct MatchResult {
    /// 匹配分数 (0.0 - 1.0)
    pub score: f64,
    /// 匹配位置索引
    pub indices: Vec<usize>,
    /// 匹配类型
    pub match_type: MatchType,
}

/// 匹配类型
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MatchType {
    /// 前缀匹配
    Prefix,
    /// 子串匹配
    Substring,
    /// 首字母匹配
    Acronym,
    /// 无匹配
    None,
}

/// 模糊匹配器
#[derive(Debug)]
pub struct FuzzyMatcher {
    /// 是否区分大小写
    case_sensitive: bool,
}

impl FuzzyMatcher {
    /// 创建新的模糊匹配器（不区分大小写）
    #[must_use]
    pub fn new() -> Self {
        Self {
            case_sensitive: false,
        }
    }

    /// 创建区分大小写的匹配器
    #[must_use]
    pub fn case_sensitive() -> Self {
        Self {
            case_sensitive: true,
        }
    }

    /// 匹配模式与文本
    #[must_use]
    pub fn match_pattern(&self, pattern: &str, text: &str) -> Option<MatchResult> {
        if pattern.is_empty() {
            return Some(MatchResult {
                score: 1.0,
                indices: Vec::new(),
                match_type: MatchType::Prefix,
            });
        }

        let pattern_lower = if self.case_sensitive {
            pattern.to_string()
        } else {
            pattern.to_lowercase()
        };
        let text_lower = if self.case_sensitive {
            text.to_string()
        } else {
            text.to_lowercase()
        };

        // 尝试前缀匹配
        if let Some(result) = self.match_prefix(&pattern_lower, &text_lower) {
            return Some(result);
        }

        // 尝试子串匹配
        if let Some(result) = self.match_substring(&pattern_lower, &text_lower) {
            return Some(result);
        }

        // 尝试首字母匹配
        if let Some(result) = self.match_acronym(&pattern_lower, &text_lower) {
            return Some(result);
        }

        // 尝试模糊匹配
        self.match_fuzzy(&pattern_lower, &text_lower)
    }

    /// 计算匹配分数
    #[must_use]
    pub fn score(&self, pattern: &str, text: &str) -> f64 {
        self.match_pattern(pattern, text).map_or(0.0, |r| r.score)
    }

    /// 高亮匹配位置
    #[must_use]
    pub fn highlight_matches<'a>(
        &self,
        pattern: &str,
        text: &'a str,
        highlight_color: Color,
    ) -> Line<'a> {
        if pattern.is_empty() {
            return Line::from(Span::raw(text.to_string()));
        }

        let match_result = self.match_pattern(pattern, text);
        match match_result {
            Some(result) => {
                let chars: Vec<char> = text.chars().collect();
                let mut spans = Vec::new();
                let mut current_start = 0;

                for &idx in &result.indices {
                    if idx > current_start {
                        // 添加未匹配部分
                        let unmatched: String = chars[current_start..idx].iter().collect();
                        spans.push(Span::raw(unmatched));
                    }
                    // 添加匹配字符（高亮）
                    if idx < chars.len() {
                        let matched_char = chars[idx].to_string();
                        spans.push(Span::styled(
                            matched_char,
                            Style::default()
                                .fg(highlight_color)
                                .add_modifier(Modifier::BOLD),
                        ));
                    }
                    current_start = idx + 1;
                }

                // 添加剩余未匹配部分
                if current_start < chars.len() {
                    let remaining: String = chars[current_start..].iter().collect();
                    spans.push(Span::raw(remaining));
                }

                Line::from(spans)
            }
            None => Line::from(Span::raw(text.to_string())),
        }
    }

    /// 前缀匹配
    fn match_prefix(&self, pattern: &str, text: &str) -> Option<MatchResult> {
        if text.starts_with(pattern) {
            let indices: Vec<usize> = (0..pattern.len()).collect();
            let score = 1.0 - (pattern.len() as f64 / text.len() as f64) * 0.1;
            Some(MatchResult {
                score: score.max(0.5),
                indices,
                match_type: MatchType::Prefix,
            })
        } else {
            None
        }
    }

    /// 子串匹配
    fn match_substring(&self, pattern: &str, text: &str) -> Option<MatchResult> {
        if let Some(pos) = text.find(pattern) {
            let indices: Vec<usize> = (pos..pos + pattern.len()).collect();
            // 子串越靠前分数越高
            let position_bonus = 1.0 - (pos as f64 / text.len() as f64) * 0.3;
            let length_bonus = 1.0 - (pattern.len() as f64 / text.len() as f64) * 0.2;
            let score = (position_bonus * length_bonus).max(0.3);
            Some(MatchResult {
                score,
                indices,
                match_type: MatchType::Substring,
            })
        } else {
            None
        }
    }

    /// 首字母匹配
    fn match_acronym(&self, pattern: &str, text: &str) -> Option<MatchResult> {
        let words: Vec<&str> = text.split(['-', '_', ' ']).collect();
        let mut pattern_chars = pattern.chars();
        let mut indices = Vec::new();
        let mut word_start_idx = 0;

        for word in &words {
            if word.is_empty() {
                word_start_idx += 1;
                continue;
            }

            if let Some(first_char) = word.chars().next()
                && let Some(pattern_char) = pattern_chars.clone().next()
                && first_char == pattern_char
            {
                indices.push(word_start_idx);
                pattern_chars.next();
            }
            word_start_idx += word.len() + 1; // +1 for separator
        }

        if pattern_chars.next().is_none() && !indices.is_empty() {
            let score = 0.7 - (indices.len() as f64 / text.len() as f64) * 0.2;
            Some(MatchResult {
                score: score.max(0.4),
                indices,
                match_type: MatchType::Acronym,
            })
        } else {
            None
        }
    }

    /// 模糊匹配（字符顺序匹配）
    fn match_fuzzy(&self, pattern: &str, text: &str) -> Option<MatchResult> {
        let mut pattern_chars = pattern.chars().peekable();
        let mut indices = Vec::new();
        let mut last_idx = 0;

        for (idx, ch) in text.chars().enumerate() {
            if let Some(&pattern_char) = pattern_chars.peek()
                && ch == pattern_char
            {
                indices.push(idx);
                pattern_chars.next();
                last_idx = idx;
            }
        }

        if pattern_chars.next().is_none() {
            // 所有 pattern 字符都匹配了
            let consecutive_bonus = self.calculate_consecutive_bonus(&indices, text.len());
            let position_bonus = 1.0 - (last_idx as f64 / text.len() as f64) * 0.3;
            let score = (consecutive_bonus * position_bonus).max(0.1);
            Some(MatchResult {
                score,
                indices,
                match_type: MatchType::Substring,
            })
        } else {
            None
        }
    }

    /// 计算连续匹配奖励
    fn calculate_consecutive_bonus(&self, indices: &[usize], text_len: usize) -> f64 {
        if indices.is_empty() {
            return 0.0;
        }

        let mut consecutive_count = 1;
        let mut max_consecutive = 1;

        for i in 1..indices.len() {
            if indices[i] == indices[i - 1] + 1 {
                consecutive_count += 1;
                max_consecutive = max_consecutive.max(consecutive_count);
            } else {
                consecutive_count = 1;
            }
        }

        0.5 + (f64::from(max_consecutive) / text_len as f64) * 0.5
    }
}

impl Default for FuzzyMatcher {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_prefix_match() {
        let matcher = FuzzyMatcher::new();
        let result = matcher.match_pattern("gpt", "gpt-4");
        assert!(result.is_some());
        let result = result.unwrap();
        assert_eq!(result.match_type, MatchType::Prefix);
        assert_eq!(result.indices, vec![0, 1, 2]);
        assert!(result.score > 0.5);
    }

    #[test]
    fn test_substring_match() {
        let matcher = FuzzyMatcher::new();
        let result = matcher.match_pattern("gpt", "chatgpt-4");
        assert!(result.is_some());
        let result = result.unwrap();
        assert_eq!(result.match_type, MatchType::Substring);
        assert_eq!(result.indices, vec![4, 5, 6]);
    }

    #[test]
    fn test_acronym_match() {
        let matcher = FuzzyMatcher::new();
        let result = matcher.match_pattern("gtm", "gpt-4-turbo-mini");
        assert!(result.is_some());
        let result = result.unwrap();
        assert_eq!(result.match_type, MatchType::Acronym);
    }

    #[test]
    fn test_fuzzy_match() {
        let matcher = FuzzyMatcher::new();
        let result = matcher.match_pattern("g4", "gpt-4");
        assert!(result.is_some());
        let result = result.unwrap();
        assert_eq!(result.indices, vec![0, 4]); // 'g' at 0, '4' at 4 (not 3, '-' is at 3)
    }

    #[test]
    fn test_case_insensitive() {
        let matcher = FuzzyMatcher::new();
        let result = matcher.match_pattern("GPT", "gpt-4");
        assert!(result.is_some());
        assert_eq!(result.unwrap().match_type, MatchType::Prefix);
    }

    #[test]
    fn test_case_sensitive() {
        let matcher = FuzzyMatcher::case_sensitive();
        let result = matcher.match_pattern("GPT", "gpt-4");
        assert!(result.is_none()); // Case sensitive: 'G' != 'g' so fuzzy match fails
    }

    #[test]
    fn test_empty_pattern() {
        let matcher = FuzzyMatcher::new();
        let result = matcher.match_pattern("", "anything");
        assert!(result.is_some());
        assert_eq!(result.unwrap().score, 1.0);
    }

    #[test]
    fn test_no_match() {
        let matcher = FuzzyMatcher::new();
        let result = matcher.match_pattern("xyz", "gpt-4");
        assert!(result.is_none());
    }

    #[test]
    fn test_score_calculation() {
        let matcher = FuzzyMatcher::new();
        let score1 = matcher.score("gpt", "gpt-4");
        let score2 = matcher.score("gpt", "chatgpt-4");
        assert!(score1 > score2); // 前缀匹配分数更高
    }

    #[test]
    fn test_highlight_matches() {
        let matcher = FuzzyMatcher::new();
        let line = matcher.highlight_matches("gpt", "gpt-4", Color::Red);
        let spans = &line.spans;
        assert!(!spans.is_empty());
        // 第一个 span 应该是高亮的 "g"
        assert_eq!(spans[0].style.fg, Some(Color::Red));
    }

    #[test]
    fn test_model_names() {
        let matcher = FuzzyMatcher::new();

        // 测试常见模型名称
        assert!(matcher.match_pattern("gpt-4", "gpt-4-turbo").is_some());
        assert!(matcher.match_pattern("gpt4", "gpt-4-turbo").is_some());
        assert!(matcher.match_pattern("claude", "claude-3-opus").is_some());
        assert!(matcher.match_pattern("c3o", "claude-3-opus").is_some());
        assert!(matcher.match_pattern("gemini", "gemini-pro").is_some());
    }

    #[test]
    fn test_consecutive_bonus() {
        let matcher = FuzzyMatcher::new();
        // 连续匹配应该有更高分数
        let score1 = matcher.score("abc", "abc-def");
        let score2 = matcher.score("abc", "a-b-c-def");
        assert!(score1 > score2);
    }
}
