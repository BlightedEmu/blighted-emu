// SPDX-License-Identifier: AGPL-3.0-or-later
//! The copies of each mob state. Retail runs a mob at 30 Hz (a new state steps the mob's clock by
//! 33 ms, or by 333 ms for an idle mob) and sends each state again on the next beats of its
//! 16 ms send: a moving mob's state twice (its tick and the half tick; the next tick has a new
//! one), an idle mob's 3 to 5 times, median 4, 32 to 64 ms from the first to the last copy, nearly
//! all with the same bytes (Observed 2026-12-07: 330,682 mob arrivals of 6 ledgers of
//! `01-starting-zone` and `04-everfall`, about 70 % copies; findings
//! `2026-12-07-runner-live-test.md`). The client's delay for a remote entity follows the gaps
//! between its arrivals, and a copy counts as an arrival (`FUN_144872440`, `FUN_144872840`).
//!
//! A mob's new state goes with its tick ([`super::members::mob_group`]); the next
//! [`MOB_STATE_COPIES`] beats (half tick, tick, half tick) send it again, unless a newer state
//! came first.

use std::collections::{HashMap, HashSet};

use nw_messages::MobStep;

/// The sends of a mob state after its first: retail's median of 4 sends in all.
pub(super) const MOB_STATE_COPIES: u8 = 3;

/// The newest state of one mob and the copies of it still to send.
#[derive(Debug, Clone, Copy, PartialEq)]
struct MobCopy {
    /// The component of the mob's `ALCReplicatedState`.
    component: u64,
    /// The state, as its tick sent it.
    step: MobStep,
    /// The copies still to send.
    left: u8,
}

/// The newest state of each shown mob, for its copies.
#[derive(Debug, Default)]
pub(super) struct MobCopies(HashMap<u64, MobCopy>);

impl MobCopies {
    /// At a tick: keeps the new state `step` of mob `entity` (ALC component `component`), which
    /// goes with the tick, and gives no copy; with no new state, gives the copy of this beat.
    pub(super) fn at_tick(
        &mut self,
        entity: u64,
        component: u64,
        step: Option<MobStep>,
    ) -> Option<MobStep> {
        match step {
            Some(step) => {
                self.0.insert(
                    entity,
                    MobCopy {
                        component,
                        step,
                        left: MOB_STATE_COPIES,
                    },
                );
                None
            }
            None => self.take(entity),
        }
    }

    /// At a half tick: each mob's copy of this beat, as (entity, ALC component, state).
    pub(super) fn at_half_tick(&mut self) -> Vec<(u64, u64, MobStep)> {
        let due: Vec<u64> = self.0.keys().copied().collect();
        due.into_iter()
            .filter_map(|entity| {
                let component = self.0.get(&entity)?.component;
                self.take(entity).map(|step| (entity, component, step))
            })
            .collect()
    }

    /// Forgets the mobs that are no longer shown.
    pub(super) fn keep_only(&mut self, shown: &HashSet<u64>) {
        self.0.retain(|entity, _| shown.contains(entity));
    }

    /// The copy of mob `entity` of this beat; the last one forgets the state.
    fn take(&mut self, entity: u64) -> Option<MobStep> {
        let copy = self.0.get_mut(&entity)?;
        copy.left -= 1;
        let step = copy.step;
        if copy.left == 0 {
            self.0.remove(&entity);
        }
        Some(step)
    }
}

#[cfg(test)]
mod tests {
    use nw_messages::AlcStamp;

    use super::*;

    const MOB: u64 = 7;
    const OTHER_MOB: u64 = 8;
    const COMPONENT: u64 = 5;

    fn step(id: u16) -> MobStep {
        MobStep {
            stamp: AlcStamp {
                id,
                anchor_us: 0,
                offset_ms: 0,
            },
            anchored: false,
            position: None,
            facing: None,
            scope: None,
            awake: false,
            stamina_segments: None,
        }
    }

    /// An idle mob (a new state per 333 ms, ten ticks): its state goes with its tick and on the
    /// next three beats, four sends in all, as retail's median.
    #[test]
    fn an_idle_mob_state_goes_four_times_on_the_beats_after_its_tick() {
        let mut copies = MobCopies::default();
        assert_eq!(copies.at_tick(MOB, COMPONENT, Some(step(2))), None);
        assert_eq!(copies.at_half_tick(), [(MOB, COMPONENT, step(2))]);
        assert_eq!(copies.at_tick(MOB, COMPONENT, None), Some(step(2)));
        assert_eq!(copies.at_half_tick(), [(MOB, COMPONENT, step(2))]);
        assert_eq!(copies.at_tick(MOB, COMPONENT, None), None);
        assert_eq!(copies.at_half_tick(), []);
    }

    /// A moving mob (a new state each tick): each state goes twice, at its tick and at the half
    /// tick, as retail's.
    #[test]
    fn a_moving_mob_state_goes_twice() {
        let mut copies = MobCopies::default();
        for id in 2..6 {
            assert_eq!(copies.at_tick(MOB, COMPONENT, Some(step(id))), None);
            assert_eq!(copies.at_half_tick(), [(MOB, COMPONENT, step(id))]);
        }
    }

    /// A mob that leaves the view sends no more copies; a mob that never sent a state sends
    /// none.
    #[test]
    fn a_mob_no_longer_shown_sends_no_copy() {
        let mut copies = MobCopies::default();
        copies.at_tick(MOB, COMPONENT, Some(step(2)));
        copies.at_tick(OTHER_MOB, COMPONENT, Some(step(3)));
        copies.keep_only(&HashSet::from([OTHER_MOB]));
        assert_eq!(copies.at_half_tick(), [(OTHER_MOB, COMPONENT, step(3))]);
        assert_eq!(copies.at_tick(MOB, COMPONENT, None), None);
    }
}
