//! TUI application module
//!
//! 拆分自原 app.rs，按职责分为三个子模块：
//! - `state`：类型定义、App 结构体、构造器、状态管理方法
//! - `events`：`事件分发（handle_event、handle_input`）
//! - `handlers`：模式处理器、命令执行

mod events;
mod handlers;
pub mod state;

// 重导出所有公共类型，保持公共 API 不变
pub use state::*;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_app_new_defaults() {
        let app = App::new();
        assert_eq!(app.layout_state.mode, AppMode::Ready);
        assert!(!app.layout_state.should_quit);
        assert_eq!(app.layout_state.status, "");
    }

    #[test]
    fn test_app_add_message() {
        let mut app = App::new();
        app.add_message(MessageRole::User, "hello".to_string());
        assert_eq!(app.chat.messages.len(), 1);
        assert_eq!(app.chat.messages[0].role, MessageRole::User);
        assert_eq!(app.chat.messages[0].content, "hello");
    }

    #[test]
    fn test_app_scroll_down_empty() {
        let mut app = App::new();
        // Should not panic on empty messages
        app.scroll_down();
    }

    #[test]
    fn test_app_scroll_up_at_top() {
        let mut app = App::new();
        app.add_message(MessageRole::User, "msg1".to_string());
        app.add_message(MessageRole::User, "msg2".to_string());
        app.scroll_to_top();
        app.scroll_up();
        assert_eq!(app.chat.list_state.selected(), Some(0));
    }

    #[test]
    fn test_app_execute_command_quit_shows_confirm() {
        let mut app = App::new();
        app.chat.input = ":q".to_string();
        app.execute_command();
        // :q 现在显示确认对话框，而不是直接退出
        assert!(!app.layout_state.should_quit);
        match &app.layout_state.mode {
            AppMode::Confirm(dialog) => {
                assert_eq!(dialog.action, ConfirmAction::Quit);
                assert_eq!(dialog.selected, ConfirmChoice::No);
            }
            _ => panic!("Expected Confirm mode"),
        }
    }

    #[test]
    fn test_app_confirm_default_is_no() {
        let mut app = App::new();
        app.show_confirm_dialog("Confirm?".to_string(), None, ConfirmAction::Quit);
        match &app.layout_state.mode {
            AppMode::Confirm(dialog) => {
                assert_eq!(dialog.selected, ConfirmChoice::No);
            }
            _ => panic!("Expected Confirm mode"),
        }
    }

    #[test]
    fn test_app_confirm_enter_with_no_does_not_quit() {
        let mut app = App::new();
        app.show_confirm_dialog("Quit?".to_string(), None, ConfirmAction::Quit);
        // 默认选中 No，按 Enter 不退出
        let key = crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Enter,
            crossterm::event::KeyModifiers::NONE,
        );
        app.handle_input(key);
        assert!(!app.layout_state.should_quit);
        assert_eq!(app.layout_state.mode, AppMode::Ready);
    }

    #[test]
    fn test_app_confirm_enter_with_yes_quits() {
        let mut app = App::new();
        app.show_confirm_dialog("Quit?".to_string(), None, ConfirmAction::Quit);
        // 切换到 Yes
        let right_key = crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Right,
            crossterm::event::KeyModifiers::NONE,
        );
        app.handle_input(right_key);
        // 仍然在 Confirm 模式
        assert!(matches!(app.layout_state.mode, AppMode::Confirm(_)));

        // 再按 Enter 确认 Yes → 退出
        let enter_key = crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Enter,
            crossterm::event::KeyModifiers::NONE,
        );
        app.handle_input(enter_key);
        assert!(app.layout_state.should_quit);
    }

    #[test]
    fn test_app_confirm_esc_cancels() {
        let mut app = App::new();
        app.show_confirm_dialog("Quit?".to_string(), None, ConfirmAction::Quit);
        let esc_key = crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Esc,
            crossterm::event::KeyModifiers::NONE,
        );
        app.handle_input(esc_key);
        assert!(!app.layout_state.should_quit);
        assert_eq!(app.layout_state.mode, AppMode::Ready);
    }

    #[test]
    fn test_app_confirm_left_right_toggle() {
        let mut app = App::new();
        app.show_confirm_dialog("Quit?".to_string(), None, ConfirmAction::Quit);
        // 按 Right 切换到 Yes
        let right_key = crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Right,
            crossterm::event::KeyModifiers::NONE,
        );
        app.handle_input(right_key);
        match &app.layout_state.mode {
            AppMode::Confirm(dialog) => assert_eq!(dialog.selected, ConfirmChoice::Yes),
            _ => panic!("Expected Confirm mode"),
        }

        let left_key = crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Left,
            crossterm::event::KeyModifiers::NONE,
        );
        app.handle_input(left_key);
        match &app.layout_state.mode {
            AppMode::Confirm(dialog) => assert_eq!(dialog.selected, ConfirmChoice::No),
            _ => panic!("Expected Confirm mode"),
        }

        // 按 Right 切换到 Yes
        let right_key = crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Right,
            crossterm::event::KeyModifiers::NONE,
        );
        app.handle_input(right_key);
        match &app.layout_state.mode {
            AppMode::Confirm(dialog) => assert_eq!(dialog.selected, ConfirmChoice::Yes),
            _ => panic!("Expected Confirm mode"),
        }
    }

    #[test]
    fn test_app_execute_command_clear() {
        let mut app = App::new();
        app.add_message(MessageRole::User, "msg1".to_string());
        assert_eq!(app.chat.messages.len(), 1);
        app.chat.input = ":clear".to_string();
        app.execute_command();
        assert!(app.chat.messages.is_empty());
    }

    #[test]
    fn test_app_execute_command_help() {
        let mut app = App::new();
        app.chat.input = ":help".to_string();
        app.execute_command();
        assert!(!app.chat.messages.is_empty());
        assert_eq!(app.chat.messages[0].role, MessageRole::System);
        assert!(app.chat.messages[0].content.contains(":q"));
    }

    #[test]
    fn test_app_execute_command_unknown() {
        let mut app = App::new();
        app.chat.input = ":foo".to_string();
        app.execute_command();
        assert!(!app.chat.messages.is_empty());
        assert_eq!(app.chat.messages[0].role, MessageRole::System);
        assert!(app.chat.messages[0].content.contains("Unknown command"));
    }

    #[test]
    fn test_app_uptime_format() {
        let app = App::new();
        let uptime = app.uptime();
        assert!(uptime.contains(":"));
    }

    #[test]
    fn model_picker_escape_returns_to_ready_without_overwrite() {
        let mut app = App::new();
        app.open_model_picker();

        app.handle_input(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Esc,
            crossterm::event::KeyModifiers::NONE,
        ));

        assert_eq!(app.layout_state.mode, AppMode::Ready);
    }

    #[test]
    fn model_picker_without_runtime_does_not_claim_a_model_change() {
        let mut app = App::new();
        app.system.current_model = "active-model".to_string();
        app.system.available_models = vec!["candidate-model".to_string()];
        app.open_model_picker();

        app.handle_input(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Enter,
            crossterm::event::KeyModifiers::NONE,
        ));

        assert_eq!(app.system.current_model, "active-model");
        assert_eq!(app.layout_state.mode, AppMode::Ready);
        assert!(
            app.chat
                .messages
                .iter()
                .any(|message| message.content.contains("RuntimeFacade is not initialized"))
        );
    }

    #[test]
    fn unbound_approval_never_claims_success() {
        let mut app = App::new();
        app.open_approval("legacy-action".to_string(), "not durable".to_string());

        app.handle_input(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Enter,
            crossterm::event::KeyModifiers::NONE,
        ));

        assert_eq!(app.layout_state.mode, AppMode::Ready);
        assert_eq!(
            app.layout_state.status,
            "Approval unavailable: no durable action bound"
        );
        assert!(app.chat.messages.iter().any(|message| {
            message
                .content
                .contains("no durable action is bound to this dialog")
        }));
    }
}
