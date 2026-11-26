//! Tauri-only bridge from `tracing` to the shared runtime log manager.

use claw_runtime::RuntimeLogManager;
use std::sync::Arc;
use tracing::{
    Event, Id, Subscriber,
    field::{Field, Visit},
    span::{Attributes, Record},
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
    fn on_new_span(&self, attributes: &Attributes<'_>, id: &Id, ctx: Context<'_, S>) {
        let mut visitor = EventVisitor::default();
        attributes.record(&mut visitor);
        if let Some(span) = ctx.span(id) {
            span.extensions_mut().insert(visitor.identity);
        }
    }

    fn on_record(&self, id: &Id, values: &Record<'_>, ctx: Context<'_, S>) {
        let mut visitor = EventVisitor::default();
        values.record(&mut visitor);
        if let Some(span) = ctx.span(id)
            && let Some(identity) = span.extensions_mut().get_mut::<RunIdentity>()
        {
            identity.update(visitor.identity);
        }
    }

    fn on_event(&self, event: &Event<'_>, ctx: Context<'_, S>) {
        let mut visitor = EventVisitor::default();
        event.record(&mut visitor);
        let mut identity = RunIdentity::default();
        if let Some(scope) = ctx.event_scope(event) {
            for span in scope.from_root() {
                if let Some(span_identity) = span.extensions().get::<RunIdentity>() {
                    identity.update(span_identity.clone());
                }
            }
        }
        identity.update(visitor.identity);
        let message = if visitor.parts.is_empty() {
            event.metadata().name().to_string()
        } else {
            visitor.parts.join(" ")
        };
        self.logs.record_for_run(
            event.metadata().level().as_str(),
            event.metadata().target(),
            &message,
            identity.run_id.as_deref(),
            identity.trace_id.as_deref(),
        );
    }
}

#[derive(Clone, Default)]
struct RunIdentity {
    run_id: Option<String>,
    trace_id: Option<String>,
}

impl RunIdentity {
    fn update(&mut self, incoming: Self) {
        self.run_id = incoming.run_id.or(self.run_id.take());
        self.trace_id = incoming.trace_id.or(self.trace_id.take());
    }
}

#[derive(Default)]
struct EventVisitor {
    parts: Vec<String>,
    identity: RunIdentity,
}

impl EventVisitor {
    fn accepts(field: &Field) -> bool {
        matches!(
            field.name(),
            "message" | "error" | "reason" | "path" | "state" | "status" | "run_id" | "trace_id"
        )
    }

    fn push(&mut self, field: &Field, format_value: impl FnOnce() -> String) {
        if !Self::accepts(field) {
            return;
        }
        let value = format_value();
        match field.name() {
            "run_id" => self.identity.run_id = Some(value),
            "trace_id" => self.identity.trace_id = Some(value),
            _ if Self::accepts(field) => self.parts.push(format!("{}={value}", field.name())),
            _ => {}
        }
    }
}

impl Visit for EventVisitor {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        self.push(field, || format!("{value:?}"));
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        self.push(field, || value.to_string());
    }

    fn record_i64(&mut self, field: &Field, value: i64) {
        self.push(field, || value.to_string());
    }

    fn record_u64(&mut self, field: &Field, value: u64) {
        self.push(field, || value.to_string());
    }

    fn record_bool(&mut self, field: &Field, value: bool) {
        self.push(field, || value.to_string());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn logs_preserve_span_identity_and_event_override() {
        let directory =
            std::env::temp_dir().join(format!("claw-gui-log-test-{}", uuid::Uuid::new_v4()));
        let logs = RuntimeLogManager::open(directory.clone(), 30, 24, 64).unwrap();
        let subscriber = tracing_subscriber::registry().with(RuntimeLogLayer {
            logs: Arc::clone(&logs),
        });
        tracing::subscriber::with_default(subscriber, || {
            let span =
                tracing::info_span!("run", run_id = "span-run", trace_id = tracing::field::Empty);
            span.record("trace_id", "original-trace");
            span.in_scope(|| tracing::warn!(run_id = "event-run", "diagnostic failure"));
        });
        let entries = logs.read(None, 1).await.unwrap();
        assert_eq!(entries[0].run_id.as_deref(), Some("event-run"));
        assert_eq!(entries[0].trace_id.as_deref(), Some("original-trace"));
        logs.shutdown().await.unwrap();
        assert!(directory.starts_with(std::env::temp_dir()));
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[tokio::test]
    async fn excluded_fields_are_not_formatted_or_recorded() {
        struct PrivatePayload;
        impl std::fmt::Debug for PrivatePayload {
            fn fmt(&self, _: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                panic!("private payload must not be formatted");
            }
        }
        let directory =
            std::env::temp_dir().join(format!("claw-gui-log-test-{}", uuid::Uuid::new_v4()));
        let logs = RuntimeLogManager::open(directory.clone(), 30, 24, 64).unwrap();
        let subscriber = tracing_subscriber::registry().with(RuntimeLogLayer {
            logs: Arc::clone(&logs),
        });
        tracing::subscriber::with_default(
            subscriber,
            || tracing::info!(prompt = ?PrivatePayload, "safe diagnostic"),
        );
        let entries = logs.read(None, 1).await.unwrap();
        assert!(entries[0].message.contains("safe diagnostic"));
        assert!(!entries[0].message.contains("prompt"));
        logs.shutdown().await.unwrap();
        assert!(directory.starts_with(std::env::temp_dir()));
        std::fs::remove_dir_all(directory).unwrap();
    }
}
