//! Tauri-only bridge from `tracing` to the shared runtime log manager.

use claw_runtime::RuntimeLogManager;
use std::sync::Arc;
use tracing::{
    Event, Subscriber,
    field::{Field, Visit},
};
use tracing_subscriber::{
    layer::{Context, Layer},
    prelude::*,
    registry::LookupSpan,
};

pub fn install(logs: Arc<RuntimeLogManager>) {
    let subscriber = tracing_subscriber::registry().with(RuntimeLogLayer { logs });
    let _ = subscriber.try_init();
}

struct RuntimeLogLayer {
    logs: Arc<RuntimeLogManager>,
}

impl<S> Layer<S> for RuntimeLogLayer
where
    S: Subscriber + for<'span> LookupSpan<'span>,
{
    fn on_event(&self, event: &Event<'_>, _ctx: Context<'_, S>) {
        let mut visitor = EventVisitor::default();
        event.record(&mut visitor);
        let message = if visitor.parts.is_empty() {
            event.metadata().name().to_string()
        } else {
            visitor.parts.join(" ")
        };
        self.logs.record(
            event.metadata().level().as_str(),
            event.metadata().target(),
            &message,
        );
    }
}

#[derive(Default)]
struct EventVisitor {
    parts: Vec<String>,
}

impl EventVisitor {
    fn accepts(field: &Field) -> bool {
        matches!(
            field.name(),
            "message" | "error" | "reason" | "path" | "state" | "status"
        )
    }

    fn push(&mut self, field: &Field, value: String) {
        if Self::accepts(field) {
            self.parts.push(format!("{}={value}", field.name()));
        }
    }
}

impl Visit for EventVisitor {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        self.push(field, format!("{value:?}"));
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        self.push(field, value.to_string());
    }

    fn record_i64(&mut self, field: &Field, value: i64) {
        self.push(field, value.to_string());
    }

    fn record_u64(&mut self, field: &Field, value: u64) {
        self.push(field, value.to_string());
    }

    fn record_bool(&mut self, field: &Field, value: bool) {
        self.push(field, value.to_string());
    }
}
