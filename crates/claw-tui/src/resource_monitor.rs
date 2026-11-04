#![allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap
)]
//! System resource monitor (k9s/btop style)
//!
//! Shows CPU, memory, disk, and process information using
//! platform-specific commands. Lightweight — no external dependencies.

use crate::theme::TuiTheme;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Padding, Paragraph, Wrap};

use std::process::Command;

/// System resource snapshot
#[derive(Debug, Clone, Default)]
pub struct SystemInfo {
    pub cpu_usage: String,
    pub memory_used: String,
    pub memory_total: String,
    pub memory_percent: String,
    pub disk_used: String,
    pub disk_total: String,
    pub disk_percent: String,
    pub load_avg: String,
    pub uptime: String,
    pub top_processes: Vec<ProcessInfo>,
    pub hostname: String,
    pub os_info: String,
}

/// Process information
#[derive(Debug, Clone)]
pub struct ProcessInfo {
    pub pid: String,
    pub name: String,
    pub cpu: String,
    pub mem: String,
}

/// Resource monitor widget
#[derive(Debug, Clone)]
pub struct ResourceMonitor {
    pub info: SystemInfo,
    pub focused: bool,
    pub scroll_offset: usize,
    pub last_refresh: Option<std::time::Instant>,
}

impl ResourceMonitor {
    #[must_use]
    pub fn new() -> Self {
        let mut monitor = Self {
            info: SystemInfo::default(),
            focused: false,
            scroll_offset: 0,
            last_refresh: None,
        };
        monitor.refresh();
        monitor
    }

    /// Refresh system information
    pub fn refresh(&mut self) {
        self.info = Self::collect_system_info();
        self.last_refresh = Some(std::time::Instant::now());
    }

    /// Collect system info using platform commands
    #[allow(clippy::field_reassign_with_default)]
    fn collect_system_info() -> SystemInfo {
        let mut info = SystemInfo::default();

        // Hostname
        info.hostname = std::env::var("COMPUTERNAME")
            .or_else(|_| std::env::var("HOSTNAME"))
            .unwrap_or_else(|_| "unknown".to_string());

        #[cfg(target_os = "windows")]
        {
            // CPU usage via wmic
            if let Ok(output) = Command::new("wmic")
                .args(["cpu", "get", "loadpercentage", "/value"])
                .output()
            {
                let text = String::from_utf8_lossy(&output.stdout);
                for line in text.lines() {
                    if let Some(val) = line.strip_prefix("LoadPercentage=") {
                        info.cpu_usage = format!("{}%", val.trim());
                        break;
                    }
                }
            }

            // Memory via wmic
            if let Ok(output) = Command::new("wmic")
                .args([
                    "OS",
                    "get",
                    "FreePhysicalMemory,TotalVisibleMemorySize",
                    "/value",
                ])
                .output()
            {
                let text = String::from_utf8_lossy(&output.stdout);
                let mut free_kb = 0u64;
                let mut total_kb = 0u64;
                for line in text.lines() {
                    if let Some(val) = line.strip_prefix("FreePhysicalMemory=") {
                        free_kb = val.trim().parse().unwrap_or(0);
                    }
                    if let Some(val) = line.strip_prefix("TotalVisibleMemorySize=") {
                        total_kb = val.trim().parse().unwrap_or(0);
                    }
                }
                if total_kb > 0 {
                    let used_mb = (total_kb - free_kb) / 1024;
                    let total_mb = total_kb / 1024;
                    let percent = (total_kb - free_kb) * 100 / total_kb;
                    info.memory_used = format!("{used_mb} MB");
                    info.memory_total = format!("{total_mb} MB");
                    info.memory_percent = format!("{percent}%");
                }
            }

            // Disk via wmic
            if let Ok(output) = Command::new("wmic")
                .args([
                    "logicaldisk",
                    "where",
                    "DeviceID='C:'",
                    "get",
                    "FreeSpace,Size",
                    "/value",
                ])
                .output()
            {
                let text = String::from_utf8_lossy(&output.stdout);
                let mut free_b = 0u64;
                let mut size_b = 0u64;
                for line in text.lines() {
                    if let Some(val) = line.strip_prefix("FreeSpace=") {
                        free_b = val.trim().parse().unwrap_or(0);
                    }
                    if let Some(val) = line.strip_prefix("Size=") {
                        size_b = val.trim().parse().unwrap_or(0);
                    }
                }
                if size_b > 0 {
                    let used_gb = (size_b - free_b) / (1024 * 1024 * 1024);
                    let total_gb = size_b / (1024 * 1024 * 1024);
                    let percent = (size_b - free_b) * 100 / size_b;
                    info.disk_used = format!("{used_gb} GB");
                    info.disk_total = format!("{total_gb} GB");
                    info.disk_percent = format!("{percent}%");
                }
            }

            // Top processes
            if let Ok(output) = Command::new("tasklist")
                .args(["/FI", "STATUS eq RUNNING", "/FO", "CSV", "/NH"])
                .output()
            {
                let text = String::from_utf8_lossy(&output.stdout);
                for line in text.lines().take(5) {
                    let parts: Vec<&str> = line.split(',').collect();
                    if parts.len() >= 2 {
                        let name = parts[0].trim_matches('"').to_string();
                        let pid = parts[1].trim_matches('"').to_string();
                        // Skip system processes
                        if !name.is_empty() && name != "Image Name" {
                            info.top_processes.push(ProcessInfo {
                                pid,
                                name,
                                cpu: String::new(),
                                mem: String::new(),
                            });
                        }
                    }
                }
            }

            info.os_info = "Windows".to_string();
        }

        #[cfg(not(target_os = "windows"))]
        {
            // CPU via top
            if let Ok(output) = Command::new("sh")
                .args(["-c", "top -bn1 | grep 'Cpu(s)' | awk '{print $2}'"])
                .output()
            {
                let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
                if !text.is_empty() {
                    info.cpu_usage = format!("{text}%");
                }
            }

            // Memory via /proc/meminfo or vm_stat
            if let Ok(output) = Command::new("free").args(["-m"]).output() {
                let text = String::from_utf8_lossy(&output.stdout);
                for line in text.lines() {
                    if line.starts_with("Mem:") {
                        let parts: Vec<&str> = line.split_whitespace().collect();
                        if parts.len() >= 3 {
                            let total: u64 = parts[1].parse().unwrap_or(0);
                            let used: u64 = parts[2].parse().unwrap_or(0);
                            if total > 0 {
                                info.memory_used = format!("{used} MB");
                                info.memory_total = format!("{total} MB");
                                info.memory_percent = format!("{}%", used * 100 / total);
                            }
                        }
                    }
                }
            }

            // Disk via df
            if let Ok(output) = Command::new("df").args(["-h", "/"]).output() {
                let text = String::from_utf8_lossy(&output.stdout);
                for line in text.lines().skip(1) {
                    let parts: Vec<&str> = line.split_whitespace().collect();
                    if parts.len() >= 5 {
                        info.disk_used = parts[2].to_string();
                        info.disk_total = parts[1].to_string();
                        info.disk_percent = parts[4].to_string();
                    }
                }
            }

            // Load average
            if let Ok(output) = Command::new("uptime").output() {
                let text = String::from_utf8_lossy(&output.stdout);
                if let Some(load_start) = text.find("load average:") {
                    info.load_avg = text[load_start + 13..].trim().to_string();
                }
                if let Some(up_start) = text.find("up ") {
                    let rest = &text[up_start + 3..];
                    if let Some(comma) = rest.find(',') {
                        info.uptime = rest[..comma].trim().to_string();
                    }
                }
            }

            // Top processes
            if let Ok(output) = Command::new("sh")
                .args(["-c", "ps aux --sort=-%cpu | head -6 | tail -5"])
                .output()
            {
                let text = String::from_utf8_lossy(&output.stdout);
                for line in text.lines() {
                    let parts: Vec<&str> = line.split_whitespace().collect();
                    if parts.len() >= 11 {
                        info.top_processes.push(ProcessInfo {
                            pid: parts[1].to_string(),
                            name: parts[10].to_string(),
                            cpu: format!("{}%", parts[2]),
                            mem: format!("{}%", parts[3]),
                        });
                    }
                }
            }

            info.os_info = "Unix".to_string();
        }

        info
    }

    /// Render the resource monitor
    pub fn render(&self, frame: &mut Frame, area: Rect, theme: &TuiTheme) {
        let mut lines: Vec<Line> = Vec::new();

        // Header
        lines.push(Line::from(vec![Span::styled(
            " \u{2699} System Resources ",
            Style::default()
                .fg(theme.title_fg)
                .add_modifier(Modifier::BOLD),
        )]));
        lines.push(Line::from(""));

        // CPU
        let cpu_color = self.cpu_color_theme(theme);
        lines.push(Line::from(vec![
            Span::styled("  CPU      ", Style::default().fg(theme.fg_secondary)),
            Span::styled(
                &self.info.cpu_usage,
                Style::default().fg(cpu_color).add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                self.progress_bar(&self.info.cpu_usage, 20),
                Style::default().fg(cpu_color),
            ),
        ]));

        // Memory
        let mem_color = self.percent_color_theme(&self.info.memory_percent, theme);
        lines.push(Line::from(vec![
            Span::styled("  Memory   ", Style::default().fg(theme.fg_secondary)),
            Span::styled(
                format!("{}/{}", self.info.memory_used, self.info.memory_total),
                Style::default().fg(mem_color).add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!(" ({})", self.info.memory_percent),
                Style::default().fg(mem_color),
            ),
        ]));

        // Disk
        lines.push(Line::from(vec![
            Span::styled("  Disk     ", Style::default().fg(theme.fg_secondary)),
            Span::styled(
                format!("{}/{}", self.info.disk_used, self.info.disk_total),
                Style::default().fg(theme.fg),
            ),
            Span::styled(
                format!(" ({})", self.info.disk_percent),
                Style::default().fg(theme.fg_secondary),
            ),
        ]));

        // Load average
        if !self.info.load_avg.is_empty() {
            lines.push(Line::from(vec![
                Span::styled("  Load     ", Style::default().fg(theme.fg_secondary)),
                Span::styled(&self.info.load_avg, Style::default().fg(theme.fg)),
            ]));
        }

        // Uptime
        if !self.info.uptime.is_empty() {
            lines.push(Line::from(vec![
                Span::styled("  Uptime   ", Style::default().fg(theme.fg_secondary)),
                Span::styled(&self.info.uptime, Style::default().fg(theme.success_fg)),
            ]));
        }

        lines.push(Line::from(""));

        // Top processes
        if !self.info.top_processes.is_empty() {
            lines.push(Line::from(Span::styled(
                "  Top Processes",
                Style::default()
                    .fg(theme.title_fg)
                    .add_modifier(Modifier::BOLD),
            )));
            lines.push(Line::from(Span::styled(
                format!("  {:<8} {:<25} {:<8} {:<8}", "PID", "NAME", "CPU", "MEM"),
                Style::default().fg(theme.fg_secondary),
            )));
            for proc in &self.info.top_processes {
                lines.push(Line::from(Span::styled(
                    format!(
                        "  {:<8} {:<25} {:<8} {:<8}",
                        proc.pid, proc.name, proc.cpu, proc.mem
                    ),
                    Style::default().fg(theme.fg),
                )));
            }
        }

        let title = format!(" System: {} ", self.info.hostname);

        let paragraph = Paragraph::new(lines)
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .border_style(Style::default().fg(if self.focused {
                        theme.border_active_fg
                    } else {
                        theme.separator_fg
                    }))
                    .title(Span::styled(
                        title,
                        Style::default()
                            .fg(theme.title_fg)
                            .add_modifier(Modifier::BOLD),
                    ))
                    .padding(Padding::horizontal(1)),
            )
            .wrap(Wrap { trim: true });

        frame.render_widget(paragraph, area);
    }

    fn cpu_color_theme(&self, theme: &TuiTheme) -> Color {
        let percent: u32 = self
            .info
            .cpu_usage
            .trim_end_matches('%')
            .parse()
            .unwrap_or(0);
        match percent {
            0..=50 => theme.success_fg,
            51..=80 => theme.warning_fg,
            _ => theme.error_fg,
        }
    }

    fn percent_color_theme(&self, percent_str: &str, theme: &TuiTheme) -> Color {
        let percent: u32 = percent_str.trim_end_matches('%').parse().unwrap_or(0);
        match percent {
            0..=60 => theme.success_fg,
            61..=85 => theme.warning_fg,
            _ => theme.error_fg,
        }
    }

    fn progress_bar(&self, percent_str: &str, width: usize) -> String {
        let percent: u32 = percent_str.trim_end_matches('%').parse().unwrap_or(0);
        let filled = (percent as usize * width) / 100;
        let empty = width.saturating_sub(filled);
        format!(
            " [\u{2588}{}\u{2591}{}] ",
            "\u{2588}".repeat(filled),
            "\u{2591}".repeat(empty)
        )
    }
}

impl Default for ResourceMonitor {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_resource_monitor_new() {
        let monitor = ResourceMonitor::new();
        // Should not panic
        let _ = &monitor.info.hostname;
    }

    #[test]
    fn test_system_info_default() {
        let info = SystemInfo::default();
        assert!(info.cpu_usage.is_empty());
        assert!(info.top_processes.is_empty());
    }

    #[test]
    fn test_progress_bar() {
        let monitor = ResourceMonitor::new();
        let bar = monitor.progress_bar("50%", 20);
        assert!(bar.contains('\u{2588}'));
        assert!(bar.contains('\u{2591}'));
    }

    #[test]
    fn test_cpu_color() {
        use crate::theme::TuiTheme;
        let mut monitor = ResourceMonitor::new();
        let theme = TuiTheme::default();
        monitor.info.cpu_usage = "30%".to_string();
        assert_eq!(monitor.cpu_color_theme(&theme), theme.success_fg);
        monitor.info.cpu_usage = "70%".to_string();
        assert_eq!(monitor.cpu_color_theme(&theme), theme.warning_fg);
        monitor.info.cpu_usage = "95%".to_string();
        assert_eq!(monitor.cpu_color_theme(&theme), theme.error_fg);
    }
}
