//! 探测结果的 NDJSON 与人读输出格式（monitor-contract 第 1 节协议面）。
//!
//! 复刻 `health-probe.sh` 的统一出口语义（:162-207）：
//! - 三态：0=`pass`/PASS、1=`threshold`/THRESHOLD、其余=`unavailable`/UNAVAILABLE；
//! - `--json` 每探测点一行 NDJSON，字段恰为四个
//!   `{"probe","status","value","expected"}`；
//! - `value`/`expected` 经 `json_string` 转义：反斜杠与双引号加反斜杠；换行、
//!   回车、制表符与其他 C0 控制字符及 DEL 一律压成空格（探测对象输出 ANSI
//!   转义横幅时不让下游 JSON 解析报 Invalid control character）；空串输出 `""`。

/// 探测点三态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProbeStatus {
    /// 探测对象可达且满足期望/阈值（退出码 0）。
    Pass,
    /// 探测对象可达，但期望或阈值未满足（退出码 1）。
    Threshold,
    /// 探测对象不存在、无法连接、或本机缺探测所需工具（退出码 2）。
    Unavailable,
}

impl ProbeStatus {
    /// JSON `status` 字段取值（monitor-contract 第 1 节）。
    #[must_use]
    pub fn json_value(&self) -> &'static str {
        match self {
            ProbeStatus::Pass => "pass",
            ProbeStatus::Threshold => "threshold",
            ProbeStatus::Unavailable => "unavailable",
        }
    }

    /// 人读行前缀。
    #[must_use]
    pub fn tag(&self) -> &'static str {
        match self {
            ProbeStatus::Pass => "PASS",
            ProbeStatus::Threshold => "THRESHOLD",
            ProbeStatus::Unavailable => "UNAVAILABLE",
        }
    }

    /// 对应退出码（0 / 1 / 2）。
    #[must_use]
    pub fn exit_code(&self) -> i32 {
        match self {
            ProbeStatus::Pass => 0,
            ProbeStatus::Threshold => 1,
            ProbeStatus::Unavailable => 2,
        }
    }
}

/// 一个探测点的完整结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeResult {
    /// 探测点名。
    pub probe: String,
    /// 三态判定。
    pub status: ProbeStatus,
    /// 本次探测读到的实际值（尺寸、计数、原因说明）。
    pub value: String,
    /// 期望与阈值口径。
    pub expected: String,
}

impl ProbeResult {
    /// 按脚本 `finish <退出码>` 语义构造：0 → pass、1 → threshold、其余 → unavailable。
    #[must_use]
    pub fn finish(
        probe: &str,
        code: i32,
        value: impl Into<String>,
        expected: impl Into<String>,
    ) -> Self {
        let status = match code {
            0 => ProbeStatus::Pass,
            1 => ProbeStatus::Threshold,
            _ => ProbeStatus::Unavailable,
        };
        Self {
            probe: probe.to_string(),
            status,
            value: value.into(),
            expected: expected.into(),
        }
    }

    /// NDJSON 行（`--json` 模式；`probe`/`status` 为受控字面量，`value`/`expected`
    /// 经 [`json_string`] 转义）。
    #[must_use]
    pub fn ndjson_line(&self) -> String {
        format!(
            "{{\"probe\":\"{}\",\"status\":\"{}\",\"value\":{},\"expected\":{}}}",
            self.probe,
            self.status.json_value(),
            json_string(&self.value),
            json_string(&self.expected)
        )
    }

    /// 人读行（非 JSON 模式）。
    #[must_use]
    pub fn human_line(&self) -> String {
        format!(
            "{} {}: {}（期望: {}）",
            self.status.tag(),
            self.probe,
            self.value,
            self.expected
        )
    }
}

/// 文本 → JSON 字符串字面量（含两侧引号）。
///
/// 逐字符处理：C0 控制字符与 DEL（`char::is_control`）压成空格；随后反斜杠
/// 与双引号加反斜杠转义；空串输出 `""`。多字节字符（如中文）不受影响。
#[must_use]
pub fn json_string(text: &str) -> String {
    if text.is_empty() {
        return "\"\"".to_string();
    }
    let mut out = String::with_capacity(text.len() + 2);
    for character in text.chars() {
        if character.is_control() {
            out.push(' ');
        } else {
            out.push(character);
        }
    }
    let escaped = out.replace('\\', "\\\\").replace('"', "\\\"");
    format!("\"{escaped}\"")
}

/// 脚本调度器的最坏级别合并（`WORST`，:649-669）：任一 2 → 2；否则任一 1 → 1；全 0 → 0。
#[must_use]
pub fn worst_exit(current: i32, next: i32) -> i32 {
    match (current, next) {
        (2, _) | (_, 2) => 2,
        (1, _) | (_, 1) => 1,
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_maps_to_json_tag_and_exit_code() {
        assert_eq!(ProbeStatus::Pass.json_value(), "pass");
        assert_eq!(ProbeStatus::Pass.tag(), "PASS");
        assert_eq!(ProbeStatus::Pass.exit_code(), 0);
        assert_eq!(ProbeStatus::Threshold.json_value(), "threshold");
        assert_eq!(ProbeStatus::Threshold.tag(), "THRESHOLD");
        assert_eq!(ProbeStatus::Threshold.exit_code(), 1);
        assert_eq!(ProbeStatus::Unavailable.json_value(), "unavailable");
        assert_eq!(ProbeStatus::Unavailable.tag(), "UNAVAILABLE");
        assert_eq!(ProbeStatus::Unavailable.exit_code(), 2);
    }

    #[test]
    fn finish_maps_exit_codes_to_statuses() {
        assert_eq!(
            ProbeResult::finish("p", 0, "v", "e").status,
            ProbeStatus::Pass
        );
        assert_eq!(
            ProbeResult::finish("p", 1, "v", "e").status,
            ProbeStatus::Threshold
        );
        assert_eq!(
            ProbeResult::finish("p", 2, "v", "e").status,
            ProbeStatus::Unavailable
        );
        assert_eq!(
            ProbeResult::finish("p", 9, "v", "e").status,
            ProbeStatus::Unavailable
        );
    }

    #[test]
    fn json_string_escapes_quotes_and_backslashes() {
        assert_eq!(json_string(""), "\"\"");
        assert_eq!(json_string("plain"), "\"plain\"");
        assert_eq!(json_string("say \"hi\""), "\"say \\\"hi\\\"\"");
        assert_eq!(json_string("a\\b"), "\"a\\\\b\"");
    }

    #[test]
    fn json_string_squeezes_control_chars_to_spaces() {
        // 换行/回车/制表符与其余 C0、DEL 一律压成空格（脚本 :189-191）。
        assert_eq!(json_string("a\nb\rc\td"), "\"a b c d\"");
        assert_eq!(json_string("\u{1b}[0mANSI"), "\" [0mANSI\"");
        assert_eq!(json_string("a\u{7f}b"), "\"a b\"");
        // 多字节字符不受影响。
        assert_eq!(json_string("中文值"), "\"中文值\"");
    }

    #[test]
    fn ndjson_line_matches_contract_field_order() {
        let result = ProbeResult {
            probe: "wal_db_sizes".to_string(),
            status: ProbeStatus::Pass,
            value: " memory.db=0B(缺失)".to_string(),
            expected: "db ≤128MiB".to_string(),
        };
        assert_eq!(
            result.ndjson_line(),
            "{\"probe\":\"wal_db_sizes\",\"status\":\"pass\",\"value\":\" memory.db=0B(缺失)\",\"expected\":\"db ≤128MiB\"}"
        );
    }

    #[test]
    fn human_line_format_matches_script() {
        let result = ProbeResult::finish("binary_alive", 0, "claw 0.1.0", "claw --version 退出 0");
        assert_eq!(
            result.human_line(),
            "PASS binary_alive: claw 0.1.0（期望: claw --version 退出 0）"
        );
        let threshold = ProbeResult::finish("p", 1, "超限", "阈值");
        assert_eq!(threshold.human_line(), "THRESHOLD p: 超限（期望: 阈值）");
    }

    #[test]
    fn worst_exit_follows_scheduler_order() {
        assert_eq!(worst_exit(0, 0), 0);
        assert_eq!(worst_exit(0, 1), 1);
        assert_eq!(worst_exit(1, 0), 1);
        assert_eq!(worst_exit(1, 2), 2);
        assert_eq!(worst_exit(2, 0), 2);
        assert_eq!(worst_exit(2, 1), 2);
    }
}
