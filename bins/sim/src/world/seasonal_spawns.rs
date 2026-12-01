// SPDX-License-Identifier: AGPL-3.0-or-later
//! The seasonal spawn groups of the open world ([`nw_world::seasonal_spawns`]): while a group's
//! schedule is open ([`SimWorld::schedule_open`]: the game data's dates, a remote config
//! override, or a game master's `!schedule <schedule id> <hours>`), the sim keeps the group's
//! live count of its slice standing at places picked at random among the group's locations, as
//! start objects ([`super::encounter_roots::EncounterObjects`]). An object a player gathered
//! goes, and the group spawns another at a free place after its respawn time. When the schedule
//! closes, the group's objects go.
//!
//! **Observed** (game paks of build 25810808, own retail capture of 2026-11-30): each territory
//! has one `WintConv_Activity_LostPresent_SpawnGroup_Standard_*` area spawner with about 100 to
//! 160 locations, a live count (105 for Monarch's Bluffs), a respawn range of 180 s, spawn on
//! enable and maintain population; it spawns `winterconv_activity_lostpresent_standard_00`, the
//! gatherable `LostPresent00`. Retail sent a present as its own entity with a card of that slice
//! at one of the Windsward group's locations (0.00 m off), and no card of it came again after its
//! gather.
//!
//! **Inferred**: the schedule of a group is this server's switch: the retail slices hold no
//! schedule constraint, and retail showed the presents on 2026-11-30. A sim keeps the share of a
//! group's live count that its share of the group's locations gives. A gathered present goes at
//! once (its slice's own delayed event was not timed).

use std::collections::HashMap;
use std::sync::Arc;

use nw_sim_core::Position;
use nw_world::seasonal_spawns::SeasonalSpawnGroup;

use super::SimWorld;

/// Milliseconds in one second.
const MS_PER_SECOND: f32 = 1_000.0;
/// The time between two looks at the groups.
const CHECK_INTERVAL_MS: u64 = 1_000;

/// The seasonal spawn groups as this sim runs them, in the order of the content's groups.
#[derive(Debug, Clone, Default, PartialEq)]
pub(super) struct SeasonalRuns {
    groups: Vec<GroupRun>,
    /// When the groups were last looked at.
    checked_at_ms: Option<u64>,
}

/// One group's run.
#[derive(Debug, Clone, Default, PartialEq)]
struct GroupRun {
    /// Its schedule was open at the last look.
    open: bool,
    /// The start object standing at each taken location (the location's index in the group).
    standing: HashMap<usize, u64>,
    /// When each spawn it owes is due.
    due_ms: Vec<u64>,
}

impl SimWorld {
    /// Runs the seasonal spawn groups at `now_ms` (module doc). Only the open world has them.
    pub(super) fn tick_seasonal_spawns(&mut self, now_ms: u64) {
        if self.is_tutorial() || self.settings.instance_role {
            return;
        }
        if self
            .seasonal
            .checked_at_ms
            .is_some_and(|at_ms| now_ms < at_ms.saturating_add(CHECK_INTERVAL_MS))
        {
            return;
        }
        self.seasonal.checked_at_ms = Some(now_ms);
        let content = Arc::clone(&self.content);
        let unix_ms = self.unix_now_ms();
        let groups = &content.seasonal_spawns.groups;
        self.seasonal
            .groups
            .resize_with(groups.len(), GroupRun::default);
        for (index, group) in groups.iter().enumerate() {
            let mut run = std::mem::take(&mut self.seasonal.groups[index]);
            if self.schedule_open(&group.schedule, unix_ms) {
                self.keep_group(group, &mut run, now_ms);
            } else {
                for number in run.standing.values() {
                    self.encounter_objects.remove(*number);
                }
                run = GroupRun::default();
            }
            self.seasonal.groups[index] = run;
        }
    }

    /// Keeps open group `group` at its live count at `now_ms`: every object when its schedule
    /// opened, then one for each spawn that is due; an object that went owes a spawn after the
    /// group's respawn time.
    fn keep_group(&mut self, group: &SeasonalSpawnGroup, run: &mut GroupRun, now_ms: u64) {
        let own: Vec<usize> = group
            .locations
            .iter()
            .enumerate()
            .filter(|(_, location)| self.owns_position(place(location.position)))
            .map(|(index, _)| index)
            .collect();
        let wanted = own_share(group.live_count, own.len(), group.locations.len());
        let objects = &self.encounter_objects;
        let before = run.standing.len();
        run.standing.retain(|_, number| objects.stands(*number));
        for _ in run.standing.len()..before {
            let wait_ms = self.respawn_wait_ms(group);
            run.due_ms.push(now_ms.saturating_add(wait_ms));
        }
        let mut spawns = if run.open {
            let owed = run.due_ms.len();
            run.due_ms.retain(|due_ms| now_ms < *due_ms);
            owed - run.due_ms.len()
        } else {
            run.open = true;
            run.due_ms.clear();
            wanted.saturating_sub(run.standing.len())
        };
        let mut free: Vec<usize> = own
            .into_iter()
            .filter(|index| !run.standing.contains_key(index))
            .collect();
        while spawns > 0 && !free.is_empty() && run.standing.len() < wanted {
            let pick = self
                .dice
                .below(u32::try_from(free.len()).unwrap_or(u32::MAX));
            let index = free.swap_remove(usize::try_from(pick).unwrap_or_default());
            let location = &group.locations[index];
            let Some(number) =
                self.encounter_objects
                    .spawn(&group.slice, location.position, location.yaw_deg)
            else {
                tracing::warn!(slice = %group.slice, "seasonal slice is no start object of the table");
                return;
            };
            run.standing.insert(index, number);
            spawns -= 1;
        }
    }

    /// The time to a group's next spawn after one of its objects went: a roll in its respawn
    /// range.
    fn respawn_wait_ms(&mut self, group: &SeasonalSpawnGroup) -> u64 {
        let [shortest, longest] = group.respawn_s.map(seconds_ms);
        let spread = u32::try_from(longest.saturating_sub(shortest)).unwrap_or(u32::MAX);
        shortest.saturating_add(u64::from(self.dice.below(spread.saturating_add(1))))
    }
}

/// The position of place `at`.
const fn place(at: [f32; 3]) -> Position {
    let [x, y, z] = at;
    Position { x, y, z }
}

/// `seconds` in whole milliseconds, at least 0.
fn seconds_ms(seconds: f32) -> u64 {
    // A respawn time of some minutes.
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "a respawn time of some minutes, at least 0"
    )]
    let ms = (seconds.max(0.0) * MS_PER_SECOND).round() as u64;
    ms
}

/// The share of `live_count` that `own` of a group's `total` locations give, rounded, and no
/// more than the own locations.
fn own_share(live_count: u32, own: usize, total: usize) -> usize {
    if total == 0 {
        return 0;
    }
    let live = usize::try_from(live_count).unwrap_or(usize::MAX);
    let share = live.saturating_mul(own).saturating_add(total / 2) / total;
    share.min(own)
}

#[cfg(test)]
mod tests {
    use nw_content::town_props::TownProps;
    use nw_world::seasonal_spawns::{SeasonalSpawns, SpawnLocation};

    use super::super::encounter_roots::EncounterObjects;
    use super::super::tests::{CELL_M, table, world_with_spawns};
    use super::*;

    const SCHEDULE: &str = "EventWinter";
    const SLICE: &str = "slices/holiday/winterconvergence/activities/lostpresent/winterconv_activity_lostpresent_standard_00.dynamicslice";
    const NOW: u64 = 10_000;
    const ONE_HOUR: u64 = 1;
    const LIVE: u32 = 2;
    const LOCATIONS: usize = 4;
    const RESPAWN_S: f32 = 180.0;
    const RESPAWN_MS: u64 = 180_000;

    /// The retail present row of the start object table (build 25810808, capture of 2026-11-30).
    fn present_table() -> TownProps {
        TownProps::parse(
            r#"{"props": [{"asset": "62ae29535cc35d65900665ee3dc089bf",
                "slice": "slices/holiday/winterconvergence/activities/lostpresent/winterconv_activity_lostpresent_standard_00.dynamicslice",
                "members": ["010e010101", "020d010346127d5f4522857c15e5008190800ca683",
                    "030c010104", "0583310103000000", "078b22010100"]}]}"#,
        )
        .expect("table")
    }

    /// A world of `sim-a` with one group of [`LOCATIONS`] places in its cell and [`LIVE`]
    /// objects alive.
    fn winter_world() -> SimWorld {
        let mut world = world_with_spawns(Vec::new());
        world.set_table(&table(&["sim-a", "sim-b"])).expect("table");
        world.encounter_objects = EncounterObjects::build(&present_table());
        let mut content = (*world.content).clone();
        content.seasonal_spawns = SeasonalSpawns::of([SeasonalSpawnGroup {
            schedule: SCHEDULE.to_owned(),
            name: "Presents".to_owned(),
            slice: SLICE.to_owned(),
            live_count: LIVE,
            respawn_s: [RESPAWN_S, RESPAWN_S],
            locations: (0..LOCATIONS)
                .map(|index| {
                    // Four places a few metres apart.
                    #[allow(clippy::cast_precision_loss, reason = "an index below four")]
                    let step = index as f32;
                    SpawnLocation {
                        position: [CELL_M / 2.0 + step, 10.0, 50.0],
                        yaw_deg: 0.0,
                    }
                })
                .collect(),
        }]);
        world.content = Arc::new(content);
        world
    }

    fn standing(world: &SimWorld) -> Vec<u64> {
        let mut numbers: Vec<u64> = world.seasonal.groups[0]
            .standing
            .values()
            .copied()
            .collect();
        numbers.sort_unstable();
        numbers
    }

    #[test]
    fn a_group_keeps_its_live_count_while_its_schedule_is_open() {
        let mut world = winter_world();
        world.tick_seasonal_spawns(NOW);
        assert!(standing(&world).is_empty(), "a closed schedule spawns none");
        let unix_ms = world.unix_now_ms();
        world.open_schedule(SCHEDULE, ONE_HOUR, unix_ms);
        let opened = NOW + CHECK_INTERVAL_MS;
        world.tick_seasonal_spawns(opened);
        let first = standing(&world);
        assert_eq!(
            first.len(),
            2,
            "the live count stands when the schedule opens"
        );
        assert!(
            first
                .iter()
                .all(|number| world.encounter_objects.stands(*number))
        );
        // A player gathers one: it goes, and another comes after the respawn time.
        world.encounter_objects.gathered(first[0], opened);
        let gathered = opened + CHECK_INTERVAL_MS;
        world.tick_seasonal_spawns(gathered);
        assert_eq!(standing(&world), vec![first[1]]);
        world.tick_seasonal_spawns(gathered + RESPAWN_MS - CHECK_INTERVAL_MS);
        assert_eq!(standing(&world).len(), 1, "not before the respawn time");
        world.tick_seasonal_spawns(gathered + RESPAWN_MS);
        let second = standing(&world);
        assert_eq!(second.len(), 2);
        assert!(!second.contains(&first[0]), "a new object");
        // The schedule closes: every object of the group goes.
        world.open_schedule(SCHEDULE, 0, unix_ms);
        world.tick_seasonal_spawns(gathered + RESPAWN_MS + CHECK_INTERVAL_MS);
        assert!(standing(&world).is_empty());
        assert!(
            second
                .iter()
                .all(|number| !world.encounter_objects.stands(*number))
        );
    }

    #[test]
    fn a_sim_keeps_the_share_of_the_live_count_of_its_locations() {
        assert_eq!(own_share(105, 159, 159), 105);
        assert_eq!(own_share(105, 80, 159), 53);
        assert_eq!(own_share(105, 0, 159), 0);
        assert_eq!(own_share(3, 2, 4), 2, "no more than its own locations");
        assert_eq!(own_share(1, 0, 0), 0);
    }
}
