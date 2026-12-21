//! Panel descriptors and the single mutually exclusive overlay slot.
//!
//! Each overlay panel is registered once through a [`PanelDescriptor`] that
//! carries its title copy key and Escape behavior. The render tree guarantees
//! at most one overlay is active at a time; [`NativeChat::active_panel`]
//! resolves that single slot. Opening a new panel closes every other one.

use super::NativeChat;

/// Identifies one registered overlay panel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PanelKind {
    /// Tool catalog picker over the composer.
    ToolCatalog,
    /// Runtime diagnostics / log projection.
    Diagnostics,
    /// Models, governance proposals, ECC review and appearance DIY.
    Settings,
    /// Bound agent registry and target-agent binding.
    Agents,
    /// Workspace root and managed roots.
    Workspace,
    /// Memory browser (short/long term, context preview).
    Memory,
    /// Thread search list.
    ThreadSearch,
    /// Tag editor attached to a thread.
    TagEditor,
    /// Thread actions confirmation (e.g. clear history).
    ThreadActions,
}

/// Static metadata for one registered panel.
#[derive(Clone, Copy, Debug)]
pub(super) struct PanelDescriptor {
    pub kind: PanelKind,
    /// I18n key for the panel header, when the panel exposes one.
    pub title_key: Option<&'static str>,
    /// Whether Escape closes this panel.
    pub escape_closes: bool,
}

/// The descriptor registry. New panels register here instead of adding a
/// dedicated render branch and key-binding pair.
pub(super) fn panel_registry() -> &'static [PanelDescriptor] {
    &[
        PanelDescriptor {
            kind: PanelKind::ToolCatalog,
            title_key: None,
            escape_closes: true,
        },
        PanelDescriptor {
            kind: PanelKind::Diagnostics,
            title_key: Some("diag.title"),
            escape_closes: true,
        },
        PanelDescriptor {
            kind: PanelKind::Settings,
            title_key: Some("settings.title"),
            escape_closes: true,
        },
        PanelDescriptor {
            kind: PanelKind::Agents,
            title_key: Some("agents.title"),
            escape_closes: true,
        },
        PanelDescriptor {
            kind: PanelKind::Workspace,
            title_key: Some("workspace.title"),
            escape_closes: true,
        },
        PanelDescriptor {
            kind: PanelKind::Memory,
            title_key: None,
            escape_closes: true,
        },
        PanelDescriptor {
            kind: PanelKind::ThreadSearch,
            title_key: None,
            escape_closes: true,
        },
        PanelDescriptor {
            kind: PanelKind::TagEditor,
            title_key: None,
            escape_closes: true,
        },
        PanelDescriptor {
            kind: PanelKind::ThreadActions,
            title_key: None,
            escape_closes: true,
        },
    ]
}

impl NativeChat {
    /// Resolve the single open overlay panel, if any. The overlay slot is
    /// mutually exclusive: at most one variant is active.
    pub(super) fn active_panel(&self) -> Option<PanelKind> {
        if self.show_tool_catalog {
            Some(PanelKind::ToolCatalog)
        } else if self.diagnostics.is_some() {
            Some(PanelKind::Diagnostics)
        } else if self.settings.is_some() {
            Some(PanelKind::Settings)
        } else if self.agents.is_some() {
            Some(PanelKind::Agents)
        } else if self.workspace_panel.is_some() {
            Some(PanelKind::Workspace)
        } else if self.memory_search.is_some() {
            Some(PanelKind::Memory)
        } else if self.search.is_some() {
            Some(PanelKind::ThreadSearch)
        } else if self.tag_editor.is_some() {
            Some(PanelKind::TagEditor)
        } else if self.thread_actions.is_some() {
            Some(PanelKind::ThreadActions)
        } else {
            None
        }
    }

    /// Look up the descriptor for the active panel, if one is registered.
    pub(super) fn active_panel_descriptor(&self) -> Option<&'static PanelDescriptor> {
        self.active_panel().and_then(|kind| {
            panel_registry()
                .iter()
                .find(|descriptor| descriptor.kind == kind)
        })
    }
}
