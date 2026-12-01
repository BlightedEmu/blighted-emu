// SPDX-License-Identifier: AGPL-3.0-or-later
//! The seasonal spawn groups (`open-world/seasonal-spawns.json`, written by `content-tool
//! seasonal-spawns`, read by the open world sims): the area spawners of the open world level that
//! place plain objects (no encounters) while a season's schedule is open. Each group is one
//! capital of the level with its spawner's live count and respawn range, the slice it spawns and
//! the world place of each of its locations.
//!
//! Observed (build 25810808): the open world has 14 capitals whose slice file name starts with
//! `wintconv_activity_lostpresent_spawngroup_standard_zone`, the Winter Convergence "lost present"
//! zones. Each slice has one area spawner (`m_liveCount` 70 to 138, respawn range 180 to 180 s,
//! spawn on enable, maintain population) of one alias asset with one entry
//! (`winterconv_activity_lostpresent_standard_00.dynamicslice`), over 100 to 199 location
//! entities (2035 in all). The capital at 9238, 3169, 73 has a location at 137.34, -568.66, 6.63 in its frame:
//! a retail present stood at 9375.34, 2600.34.

use std::path::{Path, PathBuf};

use nw_content::layout::{ContentLayout, SEASONAL_SPAWNS, write_atomic};
use serde::{Deserialize, Serialize};

/// One place an area spawner spawns at.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SpawnLocation {
    /// World metres.
    pub position: [f32; 3],
    /// Degrees counter-clockwise from the x axis.
    pub yaw_deg: f32,
}

/// One seasonal area spawner of the open world.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SeasonalSpawnGroup {
    /// The `ScheduleData` id that opens the group (`EventWinter`).
    pub schedule: String,
    /// The spawner entity's name.
    pub name: String,
    /// The pak path of the slice it spawns (the one entry of its alias asset).
    pub slice: String,
    /// `m_liveCount`: how many spawns it keeps alive.
    pub live_count: u32,
    /// `m_minRespawnRange` and `m_maxRespawnRange`, seconds.
    pub respawn_s: [f32; 2],
    /// The places it spawns at.
    pub locations: Vec<SpawnLocation>,
}

/// The seasonal spawn groups of the open world.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SeasonalSpawns {
    /// The groups, in capital order.
    pub groups: Vec<SeasonalSpawnGroup>,
}

/// Why the file cannot be read or written.
#[derive(Debug, thiserror::Error)]
pub enum SeasonalSpawnsError {
    /// The file cannot be read or written.
    #[error("{path}: {source}")]
    Io {
        /// The file.
        path: PathBuf,
        /// Why.
        source: std::io::Error,
    },
    /// The file is not seasonal spawn groups.
    #[error("{path}: {source}")]
    Json {
        /// The file.
        path: PathBuf,
        /// Why.
        source: serde_json::Error,
    },
}

impl SeasonalSpawns {
    /// The table of `groups`.
    pub fn of(groups: impl IntoIterator<Item = SeasonalSpawnGroup>) -> Self {
        Self {
            groups: groups.into_iter().collect(),
        }
    }

    /// Reads the file of `layout`.
    ///
    /// # Errors
    ///
    /// Returns [`SeasonalSpawnsError`] when the file is missing, cannot be read or is not
    /// seasonal spawn groups.
    pub fn load(layout: &ContentLayout) -> Result<Self, SeasonalSpawnsError> {
        let path = layout.file(SEASONAL_SPAWNS);
        let bytes = std::fs::read(&path).map_err(|source| SeasonalSpawnsError::Io {
            path: path.clone(),
            source,
        })?;
        serde_json::from_slice(&bytes).map_err(|source| SeasonalSpawnsError::Json { path, source })
    }

    /// Writes the file to `path`.
    ///
    /// # Errors
    ///
    /// Returns [`SeasonalSpawnsError`] when a value cannot be written or the file cannot be.
    pub fn write(&self, path: &Path) -> Result<(), SeasonalSpawnsError> {
        let text =
            serde_json::to_string_pretty(self).map_err(|source| SeasonalSpawnsError::Json {
                path: path.to_path_buf(),
                source,
            })?;
        write_atomic(path, text.as_bytes()).map_err(|source| SeasonalSpawnsError::Io {
            path: path.to_path_buf(),
            source,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A cut of the first lost present zone group.
    fn lost_presents() -> SeasonalSpawnGroup {
        SeasonalSpawnGroup {
            schedule: "EventWinter".to_owned(),
            name: "AreaSpawner".to_owned(),
            slice: "slices/holiday/winterconvergence/activities/lostpresent/\
                    winterconv_activity_lostpresent_standard_00.dynamicslice"
                .to_owned(),
            live_count: 105,
            respawn_s: [180.0, 180.0],
            locations: vec![SpawnLocation {
                position: [9375.343, 2600.343, 79.63],
                yaw_deg: 90.0,
            }],
        }
    }

    #[test]
    fn the_file_round_trips_and_a_missing_file_is_an_error() {
        let table = SeasonalSpawns::of([lost_presents()]);
        let dir = tempfile::tempdir().expect("dir");
        let layout = ContentLayout::new(dir.path(), "1");
        table.write(&layout.file(SEASONAL_SPAWNS)).expect("write");
        assert_eq!(SeasonalSpawns::load(&layout).expect("load"), table);
        assert!(matches!(
            SeasonalSpawns::load(&ContentLayout::new(dir.path(), "none")),
            Err(SeasonalSpawnsError::Io { .. })
        ));
    }
}
