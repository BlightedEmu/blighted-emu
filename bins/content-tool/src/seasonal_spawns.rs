// SPDX-License-Identifier: AGPL-3.0-or-later
//! `content-tool seasonal-spawns`: the seasonal spawn group file ([`nw_world::seasonal_spawns`])
//! from the game paks: every capital of the open world whose slice file name starts with a
//! prefix of [`SEASONAL_GROUPS`], with the area spawner of its slice, the one slice of that
//! spawner's alias asset and the world place of each of its locations (the capital's placement
//! after the location's place in the slice, as `dungeon-scripts` places its spawn groups).
//!
//! Observed (build 25810808): 14 capitals of `newworld_vitaeeterna` place a
//! `wintconv_activity_lostpresent_spawngroup_standard_zone_*` slice (for example
//! `CoatGen\\b4ae6928\wintconv_activity_lostpresent_spawngroup_standard_zone_1538452313` at 9238,
//! 3169, 73, no rotation). Each holds one entity with an area spawner of the alias
//! `alias_winterconv_lostpresent_standard.aliasasset` (one entry at 100 %:
//! `winterconv_activity_lostpresent_standard_00.dynamicslice`) over 100 to 199 location
//! entities, with `m_liveCount` 70 to 138, a respawn range of 180 to 180 s, spawn on enable and
//! maintain population. The location at 137.34, -568.66, 6.63 of the zone at 9238, 3169, 73 is
//! where a retail present stood (9375.34, 2600.34).
//!
//! The schedule id of each row is this server's switch: the retail slices hold no schedule
//! constraint. Retail showed two such presents on 2026-11-30, in the Winter Convergence event.

use std::path::PathBuf;

use nw_content::layout::{ContentLayout, OPEN_WORLD_LEVEL, SEASONAL_SPAWNS};
use nw_world::level_script::{ScriptEntity, SliceScript, SpawnerKind, SpawnerRules, Transform};
use nw_world::seasonal_spawns::{SeasonalSpawnGroup, SeasonalSpawns, SpawnLocation};

use crate::collision::PakIndex;
use crate::dungeon_scripts::{
    PakSlices, SliceSource, file_name, position_of, read_alias, read_script, script_placements,
};
use crate::error::ToolError;

/// The seasonal spawn groups: the start of the slice file name (lower case) of a group's capital
/// and the `ScheduleData` id that opens the group.
pub const SEASONAL_GROUPS: [(&str, &str); 1] = [(
    "wintconv_activity_lostpresent_spawngroup_standard_zone",
    "EventWinter",
)];

/// What `seasonal-spawns` wrote.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SeasonalSpawnsReport {
    /// The file.
    pub path: PathBuf,
    /// The capitals of a seasonal group prefix.
    pub capitals: usize,
    /// The groups written.
    pub groups: usize,
    /// The locations of all groups.
    pub locations: usize,
    /// Capitals left out: no area spawner, or an alias without exactly one entry.
    pub skipped: usize,
    /// Slice or alias paths named but not in the paks.
    pub missing_slices: Vec<String>,
}

/// The schedule id of the seasonal group whose capital places the slice at `path`, if any.
pub fn schedule_of(path: &str) -> Option<&'static str> {
    let file = file_name(path).to_lowercase();
    SEASONAL_GROUPS
        .iter()
        .find(|(prefix, _)| file.starts_with(prefix))
        .map(|(_, schedule)| *schedule)
}

/// The world place of a location at `local` in the frame of a capital placed at `capital`.
#[allow(clippy::cast_possible_truncation, reason = "degrees")]
pub fn spawn_location(capital: &Transform, local: &Transform) -> SpawnLocation {
    let place = capital.then(local);
    SpawnLocation {
        position: position_of(&place),
        yaw_deg: place.yaw_degrees() as f32,
    }
}

/// The first entity of `script` with an area spawner, with its spawn rules.
pub fn area_spawner(script: &SliceScript) -> Option<(&ScriptEntity, SpawnerRules)> {
    script.entities.iter().find_map(|entity| {
        entity.spawner.as_ref()?;
        let rules = entity
            .rules
            .filter(|rules| rules.kind == SpawnerKind::Area)?;
        Some((entity, rules))
    })
}

/// The group of `spawner` (an entity of `script` with area `rules`) of schedule `schedule`
/// that spawns `slice`, placed at `capital`.
pub fn spawn_group(
    schedule: &str,
    script: &SliceScript,
    (spawner, rules): (&ScriptEntity, SpawnerRules),
    slice: String,
    capital: &Transform,
) -> SeasonalSpawnGroup {
    let locations = spawner
        .spawner
        .iter()
        .flat_map(|spawner| &spawner.locations)
        .map(|location| spawn_location(capital, &script.placement_of(*location)))
        .collect();
    SeasonalSpawnGroup {
        schedule: schedule.to_owned(),
        name: spawner.name.clone(),
        slice,
        live_count: rules.live_count,
        respawn_s: rules.respawn_s,
        locations,
    }
}

/// Writes the seasonal spawn group file of `layout` from the paks of `index`.
///
/// # Errors
///
/// Returns [`ToolError`] when a capitals file, a slice or an alias asset cannot be read, or the
/// file cannot be written.
pub fn build_seasonal_spawns(
    index: &PakIndex,
    layout: &ContentLayout,
) -> Result<SeasonalSpawnsReport, ToolError> {
    let mut slices = PakSlices::new(index);
    let mut report = SeasonalSpawnsReport::default();
    let mut groups = Vec::new();
    for (path, capital) in
        script_placements(index, OPEN_WORLD_LEVEL, |path| schedule_of(path).is_some())?
    {
        report.capitals += 1;
        let Some(schedule) = schedule_of(&path) else {
            continue;
        };
        let Some(script) = read_script(&mut slices, &path, &mut report.missing_slices)? else {
            continue;
        };
        let Some((spawner, rules)) = area_spawner(&script) else {
            report.skipped += 1;
            continue;
        };
        let Some(alias) = spawner
            .spawner
            .as_ref()
            .and_then(|spawner| spawner.alias.as_ref())
        else {
            report.skipped += 1;
            continue;
        };
        let alias_path = slices.asset_path(alias)?;
        let entries = read_alias(&mut slices, &alias_path, &mut report.missing_slices)?;
        let [one_entry] = entries.as_slice() else {
            report.skipped += 1;
            continue;
        };
        let slice = slices.asset_path(&one_entry.slice)?;
        let group = spawn_group(schedule, &script, (spawner, rules), slice, &capital);
        report.locations += group.locations.len();
        groups.push(group);
    }
    let table = SeasonalSpawns::of(groups);
    report.groups = table.groups.len();
    report.path = layout.file(SEASONAL_SPAWNS);
    table.write(&report.path)?;
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use nw_world::level_script::{AssetRef, Spawner};

    /// The capital of the first lost present zone (9238, 3169, 73, no rotation).
    const ZONE_PLACE: [f32; 3] = [9238.0, 3169.0, 73.0];
    /// No rotation (x, y, z, w).
    const NO_ROTATION: [f32; 4] = [0.0, 0.0, 0.0, 1.0];
    /// A quarter turn about z (x, y, z, w).
    const QUARTER_TURN: [f32; 4] = [
        0.0,
        0.0,
        std::f32::consts::FRAC_1_SQRT_2,
        std::f32::consts::FRAC_1_SQRT_2,
    ];
    /// The scale of a capital.
    const UNIT: f32 = 1.0;
    /// The location of the retail present in the zone's frame.
    const PRESENT_LOCAL: [f32; 3] = [137.342_773_437_5, -568.657_226_562_5, 6.63];
    /// Where the retail present stood (x, y).
    const RETAIL_PRESENT: [f32; 2] = [9375.34, 2600.34];
    /// How far a computed place may be from the retail one, metres.
    const PLACE_TOLERANCE_M: f32 = 0.01;
    /// How far a computed yaw may be from the expected one, degrees.
    const YAW_TOLERANCE_DEG: f32 = 0.01;
    /// A quarter turn, degrees.
    const QUARTER_TURN_DEG: f32 = 90.0;
    /// The location entities of the cut zone.
    const LOCATION_IDS: [u64; 2] = [11, 12];
    /// The spawner entity of the cut zone.
    const SPAWNER_ID: u64 = 10;
    /// The live count of the cut zone.
    const LIVE_COUNT: u32 = 105;
    /// The respawn range of the cut zone, seconds.
    const RESPAWN_S: [f32; 2] = [180.0, 180.0];

    fn rules(kind: SpawnerKind) -> SpawnerRules {
        SpawnerRules {
            kind,
            live_count: LIVE_COUNT,
            respawn_s: RESPAWN_S,
            spawn_on_enable: true,
            respawn_after_death: false,
            maintain_population: true,
        }
    }

    fn located(id: u64, local: Transform) -> ScriptEntity {
        ScriptEntity {
            id,
            name: format!("Location{id}"),
            local,
            ..ScriptEntity::default()
        }
    }

    /// A cut lost present zone: one area spawner over two locations, the first a quarter turn.
    fn zone(kind: SpawnerKind) -> SliceScript {
        let spawner = ScriptEntity {
            id: SPAWNER_ID,
            name: "AreaSpawner".to_owned(),
            spawner: Some(Spawner {
                alias: Some(AssetRef::default()),
                locations: LOCATION_IDS.to_vec(),
                ..Spawner::default()
            }),
            rules: Some(rules(kind)),
            ..ScriptEntity::default()
        };
        SliceScript {
            entities: vec![
                spawner,
                located(
                    LOCATION_IDS[0],
                    Transform::placed(PRESENT_LOCAL, QUARTER_TURN, UNIT),
                ),
                located(LOCATION_IDS[1], Transform::default()),
            ],
        }
    }

    #[test]
    fn a_lost_present_zone_slice_opens_with_the_winter_schedule() {
        assert_eq!(
            schedule_of(
                "coatgen/b4ae6928/wintconv_activity_lostpresent_spawngroup_standard_zone_1538452313.dynamicslice"
            ),
            Some("EventWinter")
        );
        assert_eq!(
            schedule_of(
                "coatgen/x/WintConv_Activity_LostPresent_SpawnGroup_Standard_Zone_1.dynamicslice"
            ),
            Some("EventWinter"),
            "any case"
        );
        assert_eq!(
            schedule_of("coatgen/x/worldevent_spawngroup_single_master_1.dynamicslice"),
            None
        );
        assert_eq!(
            schedule_of("wintconv/wintconv_activity_lostpresent_standard_00.dynamicslice"),
            None,
            "the present slice itself is no group"
        );
    }

    #[test]
    fn a_location_stands_at_the_capital_after_its_own_place() {
        let capital = Transform::placed(ZONE_PLACE, NO_ROTATION, UNIT);
        let local = Transform::placed(PRESENT_LOCAL, QUARTER_TURN, UNIT);
        let location = spawn_location(&capital, &local);
        assert!((location.position[0] - RETAIL_PRESENT[0]).abs() < PLACE_TOLERANCE_M);
        assert!((location.position[1] - RETAIL_PRESENT[1]).abs() < PLACE_TOLERANCE_M);
        assert!((location.yaw_deg - QUARTER_TURN_DEG).abs() < YAW_TOLERANCE_DEG);
        let turned = Transform::placed(ZONE_PLACE, QUARTER_TURN, UNIT);
        let location = spawn_location(&turned, &local);
        assert!(
            (location.position[0] - (ZONE_PLACE[0] - PRESENT_LOCAL[1])).abs() < PLACE_TOLERANCE_M
        );
        assert!(
            (location.position[1] - (ZONE_PLACE[1] + PRESENT_LOCAL[0])).abs() < PLACE_TOLERANCE_M
        );
    }

    #[test]
    fn the_area_spawner_gives_a_group_with_every_location() {
        const SLICE: &str = "slices/holiday/winterconvergence/activities/lostpresent/winterconv_activity_lostpresent_standard_00.dynamicslice";
        let script = zone(SpawnerKind::Area);
        let capital = Transform::placed(ZONE_PLACE, NO_ROTATION, UNIT);
        let spawner = area_spawner(&script).expect("area spawner");
        let group = spawn_group("EventWinter", &script, spawner, SLICE.to_owned(), &capital);
        assert_eq!(group.schedule, "EventWinter");
        assert_eq!(group.name, "AreaSpawner");
        assert_eq!(group.slice, SLICE);
        assert_eq!(group.live_count, LIVE_COUNT);
        assert_eq!(group.respawn_s, RESPAWN_S);
        assert_eq!(group.locations.len(), LOCATION_IDS.len());
        assert_eq!(group.locations[1].position, ZONE_PLACE);
        assert!((group.locations[0].position[0] - RETAIL_PRESENT[0]).abs() < PLACE_TOLERANCE_M);
    }

    #[test]
    fn a_point_spawner_is_no_area_spawner() {
        assert!(area_spawner(&zone(SpawnerKind::Point)).is_none());
    }
}
