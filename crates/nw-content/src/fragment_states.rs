// SPDX-License-Identifier: AGPL-3.0-or-later
//! The fragment state table (`combat/fragment-states.json`, made by `fragment_states.py` of the
//! private tools repository's `slayer-states/`, read here): per player fragment, the Slayer
//! layer and state the client plays it in.
//!
//! The client picks a layer's state each frame by compiled script code (the first state, by
//! number, whose compiled condition holds), and no game data file holds the relation (findings
//! `2026-12-03-cage-engine.md` of the research repository, sections 3 and 7). This table is its
//! measured result in the retail captures: a fragment plays in one state in 99.85 % of 1.42 M
//! starts, with 0 misses against the client traces of 2026-12-03. The table has a row for each
//! state that holds at least 1 % of a fragment's starts on a layer: `Idle` plays in state 30,
//! and in state 23 when it is the talk case of `CommittedInteraction` (1,773 starts, 1.4 %;
//! live 2026-12-08: the client kept 23 there). States are counted from 0, as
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
    /// Its retail starts on that layer in `state`.
    pub starts: u64,
    /// The share of its retail starts on that layer that are in `state`.
    pub share: f32,
}

/// The table.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct FragmentStates {
    /// One row per fragment, layer and state.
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

    /// True when retail played fragment `fragment` (any case) in state `state` of layer `layer`.
    #[must_use]
    pub fn plays_in(&self, fragment: &str, layer: u8, state: u8) -> bool {
        self.fragments.iter().any(|row| {
            row.layer == layer && row.state == state && row.fragment.eq_ignore_ascii_case(fragment)
        })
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

    #[test]
    fn a_fragment_plays_in_every_state_the_table_has_a_row_for() {
        const TABLE: &str = r#"{"fragments": [
            {"fragment": "Idle", "layer": 0, "state": 23, "starts": 1773, "share": 0.014},
            {"fragment": "Idle", "layer": 0, "state": 30, "starts": 126278, "share": 0.986}
        ]}"#;
        let table = FragmentStates::parse(TABLE).expect("table");
        assert_eq!(table.of("Idle"), Some((0, 30)), "the state of most starts");
        assert!(table.plays_in("idle", 0, 23));
        assert!(table.plays_in("Idle", 0, 30));
        assert!(!table.plays_in("Idle", 0, 25));
        assert!(!table.plays_in("Idle", 1, 23));
    }
}
