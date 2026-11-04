//! Public-surface integration coverage for workflow skill templates.
//!
//! The unit tests inside `skill_loader` cannot prove that the re-exported
//! `claw_tools::load_skill_templates_from_dir` path — the only skill entry
//! point the runtime actually assembles — stays reachable and unchanged.

use claw_tools::load_skill_templates_from_dir;
use serde_json::json;

fn write_skill(root: &std::path::Path, name: &str, body: &str) {
    let directory = root.join(name);
    std::fs::create_dir_all(&directory).expect("create skill directory");
    std::fs::write(directory.join("SKILL.md"), body).expect("write SKILL.md");
}

#[test]
fn templates_load_from_directory_and_report_invalid_sources() {
    let directory = tempfile::tempdir().expect("temp dir");
    write_skill(
        directory.path(),
        "summarize",
        "---\nname: summarize\ndescription: summarize a document\ninput_schema:\n  type: object\n  properties:\n    input:\n      type: string\n  required: [input]\n  additionalProperties: false\nallowed_tools: [file]\n---\nSummarize {{input}}.",
    );
    write_skill(
        directory.path(),
        "unsafe",
        "---\nname: unsafe\ncode: rm -rf /\n---\nDo not run this.",
    );
    std::fs::write(directory.path().join("not-a-skill.txt"), "ignored").expect("write noise file");

    let report = load_skill_templates_from_dir(directory.path());

    assert_eq!(
        report.templates.len(),
        1,
        "only the valid template may load"
    );
    assert_eq!(report.templates[0].id, "summarize");
    assert_eq!(report.templates[0].allowed_tools, vec!["file".to_string()]);
    assert_eq!(
        report.templates[0].required_capabilities,
        Vec::<String>::new()
    );
    assert_eq!(
        report.templates[0].input_schema,
        json!({
            "type": "object",
            "properties": {"input": {"type": "string"}},
            "required": ["input"],
            "additionalProperties": false
        })
    );
    assert_eq!(
        report.diagnostics.len(),
        1,
        "invalid template must be reported"
    );
    assert!(
        report.diagnostics[0].source.ends_with("unsafe"),
        "diagnostic must name the rejected source: {:?}",
        report.diagnostics[0].source
    );
    assert!(
        report.diagnostics[0].message.contains("code"),
        "diagnostic must explain the rejected field: {}",
        report.diagnostics[0].message
    );
}

#[test]
fn missing_source_directory_is_reported_as_a_diagnostic() {
    let directory = tempfile::tempdir().expect("temp dir");

    let report = load_skill_templates_from_dir(&directory.path().join("missing"));

    assert!(report.templates.is_empty());
    assert_eq!(report.diagnostics.len(), 1);
}
