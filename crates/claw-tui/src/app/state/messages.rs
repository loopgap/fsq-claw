//! 消息管理与滚动控制

use super::{App, ChatMessage, MessageRole};

impl App {
    /// Add a message
    pub fn add_message(&mut self, role: MessageRole, content: String) {
        self.chat.messages.push(ChatMessage {
            role: role.clone(),
            content: content.clone(),
            timestamp: std::time::Instant::now(),
        });

        // Sync to context if it is user message
        if role == MessageRole::User {
            self.system.context.add_message(claw_api::Message {
                role: claw_api::Role::User,
                content: content.clone().into(),
                name: None,
                tool_call_id: None,
                tool_calls: None,
            });
        }

        // Sync to chat_panel (except User, already added by chat_panel.send_message)
        if role != MessageRole::User {
            match role {
                MessageRole::Assistant => self.chat.chat_panel.add_assistant_message(content),
                MessageRole::System => self.chat.chat_panel.add_system_message(content),
                MessageRole::Tool => {
                    self.chat.chat_panel.messages.push(ChatMessage {
                        role: MessageRole::Tool,
                        content,
                        timestamp: std::time::Instant::now(),
                    });
                }
                MessageRole::User => {}
            }
        }

        if !self.chat.messages.is_empty() {
            self.chat
                .list_state
                .select(Some(self.chat.messages.len() - 1));
        }
    }

    /// Sync TUI chat messages and panel from system.context
    pub fn sync_messages_from_context(&mut self) {
        use claw_api::Role;
        let tui_msgs: Vec<ChatMessage> = self
            .system
            .context
            .messages_iter()
            .map(|msg| {
                let role = match msg.role {
                    Role::User => MessageRole::User,
                    Role::Assistant => MessageRole::Assistant,
                    Role::System => MessageRole::System,
                    Role::Tool => MessageRole::Tool,
                };
                ChatMessage {
                    role,
                    content: msg.content.text_projection().into_owned(),
                    timestamp: std::time::Instant::now(),
                }
            })
            .collect();

        self.chat.messages = tui_msgs.clone();
        self.chat.chat_panel.messages = tui_msgs;

        if !self.chat.messages.is_empty() {
            self.chat
                .list_state
                .select(Some(self.chat.messages.len() - 1));
            self.chat.chat_panel.scroll_offset =
                self.chat.chat_panel.messages.len().saturating_sub(1);
        } else {
            self.chat.list_state.select(None);
            self.chat.chat_panel.scroll_offset = 0;
        }
    }

    pub fn scroll_up(&mut self) {
        if let Some(selected) = self.chat.list_state.selected()
            && selected > 0
        {
            self.chat.list_state.select(Some(selected - 1));
        }
    }

    /// Scroll down
    pub fn scroll_down(&mut self) {
        if let Some(selected) = self.chat.list_state.selected()
            && selected < self.chat.messages.len().saturating_sub(1)
        {
            self.chat.list_state.select(Some(selected + 1));
        }
    }

    /// Scroll to top
    pub fn scroll_to_top(&mut self) {
        if !self.chat.messages.is_empty() {
            self.chat.list_state.select(Some(0));
        }
    }

    /// Scroll to bottom
    pub fn scroll_to_bottom(&mut self) {
        if !self.chat.messages.is_empty() {
            self.chat
                .list_state
                .select(Some(self.chat.messages.len() - 1));
        }
    }

    /// Get uptime string
    #[must_use]
    pub fn uptime(&self) -> String {
        let elapsed = self.layout_state.start_time.elapsed();
        let hours = elapsed.as_secs() / 3600;
        let minutes = (elapsed.as_secs() % 3600) / 60;
        let seconds = elapsed.as_secs() % 60;
        format!("{hours:02}:{minutes:02}:{seconds:02}")
    }
}
