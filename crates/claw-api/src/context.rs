//! Context selection metadata shared by runtime and presentation layers.

use serde::{Deserialize, Serialize};

/// Source lane for one context item.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ContextOrigin {
    RuntimeContract,
    UserRequest,
    Assistant,
    Tool,
    RetrievedMemory,
    VerifiedSummary,
    WorkspaceMap,
    Candidate,
}

/// Trust label. Untrusted and candidate lanes can never become pinned/system
/// instructions merely because a model or plugin emits stronger language.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum ContextTrust {
    UntrustedRetrieved,
    Candidate,
    External,
    Verified,
    HostTrusted,
}

/// Explainable metadata attached to a context candidate.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ContextItem {
    pub origin: ContextOrigin,
    pub trust: ContextTrust,
    pub priority: u8,
    pub token_cost: usize,
    pub run_id: String,
    pub source_fingerprint: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub atomic_group: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub selection_reason: Option<String>,
}

impl ContextItem {
    /// Construct a retrieved-memory item in the non-pinned untrusted lane.
    #[must_use]
    pub fn retrieved_memory(
        run_id: impl Into<String>,
        source_fingerprint: impl Into<String>,
        token_cost: usize,
    ) -> Self {
        Self {
            origin: ContextOrigin::RetrievedMemory,
            trust: ContextTrust::UntrustedRetrieved,
            priority: 0,
            token_cost,
            run_id: run_id.into(),
            source_fingerprint: source_fingerprint.into(),
            atomic_group: None,
            selection_reason: Some("retrieved evidence; evictable and never pinned".to_string()),
        }
    }

    /// Whether this item may participate in the pinned/system lane.
    #[cfg(test)] // 生产代码未调用，仅本文件测试断言使用
    #[must_use]
    pub fn may_be_pinned(&self) -> bool {
        !matches!(
            self.origin,
            ContextOrigin::RetrievedMemory | ContextOrigin::Candidate
        ) && matches!(
            self.trust,
            ContextTrust::HostTrusted | ContextTrust::Verified
        )
    }

    /// Set a bounded, user-visible reason for keeping this item.
    #[must_use]
    pub fn with_selection_reason(mut self, reason: impl Into<String>) -> Self {
        self.selection_reason = Some(reason.into());
        self
    }
}

/// One symbol/call-edge entry produced by a local structural index.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WorkspaceMapEntry {
    pub path: String,
    pub symbol: String,
    pub signature: String,
    #[serde(default)]
    pub references: Vec<String>,
    pub token_cost: usize,
}

/// Bounded repository-map projection for code tasks.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WorkspaceMap {
    pub source_fingerprint: String,
    #[serde(default)]
    pub entries: Vec<WorkspaceMapEntry>,
}

impl WorkspaceMap {
    /// Select relevant entries without sending the whole repository to a
    /// provider. Ordering is deterministic after lexical relevance scoring.
    #[must_use]
    pub fn select(
        &self,
        query: &str,
        run_id: &str,
        max_tokens: usize,
    ) -> Vec<WorkspaceMapSelection> {
        let terms: Vec<String> = query
            .split(|character: char| !character.is_alphanumeric() && character != '_')
            .filter(|term| !term.is_empty())
            .map(|term| term.to_ascii_lowercase())
            .collect();
        let mut ranked: Vec<(usize, usize, &WorkspaceMapEntry)> = self
            .entries
            .iter()
            .map(|entry| {
                let haystack = format!(
                    "{} {} {} {}",
                    entry.path,
                    entry.symbol,
                    entry.signature,
                    entry.references.join(" ")
                )
                .to_ascii_lowercase();
                let score = terms
                    .iter()
                    .filter(|term| haystack.contains(term.as_str()))
                    .count();
                (score, entry.token_cost, entry)
            })
            .filter(|(score, _, _)| *score > 0)
            .collect();
        ranked.sort_by(|left, right| {
            right
                .0
                .cmp(&left.0)
                .then_with(|| left.1.cmp(&right.1))
                .then_with(|| left.2.path.cmp(&right.2.path))
                .then_with(|| left.2.symbol.cmp(&right.2.symbol))
        });

        let mut used = 0usize;
        ranked
            .into_iter()
            .filter_map(|(score, token_cost, entry)| {
                let next = used.saturating_add(token_cost);
                if next > max_tokens {
                    return None;
                }
                used = next;
                Some(WorkspaceMapSelection {
                    entry: entry.clone(),
                    context: ContextItem {
                        origin: ContextOrigin::WorkspaceMap,
                        trust: ContextTrust::Verified,
                        priority: score.min(u8::MAX as usize) as u8,
                        token_cost,
                        run_id: run_id.to_string(),
                        source_fingerprint: self.source_fingerprint.clone(),
                        atomic_group: None,
                        selection_reason: Some(format!(
                            "workspace-map relevance score {score}; retained under hard budget"
                        )),
                    },
                })
            })
            .collect()
    }
}

/// Selected map entry plus the same metadata shown to context diagnostics.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WorkspaceMapSelection {
    pub entry: WorkspaceMapEntry,
    pub context: ContextItem,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retrieved_memory_is_never_pinnable() {
        let item = ContextItem::retrieved_memory("run", "sha256:memory", 12);
        assert_eq!(item.trust, ContextTrust::UntrustedRetrieved);
        assert!(!item.may_be_pinned());
        assert!(item.selection_reason.is_some());

        let forged = ContextItem {
            trust: ContextTrust::HostTrusted,
            ..item
        };
        assert!(!forged.may_be_pinned());
    }

    #[test]
    fn workspace_map_selection_is_relevant_and_budgeted() {
        let map = WorkspaceMap {
            source_fingerprint: "sha256:index".to_string(),
            entries: vec![
                WorkspaceMapEntry {
                    path: "src/agent.rs".to_string(),
                    symbol: "process_loop".to_string(),
                    signature: "fn process_loop()".to_string(),
                    references: vec!["tool_registry".to_string()],
                    token_cost: 10,
                },
                WorkspaceMapEntry {
                    path: "src/other.rs".to_string(),
                    symbol: "unrelated".to_string(),
                    signature: "fn unrelated()".to_string(),
                    references: Vec::new(),
                    token_cost: 10,
                },
            ],
        };
        let selected = map.select("process tool_registry", "run-1", 10);
        assert_eq!(selected.len(), 1);
        assert_eq!(selected[0].entry.symbol, "process_loop");
        assert_eq!(selected[0].context.origin, ContextOrigin::WorkspaceMap);
    }
}
