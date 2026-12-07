// SPDX-License-Identifier: AGPL-3.0-or-later
//! The fragment state table (`combat/fragment-states.json`, made by `fragment_states.py` of the
//! private tools repository's `slayer-states/`, read here): per player fragment, the Slayer
//! layer and state the client plays it in.
//!
//! The client picks a layer's state each frame by compiled script code (the first state, by
//! number, whose compiled condition holds), and no game data file holds the relation (findings
//! `2026-12-03-cage-engine.md` of the research repository, sections 3 and 7). This table is its
//! measured result in the retail captures: a fragment plays in one state in 99.85 % of 1.42 M
//! starts, with 0 misses against the client traces of 2026-12-03. States are counted from 0, as
//! the client counts (the wire number less one). Layer 0 holds states 0 to 30, layer 1 states
//! 32 to 44 (44: no upper-body action), layer 2 state 45, layer 3 state 31 (Observed: each
//! state's own code names its number and layer).
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::layout::{ContentLayout, FRAGMENT_STATES};

/// A bad table file.
#[derive(Debug, thiserror::Error)]
pub enum FragmentStatesError {
    /// The file cannot be read.
    #[error("fragment state table {path}: {source}")]
    Io {
        /// The file.
        path: PathBuf,
        /// Why.
        source: std::io::Error,
    },
    /// The file is not the table's JSON.
    #[error("fragment state table: {0}")]
    Json(#[from] serde_json::Error),
}

/// The layer and state of one fragment.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FragmentState {
    /// The fragment.
    pub fragment: String,
    /// The Slayer layer (0 to 3).
    pub layer: u8,
    /// The state, counted from 0.
    pub state: u8,
    /// Its retail starts on that layer.
    pub starts: u64,
    /// The share of those starts in `state`.
    pub share: f32,
}

/// The table.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct FragmentStates {
    /// One row per fragment and layer.
    pub fragments: Vec<FragmentState>,
}

impl FragmentStates {
    /// Reads the table text `text`.
    ///
    /// # Errors
    ///
    /// Returns the JSON error when `text` is not the table.
    pub fn parse(text: &str) -> Result<Self, FragmentStatesError> {
        Ok(serde_json::from_str(text)?)
    }

    /// The table of `layout`.
    ///
    /// # Errors
    ///
    /// Returns [`FragmentStatesError`] when the file is missing or bad.
    pub fn load(layout: &ContentLayout) -> Result<Self, FragmentStatesError> {
        let path = layout.file(FRAGMENT_STATES);
        let text = std::fs::read_to_string(&path)
            .map_err(|source| FragmentStatesError::Io { path, source })?;
        Self::parse(&text)
    }

    /// The layer and state fragment `fragment` (any case) plays in: of its rows, the one with
    /// the most retail starts; `None` when the table has none.
    #[must_use]
    pub fn of(&self, fragment: &str) -> Option<(u8, u8)> {
        self.fragments
            .iter()
            .filter(|row| row.fragment.eq_ignore_ascii_case(fragment))
            .max_by_key(|row| row.starts)
            .map(|row| (row.layer, row.state))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fragment_plays_in_the_layer_and_state_most_of_its_starts_used() {
        const TABLE: &str = r#"{"fragments": [
            {"fragment": "Idle", "layer": 0, "state": 30, "starts": 128051, "share": 0.986},
            {"fragment": "Aim", "layer": 2, "state": 45, "starts": 62604, "share": 1.0},
            {"fragment": "Aim", "layer": 1, "state": 35, "starts": 12, "share": 1.0}
        ]}"#;
        let table = FragmentStates::parse(TABLE).expect("table");
        assert_eq!(table.of("idle"), Some((0, 30)));
        assert_eq!(table.of("Aim"), Some((2, 45)), "the layer of most starts");
        assert_eq!(table.of("Dance"), None);
    }
}
