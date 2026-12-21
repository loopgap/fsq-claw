//! Desktop bridge from `tracing` to the shared runtime log manager.

use anyhow::Error;
use claw_runtime::RuntimeLogManager;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::{fs::OpenOptions, io::Write};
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

/// Route the GUI's structured diagnostics to the runtime's bounded writer.
pub fn install(logs: Arc<RuntimeLogManager>) {
    let subscriber = tracing_subscriber::registry().with(RuntimeLogLayer { logs });
    let _ = subscriber.try_init();
}

/// Persist a fatal startup failure that occurs before the runtime log manager
/// is installed. The record lands in the config-root `logs` directory next to
/// the runtime writer's daily files; this does not open a second bounded
/// queue. Debug builds still echo the failure to stderr. If persistence
/// fails, the caller keeps the original stderr/exit-code semantics.
pub fn record_startup_error(error: &Error) -> std::io::Result<PathBuf> {
    let root = crate::desktop::runtime_config_root()?;
    write_startup_error(&root.join("logs"), error)
}

fn write_startup_error(directory: &Path, error: &Error) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(directory)?;
    let path = directory.join("startup-error.log");
    let mut file = OpenOptions::new().create(true).append(true).open(&path)?;
    writeln!(file, "[{}] {:#}", chrono::Utc::now(), error)?;
    Ok(path)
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

    #[tokio::test]
    async fn startup_error_is_appended_to_the_fixed_file() {
        let directory =
            std::env::temp_dir().join(format!("claw-gui-startup-test-{}", uuid::Uuid::new_v4()));
        let error = anyhow::anyhow!("启动失败根因").context("初始化 Claw 运行时");

        let first = write_startup_error(&directory, &error).unwrap();
        assert_eq!(first, directory.join("startup-error.log"));
        let second = write_startup_error(&directory, &error).unwrap();
        assert_eq!(second, first);

        let contents = std::fs::read_to_string(&first).unwrap();
        let lines: Vec<&str> = contents.lines().collect();
        assert_eq!(lines.len(), 2);
        assert!(contents.contains("初始化 Claw 运行时"));
        assert!(contents.contains("启动失败根因"));

        std::fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn startup_error_write_failure_is_propagated_not_swallowed() {
        let marker =
            std::env::temp_dir().join(format!("claw-gui-startup-marker-{}", uuid::Uuid::new_v4()));
        std::fs::write(&marker, "x").unwrap();
        let error = anyhow::anyhow!("boom");

        let failure = write_startup_error(&marker.join("logs"), &error);
        assert!(failure.is_err());

        std::fs::remove_file(&marker).unwrap();
    }
}
