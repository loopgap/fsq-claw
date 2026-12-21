//! Schema-driven settings descriptors.
//!
//! The settings form is described by a [`FieldDescriptor`] table derived
//! from the durable `Config`/`ConfigPatch` shape. The render layer groups
//! descriptors by [`FieldSection`] and picks a control from [`FieldKind`];
//! adding a new configuration field means adding one descriptor row here, not
//! a hand-written UI branch.
//!
//! Two lanes are declared per field:
//!
//! * [`FieldLane::Editable`] — DIY configuration the user can change through
//!   the governance/patch chain.
//! * [`FieldLane::ReadOnly`] — runtime projection (snapshot, availability,
//!   ECC) that must not be presented as editable.

/// Logical grouping used to section the settings form.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FieldSection {
    /// Bound agent: model, streaming preference.
    Agent,
    /// Appearance DIY: theme, timestamps, compact, locale, layout metrics.
    Appearance,
    /// Workspace projection: root and managed roots.
    Workspace,
}

/// Control kind selected by the descriptor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FieldKind {
    /// On/off boolean toggle.
    Bool,
    /// `light` / `dark` / `system` theme choice.
    ThemeChoice,
    /// `en` / `zh-CN` locale choice.
    LocaleChoice,
    /// Numeric layout metric (readout; inline number edit is a tracked remainder).
    Number,
    /// Plain read-only text.
    Text,
}

/// Which lane a field belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FieldLane {
    /// Editable DIY lane: the control can dispatch a configuration patch.
    Editable,
    /// Read-only runtime projection: rendered as a value, never a control.
    ReadOnly,
}

/// One describable configuration field.
#[derive(Clone, Copy, Debug)]
pub(super) struct FieldDescriptor {
    /// Dotted config patch path, e.g. `gui.theme`.
    pub path: &'static str,
    /// I18n key for the field label.
    pub label_key: &'static str,
    /// Control kind the render layer should mount.
    pub kind: FieldKind,
    /// Lane this field belongs to.
    pub lane: FieldLane,
    /// Whether a change requires a runtime restart (cold field).
    pub restart_required: bool,
    /// Section the field is grouped under.
    pub section: FieldSection,
}

/// The descriptor table derived from `Config`/`ConfigPatch`.
pub(super) fn field_descriptors() -> &'static [FieldDescriptor] {
    &[
        FieldDescriptor {
            path: "gui.theme",
            label_key: "settings.theme",
            kind: FieldKind::ThemeChoice,
            lane: FieldLane::Editable,
            restart_required: false,
            section: FieldSection::Appearance,
        },
        FieldDescriptor {
            path: "gui.show_timestamps",
            label_key: "settings.timestamps",
            kind: FieldKind::Bool,
            lane: FieldLane::Editable,
            restart_required: false,
            section: FieldSection::Appearance,
        },
        FieldDescriptor {
            path: "gui.compact_mode",
            label_key: "settings.compact",
            kind: FieldKind::Bool,
            lane: FieldLane::Editable,
            restart_required: false,
            section: FieldSection::Appearance,
        },
        FieldDescriptor {
            path: "gui.locale",
            label_key: "settings.locale",
            kind: FieldKind::LocaleChoice,
            lane: FieldLane::Editable,
            restart_required: false,
            section: FieldSection::Appearance,
        },
        FieldDescriptor {
            path: "gui.font_size",
            label_key: "settings.fontSize",
            kind: FieldKind::Number,
            lane: FieldLane::Editable,
            restart_required: false,
            section: FieldSection::Appearance,
        },
        FieldDescriptor {
            path: "gui.sidebar_width",
            label_key: "settings.sidebarWidth",
            kind: FieldKind::Number,
            lane: FieldLane::Editable,
            restart_required: false,
            section: FieldSection::Appearance,
        },
        FieldDescriptor {
            path: "workspace.root",
            label_key: "settings.workspaceRoot",
            kind: FieldKind::Text,
            lane: FieldLane::ReadOnly,
            restart_required: false,
            section: FieldSection::Workspace,
        },
        FieldDescriptor {
            path: "workspace.managed_roots",
            label_key: "settings.managedRoots",
            kind: FieldKind::Text,
            lane: FieldLane::ReadOnly,
            restart_required: false,
            section: FieldSection::Workspace,
        },
        FieldDescriptor {
            path: "agent.model",
            label_key: "settings.model",
            kind: FieldKind::Text,
            lane: FieldLane::ReadOnly,
            restart_required: false,
            section: FieldSection::Agent,
        },
        FieldDescriptor {
            path: "agent.stream",
            label_key: "settings.streaming",
            kind: FieldKind::Bool,
            lane: FieldLane::ReadOnly,
            restart_required: false,
            section: FieldSection::Agent,
        },
    ]
}

/// Descriptors belonging to one section, in table order.
pub(super) fn fields_in_section(section: FieldSection) -> Vec<&'static FieldDescriptor> {
    field_descriptors()
        .iter()
        .filter(|descriptor| descriptor.section == section)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_descriptor_has_a_resolvable_label() {
        for descriptor in field_descriptors() {
            assert!(!descriptor.label_key.is_empty());
            assert!(!descriptor.path.is_empty());
        }
    }

    #[test]
    fn editable_appearance_fields_are_declared() {
        let appearance = fields_in_section(FieldSection::Appearance);
        assert!(appearance.iter().any(|d| d.path == "gui.theme"));
        assert!(appearance.iter().any(|d| d.path == "gui.show_timestamps"));
        assert!(appearance.iter().any(|d| d.path == "gui.compact_mode"));
        assert!(appearance.iter().all(|d| d.lane == FieldLane::Editable));
    }

    #[test]
    fn workspace_projection_is_read_only() {
        let workspace = fields_in_section(FieldSection::Workspace);
        assert!(workspace.iter().all(|d| d.lane == FieldLane::ReadOnly));
    }
}
