//! Error types for Claw API

use thiserror::Error;

pub type Result<T> = std::result::Result<T, ClawError>;

#[derive(Error, Debug)]
pub enum ClawError {
    /// A permanent or unclassified provider failure.
    #[error("Provider error: {0}")]
    Provider(String),

    /// A provider failure classified as transient at its transport or server origin.
    /// This does not authorize replaying a durable run or external side effect.
    #[error("Provider error: {0}")]
    ProviderTransient(String),

    #[error("Tool error: {0}")]
    Tool(String),

    #[error("Memory error: {0}")]
    Memory(String),

    #[error("Channel error: {0}")]
    Channel(String),

    #[error("Configuration error: {0}")]
    Config(String),

    #[error("Timeout error: {0}")]
    Timeout(String),

    #[error("Rate limit exceeded: {0}")]
    RateLimit(String),

    #[error("Authentication error: {0}")]
    Auth(String),

    #[error("Internal error: {0}")]
    Internal(String),

    #[error("Agent error: {0}")]
    Agent(String),

    #[error("Context error: {0}")]
    Context(String),

    #[error("Scheduler error: {0}")]
    Scheduler(String),

    #[error("Resource limit exceeded: {0}")]
    ResourceLimit(String),

    /// Admission is saturated. This is retryable and does not represent a
    /// durable request claim.
    #[error("runtime is busy ({scope}: {active}/{limit})")]
    Busy {
        scope: String,
        limit: usize,
        active: usize,
    },

    /// A durable run reached an explicit provider/tool/time budget.
    #[error(transparent)]
    RunBudgetExceeded(#[from] crate::RunBudgetExceeded),

    #[error("Execution error: {0}")]
    Execution(String),

    #[error("Permission denied: {0}")]
    PermissionDenied(String),

    /// A durable tool run is paused at the policy boundary. Hosts should ask
    /// the user and resume or cancel `run_id`; retrying the provider request
    /// without resolving this interrupt is intentionally safe and inert.
    #[error("Confirmation required for tool '{tool_name}': {reason} (run: {run_id})")]
    ConfirmationRequired {
        trace_id: String,
        run_id: String,
        tool_name: String,
        reason: String,
    },

    /// A non-idempotent tool may have crossed its side-effect boundary before
    /// a crash. Automatic retry is forbidden until an operator reconciles it.
    #[error(
        "Recovery decision required for tool '{tool_name}' action '{action_id}' (run: {run_id})"
    )]
    RecoveryRequired {
        trace_id: String,
        run_id: String,
        action_id: String,
        tool_name: String,
    },

    /// The original execution context cannot be proven; resume must not use a new snapshot or budget.
    #[error("Original context recovery required: {reason} (trace: {trace_id}, run: {run_id})")]
    ContextRecoveryRequired {
        trace_id: String,
        run_id: String,
        reason: String,
    },

    #[error("Not found: {0}")]
    NotFound(String),

    #[error("Serialization error: {0}")]
    Serialization(String),

    #[error("IO error: {0}")]
    Io(String),

    #[error("Database error: {0}")]
    Database(String),

    #[error("Credential error: {0}")]
    CredentialError(String),

    #[error("Credential not found: {0}")]
    CredentialNotFound(String),

    #[error("idempotency key collision for request '{request_id}' in thread '{thread_id}'")]
    IdempotencyConflict {
        thread_id: String,
        request_id: String,
    },

    #[error("human approval required for {domain:?} change '{target}' (proposal: {proposal_id})")]
    GovernanceApprovalRequired {
        proposal_id: String,
        domain: crate::GovernanceDomain,
        target: String,
    },

    #[error("governance proposal '{proposal_id}' was rejected")]
    GovernanceRejected { proposal_id: String },

    #[error("governance proposal '{proposal_id}' is stale: {reason}")]
    GovernanceStale { proposal_id: String, reason: String },

    #[error(transparent)]
    Other(Box<dyn std::error::Error + Send + Sync>),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_provider_error_display() {
        let err = ClawError::Provider("connection failed".into());
        assert_eq!(err.to_string(), "Provider error: connection failed");
        let transient = ClawError::ProviderTransient("connection failed".into());
        assert_eq!(transient.to_string(), err.to_string());
    }

    #[test]
    fn test_tool_error_display() {
        let err = ClawError::Tool("invalid args".into());
        assert_eq!(err.to_string(), "Tool error: invalid args");
    }

    #[test]
    fn test_memory_error_display() {
        let err = ClawError::Memory("not found".into());
        assert_eq!(err.to_string(), "Memory error: not found");
    }

    #[test]
    fn test_channel_error_display() {
        let err = ClawError::Channel("disconnected".into());
        assert_eq!(err.to_string(), "Channel error: disconnected");
    }

    #[test]
    fn test_config_error_display() {
        let err = ClawError::Config("missing key".into());
        assert_eq!(err.to_string(), "Configuration error: missing key");
    }

    #[test]
    fn test_timeout_error_display() {
        let err = ClawError::Timeout("30s".into());
        assert_eq!(err.to_string(), "Timeout error: 30s");
    }

    #[test]
    fn test_rate_limit_error_display() {
        let err = ClawError::RateLimit("429".into());
        assert_eq!(err.to_string(), "Rate limit exceeded: 429");
    }

    #[test]
    fn test_auth_error_display() {
        let err = ClawError::Auth("invalid token".into());
        assert_eq!(err.to_string(), "Authentication error: invalid token");
    }

    #[test]
    fn test_internal_error_display() {
        let err = ClawError::Internal("something broke".into());
        assert_eq!(err.to_string(), "Internal error: something broke");
    }

    #[test]
    fn test_error_from_boxed_error() {
        let boxed_err: Box<dyn std::error::Error + Send + Sync> = "root cause".into();
        let err = ClawError::Other(boxed_err);
        match err {
            ClawError::Other(e) => assert_eq!(e.to_string(), "root cause"),
            _ => panic!("Expected Other variant"),
        }
    }
}
