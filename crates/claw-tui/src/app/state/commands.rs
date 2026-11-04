//! 进度指示器与命令相关方法

use super::App;

impl App {
    /// Periodic tick callback for progress animation and similar state.
    pub fn tick(&mut self) {
        if let Some(ref mut p) = self.ui.progress {
            p.tick();
        }
    }

    pub fn start_progress(&mut self, message: impl Into<String>) {
        self.ui.progress = Some(crate::progress::ProgressIndicator::new(message));
    }

    pub fn start_progress_with(&mut self, message: impl Into<String>, pct: f32) {
        self.ui.progress =
            Some(crate::progress::ProgressIndicator::new(message).with_progress(pct));
    }

    pub fn stop_progress(&mut self) {
        self.ui.progress = None;
    }

    pub fn update_progress(&mut self, pct: f32) {
        if let Some(ref mut p) = self.ui.progress {
            p.progress = Some(pct.clamp(0.0, 1.0));
        }
    }
}
