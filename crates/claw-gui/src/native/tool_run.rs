//! Manual single-tool execution entry for the native GPUI surface.
//!
//! The entry reuses the existing facade admitted single-tool chain
//! (`facade.start_tool`); it does not add a second permission judgment or a
//! second run identity. Argument JSON is validated client-side before the
//! request leaves the host; an invalid payload is rejected without dispatching.

use super::i18n::Notice;
use super::*;

impl NativeChat {
    pub(super) fn open_manual_tool(&mut self, tool_name: String, cx: &mut Context<Self>) {
        if let Some((existing, _)) = &self.manual_tool
            && existing == &tool_name
        {
            self.manual_tool = None;
            cx.notify();
            return;
        }
        let input = cx.new(Composer::for_tool_args);
        input.update(cx, |composer, _| composer.set_locale(self.locale));
        self.manual_tool = Some((tool_name, input));
        cx.notify();
    }

    pub(super) fn close_manual_tool(&mut self, cx: &mut Context<Self>) {
        self.manual_tool = None;
        cx.notify();
    }

    pub(super) fn submit_manual_tool(&mut self, cx: &mut Context<Self>) {
        let Some((tool_name, input)) = &self.manual_tool else {
            return;
        };
        let arguments = input.read(cx).text().trim().to_owned();
        if arguments.is_empty() {
            return;
        }
        // Validate client-side; session.execute re-validates against the facade.
        if serde_json::from_str::<serde_json::Value>(&arguments).is_err() {
            self.local_error = Some(Notice::key("tool.invalidJson"));
            cx.notify();
            return;
        }
        let tool_name = tool_name.clone();
        if self.dispatch(
            Command::RunManualTool {
                tool_name,
                arguments,
            },
            cx,
        ) {
            self.manual_tool = None;
        }
    }
}
