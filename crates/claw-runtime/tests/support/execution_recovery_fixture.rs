//! Shared fake executor for the production Kernel/Graph and host contracts.

use async_trait::async_trait;
use claw_api::{
    ClawError, Tool, ToolActionQuery, ToolCompletionEvidence, ToolExecutionContext, ToolLimits,
    ToolLocalWorkLifetime, ToolOutput, ToolRecoveryCapabilities, ToolRecoveryWindow, ToolSemantics,
};
use serde_json::Value;
use std::collections::{HashMap, VecDeque};
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::{Notify, Semaphore};

const MAX_RECORDS: usize = 2048;
const MAX_LOG: usize = 4096;
const MAX_LOG_BYTES: u64 = 4 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Effect {
    pub run_id: Option<String>,
    pub action_id: String,
    pub attempt: usize,
}

struct Record {
    identity: ToolExecutionContext,
    finished: bool,
}

type ActionIdentity = (Option<String>, String);

/// One fixture instance exposes either queryable or non-queryable behavior.
pub struct RecoveryFixture {
    pub name: &'static str,
    pub resource: &'static str,
    pub queryable: bool,
    pub timeout_ms: AtomicU64,
    pub started: Notify,
    pub finished: Notify,
    pub release: Semaphore,
    pub calls: AtomicUsize,
    pub finished_calls: AtomicUsize,
    pub queries: AtomicUsize,
    pub probes: AtomicUsize,
    pub read_fault: AtomicBool,
    pub probe_fault: AtomicBool,
    pub wrong_identity: AtomicBool,
    pub dropped_effects: AtomicUsize,
    scope: Mutex<String>,
    records: Mutex<HashMap<ActionIdentity, Record>>,
    effects: Mutex<VecDeque<Effect>>,
    effect_log: Mutex<Option<File>>,
}

impl RecoveryFixture {
    pub fn new(name: &'static str, resource: &'static str, queryable: bool) -> Arc<Self> {
        Arc::new(Self {
            name,
            resource,
            queryable,
            timeout_ms: AtomicU64::new(80),
            started: Notify::new(),
            finished: Notify::new(),
            release: Semaphore::new(0),
            calls: AtomicUsize::new(0),
            finished_calls: AtomicUsize::new(0),
            queries: AtomicUsize::new(0),
            probes: AtomicUsize::new(0),
            read_fault: AtomicBool::new(false),
            probe_fault: AtomicBool::new(false),
            wrong_identity: AtomicBool::new(false),
            dropped_effects: AtomicUsize::new(0),
            scope: Mutex::new("fake-session-1".to_string()),
            records: Mutex::new(HashMap::new()),
            effects: Mutex::new(VecDeque::new()),
            effect_log: Mutex::new(None),
        })
    }

    pub fn set_scope(&self, scope: &str) {
        *self.scope.lock().expect("fixture scope lock") = scope.to_string();
    }

    pub fn effects(&self) -> Vec<Effect> {
        self.effects
            .lock()
            .expect("fixture effect log lock")
            .iter()
            .cloned()
            .collect()
    }

    pub fn release_one(&self) {
        self.release.add_permits(1);
    }

    /// Open a test-only effect log without ever truncating an existing file.
    pub fn open_effect_log(&self, path: &Path, resume: bool) -> claw_api::Result<()> {
        let mut log = self
            .effect_log
            .lock()
            .map_err(|_| ClawError::Io("effect log lock poisoned".to_string()))?;
        if log.is_some() {
            return Err(ClawError::ResourceLimit(
                "effect log already open".to_string(),
            ));
        }
        let file = OpenOptions::new()
            .append(true)
            .create_new(!resume)
            .open(path)
            .map_err(|error| ClawError::Io(format!("open effect log: {error}")))?;
        if file
            .metadata()
            .map_err(|error| ClawError::Io(error.to_string()))?
            .len()
            > MAX_LOG_BYTES
        {
            return Err(ClawError::ResourceLimit(
                "effect log exceeds its limit".to_string(),
            ));
        }
        file.sync_all()
            .map_err(|error| ClawError::Io(format!("sync effect log: {error}")))?;
        *log = Some(file);
        Ok(())
    }

    fn append_effect(&self, effect: &Effect) -> claw_api::Result<()> {
        let mut log = self
            .effect_log
            .lock()
            .map_err(|_| ClawError::Io("effect log lock poisoned".to_string()))?;
        if let Some(file) = log.as_mut() {
            let mut line = serde_json::to_vec(effect)
                .map_err(|error| ClawError::Serialization(error.to_string()))?;
            line.push(b'\n');
            let length = file
                .metadata()
                .map_err(|error| ClawError::Io(error.to_string()))?
                .len();
            if length.saturating_add(line.len() as u64) > MAX_LOG_BYTES {
                return Err(ClawError::ResourceLimit(
                    "effect log capacity exhausted".to_string(),
                ));
            }
            file.write_all(&line)
                .and_then(|()| file.sync_data())
                .map_err(|error| ClawError::Io(format!("append effect log: {error}")))?;
        }
        Ok(())
    }
}

#[async_trait]
impl Tool for RecoveryFixture {
    fn name(&self) -> &str {
        self.name
    }
    fn description(&self) -> &str {
        "bounded fake executor for recovery tests"
    }
    fn parameters(&self) -> Value {
        serde_json::json!({"type":"object"})
    }
    fn limits(&self) -> ToolLimits {
        ToolLimits {
            timeout_ms: self.timeout_ms.load(Ordering::Acquire),
            max_concurrency: 1,
            ..ToolLimits::default()
        }
    }
    fn semantics_for(&self, arguments: &Value) -> ToolSemantics {
        if arguments.get("read").and_then(Value::as_bool) == Some(true) {
            ToolSemantics {
                read_only: true,
                idempotent: true,
                external_side_effect: false,
                ..ToolSemantics::default()
            }
        } else {
            ToolSemantics::default()
        }
    }
    fn physical_resource(&self) -> Option<&str> {
        Some(self.resource)
    }
    fn recovery_capabilities_for(&self, _arguments: &Value) -> ToolRecoveryCapabilities {
        let window = self.queryable.then(|| ToolRecoveryWindow {
            scope: self.scope.lock().expect("fixture scope lock").clone(),
            retention_ms: 60_000,
        });
        ToolRecoveryCapabilities {
            local_work: ToolLocalWorkLifetime::FutureOwnsWork,
            query: window.clone(),
            query_independent: self.queryable,
            deduplication: window,
            completion: ToolCompletionEvidence::ExecutionFinished,
            ..ToolRecoveryCapabilities::default()
        }
    }
    fn health_probe_supported(&self) -> bool {
        true
    }
    async fn probe_health(&self) -> claw_api::Result<()> {
        self.probes.fetch_add(1, Ordering::AcqRel);
        if self.probe_fault.load(Ordering::Acquire) {
            Err(ClawError::Io("injected probe fault".to_string()))
        } else {
            Ok(())
        }
    }
    async fn execute(&self, _arguments: Value) -> claw_api::Result<String> {
        Err(ClawError::Tool(
            "fixture requires trusted execution context".to_string(),
        ))
    }
    async fn execute_output_with_context(
        &self,
        arguments: Value,
        context: &ToolExecutionContext,
    ) -> claw_api::Result<ToolOutput> {
        if arguments.get("read").and_then(Value::as_bool) == Some(true) {
            self.calls.fetch_add(1, Ordering::AcqRel);
            return if self.read_fault.load(Ordering::Acquire) {
                Err(ClawError::Io("injected read fault".to_string()))
            } else {
                Ok(ToolOutput::text("read-ok"))
            };
        }
        let attempt = self.calls.fetch_add(1, Ordering::AcqRel) + 1;
        let key = (context.run_id.clone(), context.action_id.clone());
        {
            let mut records = self.records.lock().expect("fixture records lock");
            if let Some(old) = records.get(&key) {
                if !self.queryable || old.identity != *context {
                    return Err(ClawError::Tool(
                        "fixture action identity conflict".to_string(),
                    ));
                }
                return if old.finished {
                    Ok(ToolOutput::text("finished"))
                } else {
                    Err(ClawError::ResourceLimit(
                        "fixture action still running".to_string(),
                    ))
                };
            }
            if records.len() >= MAX_RECORDS {
                return Err(ClawError::ResourceLimit(
                    "fixture dedup records full".to_string(),
                ));
            }
            let effect = Effect {
                run_id: context.run_id.clone(),
                action_id: context.action_id.clone(),
                attempt,
            };
            self.append_effect(&effect)?;
            records.insert(
                key.clone(),
                Record {
                    identity: context.clone(),
                    finished: false,
                },
            );
            let mut effects = self.effects.lock().expect("fixture effect log lock");
            if effects.len() >= MAX_LOG {
                self.dropped_effects.fetch_add(1, Ordering::AcqRel);
            } else {
                effects.push_back(effect);
            }
        }
        self.started.notify_one();
        let permit = self
            .release
            .acquire()
            .await
            .map_err(|_| ClawError::ResourceLimit("fixture closed".into()))?;
        drop(permit);
        if let Some(record) = self
            .records
            .lock()
            .expect("fixture records lock")
            .get_mut(&key)
        {
            record.finished = true;
        }
        self.finished_calls.fetch_add(1, Ordering::AcqRel);
        self.finished.notify_one();
        Ok(ToolOutput::text("finished"))
    }
    async fn query_action(
        &self,
        identity: &ToolExecutionContext,
    ) -> claw_api::Result<ToolActionQuery> {
        self.queries.fetch_add(1, Ordering::AcqRel);
        if !self.queryable {
            return Ok(ToolActionQuery::Unknown);
        }
        let key = (identity.run_id.clone(), identity.action_id.clone());
        let records = self.records.lock().expect("fixture records lock");
        let Some(record) = records.get(&key) else {
            return Ok(ToolActionQuery::Unknown);
        };
        if record.identity != *identity {
            return Ok(ToolActionQuery::Unknown);
        }
        let mut found = record.identity.clone();
        if self.wrong_identity.load(Ordering::Acquire) {
            found.run_id = Some("different-run".to_string());
        }
        if record.finished {
            Ok(ToolActionQuery::Finished {
                identity: found,
                output: ToolOutput::text("finished"),
            })
        } else {
            Ok(ToolActionQuery::Pending { identity: found })
        }
    }
}
