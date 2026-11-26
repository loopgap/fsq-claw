//! Workflow template loader - loads data-only skill templates from SKILL.md.
//!
//! Templates carry a prompt plus a validated input schema; they never contain
//! executable code. The graph runtime interprets the prompt and dispatches only
//! the explicitly allowed catalog tools, so no tool surface is fabricated here
//! for a template that has no compiled implementation.

use claw_api::{
    SkillArgument, SkillContract, SkillError, SkillExecution, SkillTemplate, ToolCompletionEvidence,
};
use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::path::Path;

/// A non-fatal error discovered while loading an optional skill source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillDiagnostic {
    pub source: std::path::PathBuf,
    pub message: String,
}

/// Valid templates and every loader diagnostic from one source.
#[derive(Debug, Default)]
pub struct SkillLoadReport {
    pub templates: Vec<SkillTemplate>,
    pub diagnostics: Vec<SkillDiagnostic>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SkillFrontmatter {
    name: String,
    #[serde(default)]
    description: String,
    #[serde(default = "default_template_schema")]
    input_schema: Value,
    #[serde(default)]
    allowed_tools: Vec<String>,
    #[serde(default)]
    required_capabilities: Vec<String>,
    #[serde(default)]
    require_confirmation: bool,
    #[serde(default)]
    contract: Option<SkillContract>,
    #[serde(default)]
    execution: Option<SkillExecution>,
}

fn default_template_schema() -> Value {
    serde_json::json!({"type": "object", "properties": {}, "additionalProperties": false})
}

/// Load workflow templates while retaining every failure as a diagnostic.
///
/// A missing source is a diagnostic rather than a silent skip; callers decide
/// whether that source is required at runtime assembly time.
pub fn load_skill_templates_from_dir(dir: &Path) -> SkillLoadReport {
    let mut report = SkillLoadReport::default();
    // A host may select one skill directory instead of exposing its siblings.
    if dir.join("SKILL.md").is_file() {
        match load_skill_template_from_dir(dir) {
            Ok(template) => report.templates.push(template),
            Err(error) => report.diagnostics.push(SkillDiagnostic {
                source: dir.to_path_buf(),
                message: error.to_string(),
            }),
        }
        return report;
    }
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) => {
            report.diagnostics.push(SkillDiagnostic {
                source: dir.to_path_buf(),
                message: error.to_string(),
            });
            return report;
        }
    };

    for entry in entries {
        let path = match entry {
            Ok(entry) => entry.path(),
            Err(error) => {
                report.diagnostics.push(SkillDiagnostic {
                    source: dir.to_path_buf(),
                    message: error.to_string(),
                });
                continue;
            }
        };
        if !path.is_dir() {
            continue;
        }
        match load_skill_template_from_dir(&path) {
            Ok(template) => report.templates.push(template),
            Err(error) => report.diagnostics.push(SkillDiagnostic {
                source: path,
                message: error.to_string(),
            }),
        }
    }
    report
}

/// Load one data-only workflow template from `SKILL.md`.
pub fn load_skill_template_from_dir(dir: &Path) -> Result<SkillTemplate, SkillError> {
    let source = dir.join("SKILL.md");
    let content = read_skill_source(&source)?;
    let (frontmatter, prompt) = split_frontmatter(&content)?;
    let parsed: SkillFrontmatter = serde_yaml_ng::from_str(frontmatter)
        .map_err(|error| SkillError::Parse(format!("invalid SKILL.md frontmatter: {error}")))?;

    let mut hasher = Sha256::new();
    hasher.update(content.as_bytes());
    let fingerprint = format!("{:x}", hasher.finalize());
    let template = SkillTemplate {
        id: parsed.name,
        description: parsed.description,
        prompt: prompt.trim().to_string(),
        input_schema: parsed.input_schema,
        allowed_tools: parsed.allowed_tools,
        required_capabilities: parsed.required_capabilities,
        require_confirmation: parsed.require_confirmation,
        contract: parsed.contract,
        execution: parsed.execution,
        source,
        fingerprint,
    };
    validate_skill_template(&template)?;
    Ok(template)
}

/// Read one bounded UTF-8 skill source before parsing or retaining it.
///
/// # Errors
/// Returns an error for I/O, invalid text or a source exceeding 256 KiB.
pub fn read_skill_source(path: &Path) -> Result<String, SkillError> {
    use std::io::Read;
    const LIMIT: usize = 256 * 1024;
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .map_err(SkillError::Io)?
        .take((LIMIT + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(SkillError::Io)?;
    if bytes.len() > LIMIT {
        return Err(SkillError::Parse("skill source exceeds 256 KiB".into()));
    }
    String::from_utf8(bytes).map_err(|error| SkillError::Parse(error.to_string()))
}

/// Validate the same fixed execution contract for SKILL.md and migrated SOP sources.
///
/// # Errors
/// Rejects invalid schemas, unavailable bindings and non-leaf execution steps.
pub fn validate_skill_template(template: &SkillTemplate) -> Result<(), SkillError> {
    validate_skill_id(&template.id)?;
    validate_input_schema(&template.input_schema)?;
    for tool in &template.allowed_tools {
        if tool.trim().is_empty() {
            return Err(SkillError::Parse(
                "allowed_tools cannot contain an empty name".to_string(),
            ));
        }
    }
    for capability in &template.required_capabilities {
        if capability.trim().is_empty() {
            return Err(SkillError::Parse(
                "required_capabilities cannot contain an empty capability".to_string(),
            ));
        }
    }
    if let Some(contract) = &template.contract {
        validate_skill_contract(contract)?;
    }
    if let Some(execution) = &template.execution {
        if execution.steps.is_empty() {
            return Err(SkillError::Parse("executable skill must have steps".into()));
        }
        for (index, step) in execution.steps.iter().enumerate() {
            if step.action == "skill_run" || !template.allowed_tools.contains(&step.action) {
                return Err(SkillError::Parse(format!(
                    "step {index} must name an allowed leaf tool"
                )));
            }
            for binding in step.args.values() {
                match binding {
                    SkillArgument::Input { name }
                        if template
                            .input_schema
                            .get("properties")
                            .and_then(|properties| properties.get(name))
                            .is_none() =>
                    {
                        return Err(SkillError::Parse(format!(
                            "step {index} references undeclared input '{name}'"
                        )));
                    }
                    SkillArgument::StepField { step, pointer }
                        if *step >= index || !pointer.starts_with('/') =>
                    {
                        return Err(SkillError::Parse(format!(
                            "step {index} must reference an earlier structured result"
                        )));
                    }
                    _ => {}
                }
            }
        }
    }

    Ok(())
}

/// Validate the optional skill contract.
///
/// The one hard rule a data-only skill must never break: it cannot claim
/// [`ToolCompletionEvidence::PhysicalTargetObserved`]. Only executors that
/// actually observe the physical target may carry that evidence, and a
/// prompt-interpreted template is not one. Empty precondition and non-claim
/// entries are rejected for the same reason as empty tool names above.
fn validate_skill_contract(contract: &SkillContract) -> Result<(), SkillError> {
    if contract.postconditions.establishes == ToolCompletionEvidence::PhysicalTargetObserved {
        return Err(SkillError::Parse(
            "skill contract establishes 'physical_target_observed' is not allowed; a data-only \
             skill cannot observe a physical target"
                .to_string(),
        ));
    }
    for tool in &contract.preconditions.required_tools {
        if tool.trim().is_empty() {
            return Err(SkillError::Parse(
                "contract required_tools cannot contain an empty name".to_string(),
            ));
        }
    }
    for capability in &contract.preconditions.required_capabilities {
        if capability.trim().is_empty() {
            return Err(SkillError::Parse(
                "contract required_capabilities cannot contain an empty capability".to_string(),
            ));
        }
    }
    for claim in &contract.postconditions.does_not_claim {
        if claim.trim().is_empty() {
            return Err(SkillError::Parse(
                "contract does_not_claim cannot contain an empty entry".to_string(),
            ));
        }
    }
    Ok(())
}

fn split_frontmatter(content: &str) -> Result<(&str, &str), SkillError> {
    let Some(rest) = content.strip_prefix("---") else {
        return Err(SkillError::Parse(
            "SKILL.md workflow templates require YAML frontmatter".to_string(),
        ));
    };
    let rest = rest
        .strip_prefix("\r\n")
        .or_else(|| rest.strip_prefix('\n'))
        .ok_or_else(|| SkillError::Parse("invalid SKILL.md frontmatter delimiter".to_string()))?;
    let Some((frontmatter, prompt)) = rest.split_once("\n---") else {
        return Err(SkillError::Parse(
            "SKILL.md frontmatter is missing a closing delimiter".to_string(),
        ));
    };
    let prompt = prompt
        .trim_start_matches('-')
        .trim_start_matches('\r')
        .trim_start_matches('\n');
    Ok((frontmatter, prompt))
}

fn validate_skill_id(id: &str) -> Result<(), SkillError> {
    if id.is_empty()
        || !id
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || matches!(character, '_' | '-'))
    {
        return Err(SkillError::Parse(
            "skill name must contain only ASCII letters, digits, '_' or '-'".to_string(),
        ));
    }
    Ok(())
}

fn validate_input_schema(schema: &Value) -> Result<(), SkillError> {
    let object = schema
        .as_object()
        .ok_or_else(|| SkillError::Parse("input_schema must be an object".to_string()))?;
    for key in object.keys() {
        if !matches!(
            key.as_str(),
            "type" | "properties" | "required" | "additionalProperties"
        ) {
            return Err(SkillError::Parse(format!(
                "input_schema keyword '{key}' is not supported"
            )));
        }
    }
    if object.get("type").and_then(Value::as_str) != Some("object") {
        return Err(SkillError::Parse(
            "input_schema.type must be 'object'".to_string(),
        ));
    }
    if let Some(properties) = object.get("properties") {
        let properties = properties.as_object().ok_or_else(|| {
            SkillError::Parse("input_schema.properties must be an object".to_string())
        })?;
        for (name, property) in properties {
            let property = property
                .as_object()
                .ok_or_else(|| SkillError::Parse(format!("property '{name}' must be an object")))?;
            if !matches!(
                property.get("type").and_then(Value::as_str),
                Some("string" | "number" | "integer" | "boolean" | "object" | "array")
            ) {
                return Err(SkillError::Parse(format!(
                    "property '{name}' must declare one supported type"
                )));
            }
            for (key, bound) in property {
                match key.as_str() {
                    "type" => {}
                    "minimum" | "maximum"
                        if matches!(
                            property.get("type").and_then(Value::as_str),
                            Some("number")
                        ) && bound.as_f64().is_some_and(f64::is_finite) => {}
                    "enum"
                        if property.get("type").and_then(Value::as_str) == Some("string")
                            && bound.as_array().is_some_and(|values| {
                                !values.is_empty()
                                    && values.len() <= 32
                                    && values.iter().enumerate().all(|(index, value)| {
                                        value.as_str().is_some_and(|text| {
                                            !text.is_empty() && text.len() <= 128
                                        }) && !values[..index].contains(value)
                                    })
                            }) => {}
                    _ => {
                        return Err(SkillError::Parse(format!(
                            "property '{name}' has an unsupported or invalid '{key}' constraint"
                        )));
                    }
                }
            }
            if let (Some(minimum), Some(maximum)) = (
                property.get("minimum").and_then(Value::as_f64),
                property.get("maximum").and_then(Value::as_f64),
            ) && minimum > maximum
            {
                return Err(SkillError::Parse(format!(
                    "property '{name}' minimum exceeds maximum"
                )));
            }
        }
    }
    if let Some(required) = object.get("required")
        && !required
            .as_array()
            .is_some_and(|items| items.iter().all(Value::is_string))
    {
        return Err(SkillError::Parse(
            "input_schema.required must be an array of strings".to_string(),
        ));
    }
    if let Some(additional) = object.get("additionalProperties")
        && !additional.is_boolean()
    {
        return Err(SkillError::Parse(
            "input_schema.additionalProperties must be a boolean".to_string(),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn string_enums_are_finite_unique_and_typed() {
        let schema = |values| serde_json::json!({"type":"object","properties":{"action":{"type":"string","enum":values}}});
        assert!(super::validate_input_schema(&schema(serde_json::json!(["stop"]))).is_ok());
        for values in [
            serde_json::json!([]),
            serde_json::json!(["stop", "stop"]),
            serde_json::json!([1]),
            serde_json::json!([""]),
            serde_json::json!(["x".repeat(129)]),
        ] {
            assert!(super::validate_input_schema(&schema(values)).is_err());
        }
    }
    #[test]
    fn skill_source_is_bounded_before_parsing() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("SKILL.md");
        std::fs::write(&path, vec![b'x'; 256 * 1024 + 1]).unwrap();
        assert!(super::read_skill_source(&path).is_err());
        std::fs::write(&path, [0xff]).unwrap();
        assert!(super::read_skill_source(&path).is_err());
    }
    #[test]
    fn numeric_input_bounds_are_validated_without_accepting_other_constraints() {
        let schema = |property| {
            serde_json::json!({
                "type":"object", "properties":{"speed":property},
                "additionalProperties":false
            })
        };
        for property in [
            serde_json::json!({"type":"number","minimum":-0.25,"maximum":0.25}),
            serde_json::json!({"type":"number","minimum":-0.25}),
            serde_json::json!({"type":"number","maximum":0.25}),
        ] {
            assert!(super::validate_input_schema(&schema(property)).is_ok());
        }
        for property in [
            serde_json::json!({"type":"number","minimum":1,"maximum":0}),
            serde_json::json!({"type":"number","maximum":"0.25"}),
            serde_json::json!({"type":"number","minimum":null}),
            serde_json::json!({"type":"string","maximum":1}),
            serde_json::json!({"type":"integer","maximum":1}),
            serde_json::json!({"type":"number","exclusiveMaximum":1}),
        ] {
            assert!(
                super::validate_input_schema(&schema(property.clone())).is_err(),
                "{property}"
            );
        }
    }

    #[test]
    fn single_skill_source_is_loaded_instead_of_silently_empty() {
        let directory = tempfile::tempdir().unwrap();
        std::fs::write(
            directory.path().join("SKILL.md"),
            "---\nname: single\ndescription: one selected workflow\n---\nRead the selected state.",
        )
        .unwrap();
        let report = super::load_skill_templates_from_dir(directory.path());
        assert!(report.diagnostics.is_empty());
        assert_eq!(report.templates.len(), 1);
        assert_eq!(report.templates[0].id, "single");
    }

    use super::*;
    use claw_api::{SkillFailureMode, ToolLocalWorkLifetime};

    #[test]
    fn workflow_template_rejects_code_declarations_and_reports_them() {
        let directory = tempfile::tempdir().unwrap();
        let skill_directory = directory.path().join("unsafe");
        std::fs::create_dir(&skill_directory).unwrap();
        std::fs::write(
            skill_directory.join("SKILL.md"),
            "---\nname: unsafe\ncode: rm -rf /\n---\nDo not run this.",
        )
        .unwrap();

        let report = load_skill_templates_from_dir(directory.path());
        assert!(report.templates.is_empty());
        assert_eq!(report.diagnostics.len(), 1);
    }

    #[test]
    fn workflow_template_has_stable_sha256_fingerprint() {
        let directory = tempfile::tempdir().unwrap();
        let skill_directory = directory.path().join("safe");
        std::fs::create_dir(&skill_directory).unwrap();
        std::fs::write(
            skill_directory.join("SKILL.md"),
            "---\nname: safe\ndescription: safe workflow\ninput_schema:\n  type: object\n  properties:\n    input:\n      type: string\n  required: [input]\n  additionalProperties: false\n---\nSummarize {{input}}.",
        )
        .unwrap();

        let first = load_skill_template_from_dir(&skill_directory).unwrap();
        let second = load_skill_template_from_dir(&skill_directory).unwrap();
        assert_eq!(first.fingerprint, second.fingerprint);
        assert_eq!(first.allowed_tools, Vec::<String>::new());
    }

    #[test]
    fn missing_template_source_is_a_diagnostic_not_a_panic() {
        let directory = tempfile::tempdir().unwrap();

        let report = load_skill_templates_from_dir(&directory.path().join("missing"));

        assert!(report.templates.is_empty());
        assert_eq!(report.diagnostics.len(), 1);
    }

    /// One SKILL.md carrying all five contract parts; every field is asserted
    /// one by one after parsing. A raw string keeps the YAML indentation
    /// intact.
    const CONTRACTED_SKILL_MD: &str = r#"---
name: contracted
description: contract roundtrip
allowed_tools: [microduck_motion]
required_capabilities: [device-write]
require_confirmation: true
contract:
  preconditions:
    required_tools: [microduck_motion]
    required_capabilities: [device-write]
    motion_available: true
  postconditions:
    establishes: unknown
    does_not_claim:
      - "queue acceptance does not prove physical motion"
  failure_modes: [invalid_precondition, invalid_input, device_unavailable, daemon_refused, uncertain_outcome]
  cancellation:
    local_work: future_owns_work
    connection_is_lease: true
    no_synthetic_ack: true
    no_auto_retry: true
---
Queue one bounded velocity intent."#;

    #[test]
    fn contract_frontmatter_roundtrips_five_fields() {
        let directory = tempfile::tempdir().unwrap();
        let skill_directory = directory.path().join("contracted");
        std::fs::create_dir(&skill_directory).unwrap();
        std::fs::write(skill_directory.join("SKILL.md"), CONTRACTED_SKILL_MD).unwrap();

        let template = load_skill_template_from_dir(&skill_directory).unwrap();
        let contract = template.contract.as_ref().unwrap_or_else(|| {
            panic!("contract must parse from the five-part frontmatter");
        });
        assert_eq!(contract.preconditions.required_tools, ["microduck_motion"]);
        assert_eq!(
            contract.preconditions.required_capabilities,
            ["device-write"]
        );
        assert!(contract.preconditions.motion_available);
        assert_eq!(
            contract.postconditions.establishes,
            ToolCompletionEvidence::Unknown
        );
        assert_eq!(
            contract.postconditions.does_not_claim,
            ["queue acceptance does not prove physical motion"]
        );
        assert_eq!(
            contract.failure_modes,
            [
                SkillFailureMode::InvalidPrecondition,
                SkillFailureMode::InvalidInput,
                SkillFailureMode::DeviceUnavailable,
                SkillFailureMode::DaemonRefused,
                SkillFailureMode::UncertainOutcome,
            ]
        );
        assert_eq!(
            contract.cancellation.local_work,
            ToolLocalWorkLifetime::FutureOwnsWork
        );
        assert!(contract.cancellation.connection_is_lease);
        assert!(contract.cancellation.no_synthetic_ack);
        assert!(contract.cancellation.no_auto_retry);
        assert!(template.require_confirmation);
        assert_eq!(template.allowed_tools, ["microduck_motion"]);
    }

    #[test]
    fn contract_rejects_physical_target_claim() {
        let directory = tempfile::tempdir().unwrap();
        let skill_directory = directory.path().join("overclaiming");
        std::fs::create_dir(&skill_directory).unwrap();
        std::fs::write(
            skill_directory.join("SKILL.md"),
            "---\nname: overclaiming\ncontract:\n  preconditions:\n    required_tools: [microduck_motion]\n    required_capabilities: [device-write]\n    motion_available: true\n  postconditions:\n    establishes: physical_target_observed\n    does_not_claim: []\n  failure_modes: [uncertain_outcome]\n  cancellation:\n    local_work: future_owns_work\n    connection_is_lease: true\n    no_synthetic_ack: true\n    no_auto_retry: true\n---\nClaim the physical target.",
        )
        .unwrap();

        let error = load_skill_template_from_dir(&skill_directory).unwrap_err();
        assert!(
            matches!(error, SkillError::Parse(_)),
            "a physical target claim must be a parse error: {error:?}"
        );
        assert!(
            error.to_string().contains("physical_target_observed"),
            "the rejection must name the refused evidence level: {error}"
        );
    }

    #[test]
    fn contract_keeps_deny_unknown_fields() {
        let directory = tempfile::tempdir().unwrap();
        for (name, content) in [
            (
                "unknown-top-level",
                // A skill with a contract and an unknown frontmatter key.
                "---\nname: unknown-top-level\ncontract:\n  preconditions:\n    required_tools: []\n    required_capabilities: []\n    motion_available: false\n  postconditions:\n    establishes: execution_finished\n    does_not_claim: []\n  failure_modes: [invalid_input]\n  cancellation:\n    local_work: future_owns_work\n    connection_is_lease: false\n    no_synthetic_ack: true\n    no_auto_retry: true\nexecute: rm -rf /\n---\nStill rejected.",
            ),
            (
                "unknown-contract-key",
                // A misspelled key inside the contract must not silently
                // default to a weaker contract.
                "---\nname: unknown-contract-key\ncontract:\n  preconditions:\n    required_tool: [microduck_motion]\n    required_capabilities: [device-write]\n    motion_available: true\n  postconditions:\n    establishes: unknown\n    does_not_claim: []\n  failure_modes: [uncertain_outcome]\n  cancellation:\n    local_work: future_owns_work\n    connection_is_lease: true\n    no_synthetic_ack: true\n    no_auto_retry: true\n---\nMisspelled key.",
            ),
        ] {
            let skill_directory = directory.path().join(name);
            std::fs::create_dir(&skill_directory).unwrap();
            std::fs::write(skill_directory.join("SKILL.md"), content).unwrap();
            let error = load_skill_template_from_dir(&skill_directory).unwrap_err();
            assert!(
                matches!(error, SkillError::Parse(_)),
                "unknown key '{name}' must still be rejected: {error:?}"
            );
        }
    }
}
