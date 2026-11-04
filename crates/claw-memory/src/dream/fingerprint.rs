//! 内容指纹生成 - 用于快速去重

use super::DreamSystem;

impl DreamSystem {
    /// 生成内容指纹用于快速去重
    pub(super) fn content_fingerprint(content: &str) -> String {
        const MAX_FINGERPRINT_CHARS: usize = 100;

        let lower = content.to_lowercase();
        let mut normalized = String::new();
        let mut char_count = 0;
        let mut pending_space = false;

        for ch in lower.chars() {
            if char_count == MAX_FINGERPRINT_CHARS {
                break;
            }

            if ch.is_whitespace() {
                pending_space = !normalized.is_empty();
                continue;
            }

            if pending_space {
                normalized.push(' ');
                char_count += 1;
                pending_space = false;
                if char_count == MAX_FINGERPRINT_CHARS {
                    break;
                }
            }

            normalized.push(ch);
            char_count += 1;
        }

        normalized
    }
}
