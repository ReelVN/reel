// Copyright 2026 the Xilem Authors
// SPDX-License-Identifier: Apache-2.0

/// The widget states that drive styling.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ClassSet {
    pub(crate) is_hovered: bool,
    pub(crate) is_active: bool,
    pub(crate) is_disabled: bool,
    pub(crate) has_focus_target: bool,
}

/// A series of changes that need to be applied to a [`ClassSet`] during the next
/// `update_props` pass.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ClassSetDiff {
    // None = no change; Some(v) = set this flag to v
    pub(crate) is_hovered: Option<bool>,
    pub(crate) is_active: Option<bool>,
    pub(crate) is_disabled: Option<bool>,
    pub(crate) has_focus_target: Option<bool>,
}

// ---

impl ClassSet {
    pub(crate) fn apply(&mut self, diff: &ClassSetDiff) {
        if let Some(v) = diff.is_hovered {
            self.is_hovered = v;
        }
        if let Some(v) = diff.is_active {
            self.is_active = v;
        }
        if let Some(v) = diff.is_disabled {
            self.is_disabled = v;
        }
        if let Some(v) = diff.has_focus_target {
            self.has_focus_target = v;
        }
    }
}
