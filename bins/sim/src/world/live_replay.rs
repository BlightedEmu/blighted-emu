// SPDX-License-Identifier: AGPL-3.0-or-later
//! The world side of `sim live-replay` ([`crate::live_replay`]): one character of a live play,
//! with the play's skills and weapons, reads the play's input records as the live sim read them,
//! and the own slayer states the world hands out for it are kept, with the newest record read
//! before each and the number of the own state that carried them.
//!
//! The world runs as the live server's loop runs it (`server.rs`): the 30 Hz ticks at the
//! deadlines of [`TickClock`], the copies of the remote states at each half tick
//! ([`SimWorld::states_now`]), and each packet's records in one input message at the time the
//! live sim read them (records it read in the same millisecond came in one packet). The phase of
//! the live sim's ticks against the records is not in its log (Unknown): the replay's first tick
//! is a settle time before the first record.

use std::collections::BTreeMap;

use bevy_ecs::entity::Entity;
use nw_bus::{
    AccountBalances, Admit, ConnectionRef, PlayerInventory, PlayerProgression, PlayerQuests, Point,
    StaffHolds,
};
use nw_messages::ClientInputMsg;
use nw_messages::client_input::{InputPosition, InputRecord, InputSlots};
use nw_messages::paperdoll::slot;
use nw_sim_core::{Position, TICKS_PER_SECOND, TickClock};
use uuid::Uuid;

use super::gear::unix_ns;
use super::slayer::SlayerDue;
use super::{Body, OWN_CARD_DELAY_MS, Player, SimWorld};

/// Ticks run before and after the client's spawn, before the first record.
const SETTLE_TICKS: u64 = 3;
/// Microseconds in one millisecond.
const US_PER_MS: u64 = 1_000;
/// Microseconds in one second.
const US_PER_S: u64 = 1_000_000;
/// The settle time of [`SETTLE_TICKS`] ticks, µs.
const SETTLE_US: u64 = SETTLE_TICKS * US_PER_S / TICKS_PER_SECOND;
/// The slot count of a live input record (`InputSlots::count`).
const INPUT_SLOT_COUNT: u8 = 19;
/// Row 1 value 1 holds the second slot's state from this bit on ([`InputRecord::slayer_input`]).
const SECOND_STATE_SHIFT: u64 = 16;
/// The replay's body moves to the live sim's body as a packet comes when the two part by more
/// than this on the plane, m (our choice: a step is at most 0.2 m, so one or two records of
/// another speed stay; live 2026-12-07, player 2945: the bodies parted by a median of 9 m from
/// the hits of mobs the replay does not have, and on other ground the replay's attacks met
/// other floors).
pub(crate) const ANCHOR_FROM_M: f32 = 1.0;

/// One input record of a live play, as the live sim logged it (`input record` lines).
#[derive(Debug, Clone, PartialEq)]
pub struct ReplayRecord {
    /// The record counter.
    pub counter: u16,
    /// When the live sim read it, ms of the UTC day.
    pub server_ms: u64,
    /// Its frame time, s.
    pub frame_s: f32,
    /// Its ten input words.
    pub words: Vec<u64>,
    /// Its mask.
    pub mask: u32,
    /// Its flags (the prefix integer: the game pad and camera lock bits); `None` for a log
    /// that did not name them.
    pub flags: Option<u64>,
    /// Its scaled stick bytes.
    pub stick: [u8; 4],
    /// The view's yaw and pitch, when the record held one.
    pub view: Option<[f32; 2]>,
    /// The camera, when the record held one.
    pub camera: Option<[f32; 3]>,
    /// The action the client named (row 1): sequence, state, second state, second sequence.
    pub action: Option<[u64; 4]>,
    /// The weapon item in the hand after it, as the live sim had it.
    pub weapon_item: Option<String>,
    /// Whether that weapon was out.
    pub weapon_drawn: bool,
    /// The live sim's body after it; `None` for a log that did not name it.
    pub body: Option<[f32; 3]>,
}

impl ReplayRecord {
    /// The input record the client sent.
    pub fn input(&self) -> InputRecord {
        InputRecord {
            mask: self.mask,
            u16_after_mask: self.counter,
            bit_0: self.flags,
            bit_5: Some(self.frame_s),
            bit_6: self.view,
            bit_7: self
                .camera
                .and_then(|[x, y, z]| InputPosition::from_metres(x, y, z)),
            row_1: self
                .action
                .map(|[sequence, state, second_state, second_sequence]| {
                    [
                        sequence,
                        state | (second_state << SECOND_STATE_SHIFT),
                        second_sequence,
                    ]
                }),
            slots: InputSlots {
                count: INPUT_SLOT_COUNT,
                values: self.words.clone(),
                bytes: self.stick,
            },
            ..InputRecord::default()
        }
    }
}

/// The character of a live play: what the world database held of its skills.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReplayCharacter {
    /// The experience of each weapon mastery.
    pub masteries: BTreeMap<String, u32>,
    /// The level of each weapon progression point, in the order first assigned.
    pub weapon_points: Vec<(String, u16)>,
    /// The mapped ability slots: mastery, slot, ability.
    pub ability_slots: Vec<(String, u8, String)>,
    /// The worn items: paperdoll slot and item id (armor, jewelry, weapons, tools).
    pub worn: Vec<(u32, String)>,
}

/// One own slayer state the world handed out, with the newest record it had read then.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct SentState {
    /// The newest record counter read before it.
    pub(crate) after_counter: u16,
    /// The number of the own state that carried it: the counter of the client's record the
    /// client compares it with (`FUN_14485b590`).
    pub(crate) number: u16,
    /// What it carried.
    pub(super) due: SlayerDue,
}

/// The body of the first own state of one number: what the client's place gap of that record
/// is taken from (`FUN_14486e790`: server place minus the record's).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct StateBody {
    /// The own state number.
    pub(crate) number: u16,
    /// The body's place.
    pub(crate) position: Position,
    /// The body stands on the ground.
    pub(crate) grounded: bool,
}

/// The output of [`SimWorld::replay_live`]: own slayer states sent and the server's body of each
/// own state number.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct ReplayOutput {
    /// Every own slayer state handed out during the replay.
    pub(crate) sent: Vec<SentState>,
    /// The body of the first own state of each number, in order.
    pub(crate) bodies: Vec<StateBody>,
    /// The records after which the replay's body moved to the live sim's
    /// ([`ANCHOR_FROM_M`]), in order.
    pub(crate) anchors: Vec<u16>,
}

/// The replay's server loop: the tick clock and what it handed out.
struct ReplayLoop {
    clock: TickClock,
    /// The half tick that ran last, µs.
    half_ran_us: Option<u64>,
    /// The newest record counter read.
    newest: u16,
    output: ReplayOutput,
}

impl SentState {
    /// What layer `layer` (0 to 3) of it sets: the wire state, the record it starts in and the
    /// wire sequence, each when sent.
    pub(crate) fn layer(&self, layer: u8) -> Option<(Option<u64>, Option<u16>, Option<u64>)> {
        match layer {
            0 => self
                .due
                .state
                .map(|state| (state.state, state.started, Some(state.sequence))),
            _ => {
                let slots = self.due.slots?;
                let change = match layer {
                    1 => slots.second,
                    2 => slots.third,
                    _ => slots.fourth,
                };
                (change.state.is_some() || change.started.is_some() || change.sequence.is_some())
                    .then_some((change.state, change.started, change.sequence))
            }
        }
    }
}

impl SimWorld {
    /// Replays `records` (in order) of a live play for `character` admitted as player `number`
    /// on `connection` at `at`, admitted shortly before the first record: the records of each
    /// packet go in at their live read time through the server's own input step
    /// ([`SimWorld::client_input`]), the world runs the live loop's ticks and half ticks
    /// between, and the weapon in the hand follows the live sim's (a swap the play made through
    /// the inventory has no record key). Gives every own slayer state handed out for the player
    /// and the body of each own state number.
    ///
    /// # Errors
    ///
    /// Returns why when the character is not admitted.
    pub(crate) fn replay_live(
        &mut self,
        (number, connection): (u64, &ConnectionRef),
        (character, at): (&ReplayCharacter, Position),
        records: &[ReplayRecord],
    ) -> Result<ReplayOutput, String> {
        let first_us = records
            .first()
            .map_or(0, |record| record.server_ms * US_PER_MS);
        let start_us = first_us.saturating_sub(OWN_CARD_DELAY_MS * US_PER_MS + 2 * SETTLE_US);
        let backstory = self
            .content
            .archetype_unlocks
            .first()
            .map(|(backstory, _)| backstory.clone());
        let admit = Admit {
            connection: connection.clone(),
            account: Uuid::new_v4(),
            character: Uuid::new_v4(),
            name: format!("Replay{number}"),
            entity: number,
            position: Point {
                x: at.x,
                y: at.y,
                z: at.z,
            },
            login: true,
            handoffs: 0,
            bundles_sent: 0,
            look: None,
            backstory,
            items: None,
            inventory: PlayerInventory::default(),
            quests: PlayerQuests::default(),
            progression: PlayerProgression {
                masteries: character.masteries.clone(),
                weapon_points: character.weapon_points.clone(),
                ability_slots: character.ability_slots.clone(),
                ..PlayerProgression::default()
            },
            game_master: true,
            account_in_probation: false,
            entitlements: Vec::new(),
            balances: AccountBalances::default(),
            holds: StaffHolds::default(),
        };
        let start_ms = start_us / US_PER_MS;
        self.admit(&admit, start_ms, start_ms)
            .map_err(|error| format!("the character was not admitted: {error}"))?;
        let entity = self
            .player_by_number(number)
            .ok_or_else(|| "the admitted character is not in the world".to_owned())?;
        let mut run = ReplayLoop {
            clock: TickClock::new(start_us),
            half_ran_us: None,
            newest: 0,
            output: ReplayOutput::default(),
        };
        // The own card goes out after its delay; the client's first message after it spawns the
        // player, as a live client's does.
        let spawned_us = start_us + OWN_CARD_DELAY_MS * US_PER_MS + SETTLE_US;
        self.run_replay_loop(entity, &mut run, spawned_us);
        self.heard_from(connection);
        self.wear_replay_items(entity, &character.worn);
        self.run_replay_loop(entity, &mut run, spawned_us + SETTLE_US);
        if let Some(mut player) = self.world.get_mut::<Player>(entity) {
            player.slayer.keep_sent();
        }
        run.output = ReplayOutput::default();
        // The hand as the live sim read a packet: as the record before it left it. The play's
        // first record names the hand after it; nothing names the hand before it.
        let mut hand_before = records.first();
        for (packet_index, packet) in records
            .chunk_by(|one, other| one.server_ms == other.server_ms)
            .enumerate()
        {
            let read_us = packet[0].server_ms * US_PER_MS;
            self.run_replay_loop(entity, &mut run, read_us);
            if let Some(before) = hand_before {
                let hand = if packet_index == 0 {
                    ReplayHand::Start
                } else {
                    ReplayHand::Play
                };
                self.hold_replay_weapon(entity, before, hand, read_us / US_PER_MS);
                if self.anchor_replay_body(entity, before, read_us / US_PER_MS) {
                    run.output.anchors.push(before.counter);
                }
            }
            hand_before = packet.last();
            let input = ClientInputMsg {
                records: packet.iter().map(ReplayRecord::input).collect(),
                ..ClientInputMsg::default()
            };
            let _ = self.client_input(connection, &input, packet[0].server_ms);
            run.newest = packet[packet.len() - 1].counter;
        }
        let end_us = run.clock.next_deadline_us();
        self.run_replay_loop(entity, &mut run, end_us);
        Ok(run.output)
    }

    /// Runs the live loop's ticks and half ticks of `run` due up to `until_us` in time order (a
    /// tick before a record read at its deadline), keeping what each hands out for `entity`.
    fn run_replay_loop(&mut self, entity: Entity, run: &mut ReplayLoop, until_us: u64) {
        loop {
            let tick_us = run.clock.next_deadline_us();
            let half_us = run
                .clock
                .half_deadline_us()
                .filter(|half| run.half_ran_us != Some(*half) && *half < tick_us);
            let next_us = half_us.unwrap_or(tick_us);
            if next_us > until_us {
                return;
            }
            let now_ms = next_us / US_PER_MS;
            if half_us.is_some() {
                run.half_ran_us = half_us;
                let _ = self.states_now(now_ms);
            } else {
                let _ = run.clock.due(next_us);
                let _ = self.tick(now_ms, now_ms);
                self.take_replay_sent(entity, run);
            }
        }
    }

    /// Moves the own states handed out for `entity` into `run`, and the body of a new own state
    /// number.
    fn take_replay_sent(&mut self, entity: Entity, run: &mut ReplayLoop) {
        let position = self
            .world
            .get::<Body>(entity)
            .map(|body| body.motion.position());
        let Some(mut player) = self.world.get_mut::<Player>(entity) else {
            return;
        };
        let number = player.state_number.map_or(run.newest, |state| state.number);
        run.output
            .sent
            .extend(player.slayer.take_sent().into_iter().map(|due| SentState {
                after_counter: run.newest,
                number,
                due,
            }));
        let new_number = run
            .output
            .bodies
            .last()
            .is_none_or(|last| last.number != number);
        if let Some(position) = position.filter(|_| new_number && player.input_counter.is_some()) {
            run.output.bodies.push(StateBody {
                number,
                position,
                grounded: player.tracked.is_grounded(),
            });
        }
    }

    /// Wears `worn` (paperdoll slot, item id) on `entity`: the gear of the character's own items
    /// (the load of its armor sets its dodge and pace). An item the content does not know stays
    /// off.
    fn wear_replay_items(&mut self, entity: Entity, worn: &[(u32, String)]) {
        let items: Vec<(u32, nw_content::starter::KitItem)> = worn
            .iter()
            .filter_map(|(slot_id, item_id)| {
                Some((*slot_id, self.content.kits.item(item_id)?.clone()))
            })
            .collect();
        let Some(mut player) = self.world.get_mut::<Player>(entity) else {
            return;
        };
        let Some(gear) = player.gear.as_mut() else {
            return;
        };
        for (slot_id, item) in &items {
            if let Err(refusal) = gear.wear_new(item, *slot_id) {
                tracing::warn!(slot_id, item = %item.item_id, ?refusal, "replay item not worn");
            }
        }
    }

    /// Moves the body of `entity` to the live sim's body after `record` when the two part by more
    /// than [`ANCHOR_FROM_M`] on the plane, keeping all of its motion (its speed, its attack, its
    /// fall: [`nw_sim_core::Tracked::shift_to`]). Gives whether it moved.
    fn anchor_replay_body(&mut self, entity: Entity, record: &ReplayRecord, now_ms: u64) -> bool {
        let Some([x, y, z]) = record.body else {
            return false;
        };
        let live = Position { x, y, z };
        let Some(mut player) = self.world.get_mut::<Player>(entity) else {
            return false;
        };
        if player.tracked.position().horizontal_distance(live) <= ANCHOR_FROM_M {
            return false;
        }
        player.tracked.shift_to(live);
        if let Some(mut body) = self.world.get_mut::<Body>(entity) {
            body.motion = nw_sim_core::Motion::new(live, now_ms, &self.settings.limits);
        }
        true
    }

    /// Puts the live sim's weapon of `record` in the hand of `entity` when the world holds
    /// another: worn in the main-hand option in the hand, and drawn when the live one was. The
    /// record names the hand after it, so it goes in before the record after it. Observed (live
    /// 2026-12-07, player 2945, record 2388): the record that swapped the fire staff of option 1
    /// for the ice gauntlet of option 2 names the gauntlet; put in before that record, it took
    /// the fire staff's place, and the swap drew the option 2 item of the character's later
    /// loadout (the life staff), whose tags the runner kept.
    ///
    /// The same weapon is drawn to match the live sim only at the start of the play
    /// ([`ReplayHand::Start`]). Later draws and sheathes come from the player's own keys. Observed
    /// (replay `test-20261208c`, records 3210 to 3215): the replay's sheathe ended one record
    /// before the live sim's; the live record still named the hand drawn, so the hand went back
    /// in with no draw, and the weapon key of record 3215 drew nothing.
    fn hold_replay_weapon(
        &mut self,
        entity: Entity,
        record: &ReplayRecord,
        hand: ReplayHand,
        now_ms: u64,
    ) {
        let Some(item_id) = record.weapon_item.as_deref() else {
            return;
        };
        let Some(item) = self.content.kits.item(item_id).cloned() else {
            return;
        };
        let time_ns = unix_ns(self.server_ms);
        let Some(mut player) = self.world.get_mut::<Player>(entity) else {
            return;
        };
        let Some(gear) = player.gear.as_mut() else {
            return;
        };
        let option_slot = gear.drawn().unwrap_or(slot::MAIN_HAND_OPTION_1);
        if gear
            .main_weapon()
            .is_some_and(|(held, _)| held.eq_ignore_ascii_case(item_id))
        {
            if hand == ReplayHand::Start && record.weapon_drawn && gear.drawn().is_none() {
                gear.draw(option_slot - slot::MAIN_HAND_OPTION_1, now_ms, time_ns);
            }
            return;
        }
        if gear.wear_new(&item, option_slot).is_ok() && record.weapon_drawn {
            gear.draw(option_slot - slot::MAIN_HAND_OPTION_1, now_ms, time_ns);
        }
    }
}

/// Which hand the live sim's record sets in the replay.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ReplayHand {
    /// The first packet: the hand as the live sim held it when the play starts.
    Start,
    /// A later packet: a weapon the live sim swapped in, never a draw or a sheathe.
    Play,
}

#[cfg(test)]
mod tests {
    use super::super::members::own_state_counter;
    use super::*;
    use crate::world::tests::{connection, world};

    /// The time between two records of a 30 Hz client, ms.
    const RECORD_MS: u64 = 33;
    /// A pause longer than three ticks: the ticks of the pause run before the next record is
    /// read, whatever the phase of the tick clock against the records.
    const PAUSE_MS: u64 = 100;

    /// Delays every record from index `from` on by [`PAUSE_MS`].
    fn pause_before(records: &mut [ReplayRecord], from: usize) {
        for record in &mut records[from..] {
            record.server_ms += PAUSE_MS;
        }
    }

    /// Records of a still player [`RECORD_MS`] apart with a view and a camera.
    fn still_records(count: u16) -> Vec<ReplayRecord> {
        const FIRST_MS: u64 = 100_000;
        (1..=count)
            .map(|counter| ReplayRecord {
                counter,
                server_ms: FIRST_MS + u64::from(counter) * RECORD_MS,
                frame_s: 1.0 / 30.0,
                words: Vec::new(),
                mask: 0,
                flags: None,
                stick: [u8::MAX / 2 + 1; 4],
                view: Some([0.0, 0.0]),
                camera: Some([10.0, 7.0, 52.0]),
                action: None,
                weapon_item: None,
                weapon_drawn: false,
                body: None,
            })
            .collect()
    }

    #[test]
    fn a_replayed_record_keeps_its_flags_for_the_lists() {
        use nw_messages::client_input::GAMEPAD_FLAG_BIT;
        let pad = 1_u64 << GAMEPAD_FLAG_BIT;
        let [mut record] = still_records(1).try_into().expect("one record");
        assert_eq!(record.input().bit_0, None);
        record.flags = Some(pad);
        assert_eq!(record.input().bit_0, Some(pad));
    }

    #[test]
    fn a_replayed_play_reads_every_record_and_keeps_the_own_states() {
        const RECORDS: u16 = 30;
        const PLAYER: u64 = 1;
        /// A record whose client names an action (row 1: sequence, state, second state, second
        /// sequence, wire numbers), with a pause after it in which the ticks run. The server
        /// takes the client's proposal where the grid's rules allow it and its own tags give the
        /// named sequence ([`nw_sim_core::cage_runner::CageRunner::follow_proposal`]): its own
        /// state of that record plays the named `Strafe`.
        const NAMED_AT: u16 = 15;
        /// The wire sequence of `Strafe` with no tag.
        const STRAFE: u64 = 2422;
        const NAMED: [u64; 4] = [STRAFE, 32, 0, 0];
        /// A later record whose client names a sequence of tags the server does not hold
        /// (`Strafe_Bow_Crouch_Aim`, with no bow in the hand): the server does not take it, so
        /// none of its own states carries that sequence.
        const FOREIGN_AT: u16 = 22;
        const FOREIGN: [u64; 4] = [1082, 32, 0, 0];
        let mut world = world();
        let at = Position {
            x: 10.0,
            y: 10.0,
            z: 50.0,
        };
        let mut records = still_records(RECORDS);
        records[usize::from(NAMED_AT - 1)].action = Some(NAMED);
        records[usize::from(FOREIGN_AT - 1)].action = Some(FOREIGN);
        // The first record's own state goes out in the pause after it, before the second record.
        pause_before(&mut records, 1);
        pause_before(&mut records, usize::from(NAMED_AT));
        pause_before(&mut records, usize::from(FOREIGN_AT));
        let sent = world
            .replay_live(
                (PLAYER, &connection(PLAYER)),
                (&ReplayCharacter::default(), at),
                &records,
            )
            .expect("the replay");
        let first = sent.sent.first().expect("the runner's stand goes out");
        let body_sequence =
            |state: &SentState| state.layer(0).and_then(|(_, _, sequence)| sequence);
        assert!(
            sent.sent
                .iter()
                .all(|state| body_sequence(state) != Some(FOREIGN[0])),
            "a sequence of tags the server does not hold is not taken: {:?}",
            sent.sent
        );
        assert!(
            sent.sent.iter().any(|state| {
                state.after_counter == NAMED_AT && body_sequence(state) == Some(STRAFE)
            }),
            "the named sequence plays in its record: {:?}",
            sent.sent
        );
        assert_eq!(
            first.number,
            own_state_counter(first.after_counter),
            "the own state numbers its newest record (with this process's lead)"
        );
        assert!(
            sent.bodies
                .windows(2)
                .all(|pair| pair[0].number != pair[1].number),
            "one body for each own state number"
        );
        let entity = world.player_by_number(PLAYER).expect("the player");
        let read = world
            .world
            .get::<Player>(entity)
            .and_then(|player| player.input_counter);
        assert_eq!(
            read,
            Some(RECORDS),
            "every record went through the input step"
        );
    }

    #[test]
    fn records_read_in_one_millisecond_go_in_as_one_packet() {
        const PLAYER: u64 = 1;
        const RECORDS: u16 = 12;
        let mut world = world();
        let at = Position {
            x: 10.0,
            y: 10.0,
            z: 50.0,
        };
        let mut records = still_records(RECORDS);
        // Records 5 to 7 came in one packet.
        let packet_ms = records[4].server_ms;
        for record in &mut records[5..7] {
            record.server_ms = packet_ms;
        }
        pause_before(&mut records, 7);
        let output = world
            .replay_live(
                (PLAYER, &connection(PLAYER)),
                (&ReplayCharacter::default(), at),
                &records,
            )
            .expect("the replay");
        let numbers: Vec<u16> = output.bodies.iter().map(|body| body.number).collect();
        assert!(
            !numbers.contains(&own_state_counter(5)) && !numbers.contains(&own_state_counter(6)),
            "no tick ran between the records of one packet: {numbers:?}"
        );
        assert!(numbers.contains(&own_state_counter(7)), "{numbers:?}");
    }

    #[test]
    fn the_weapon_a_record_names_goes_in_the_hand_for_the_records_after_it() {
        use super::super::gear;
        const PLAYER: u64 = 1;
        let at = Position {
            x: 10.0,
            y: 10.0,
            z: 50.0,
        };
        let character = ReplayCharacter {
            worn: vec![(slot::MAIN_HAND_OPTION_1, gear::tests::SWORD.to_owned())],
            ..ReplayCharacter::default()
        };
        let held_after = |weapons: &[&str]| {
            let mut world = world();
            world.content = std::sync::Arc::new(crate::player_content::PlayerContent {
                kits: gear::tests::kits(),
                // The replay's character takes the first backstory: its starter gear.
                archetype_unlocks: vec![(gear::tests::BACKSTORY.to_owned(), String::new())],
                ..crate::player_content::PlayerContent::default()
            });
            let mut records = still_records(u16::try_from(weapons.len()).expect("few records"));
            for (record, weapon) in records.iter_mut().zip(weapons) {
                record.weapon_item = Some((*weapon).to_owned());
                record.weapon_drawn = true;
            }
            world
                .replay_live((PLAYER, &connection(PLAYER)), (&character, at), &records)
                .expect("the replay");
            let entity = world.player_by_number(PLAYER).expect("the player");
            world
                .world
                .get::<Player>(entity)
                .and_then(|player| player.gear.as_ref()?.main_weapon())
                .map(|(item, _)| item.to_owned())
        };
        let (sword, staff) = (gear::tests::SWORD, gear::tests::STAFF);
        assert_eq!(
            held_after(&[sword, sword, staff]).as_deref(),
            Some(sword),
            "the staff came in the last record: no record after it reads it"
        );
        assert_eq!(
            held_after(&[sword, sword, staff, staff]).as_deref(),
            Some(staff),
            "the record after the staff's reads it"
        );
    }

    #[test]
    fn only_the_first_record_draws_the_weapon_the_live_sim_held() {
        use super::super::gear;
        const PLAYER: u64 = 1;
        let at = Position {
            x: 10.0,
            y: 10.0,
            z: 50.0,
        };
        let character = ReplayCharacter {
            worn: vec![(slot::MAIN_HAND_OPTION_1, gear::tests::SWORD.to_owned())],
            ..ReplayCharacter::default()
        };
        let drawn_after = |drawn: &[bool]| {
            let mut world = world();
            world.content = std::sync::Arc::new(crate::player_content::PlayerContent {
                kits: gear::tests::kits(),
                archetype_unlocks: vec![(gear::tests::BACKSTORY.to_owned(), String::new())],
                ..crate::player_content::PlayerContent::default()
            });
            let mut records = still_records(u16::try_from(drawn.len()).expect("few records"));
            for (record, drawn) in records.iter_mut().zip(drawn) {
                record.weapon_item = Some(gear::tests::SWORD.to_owned());
                record.weapon_drawn = *drawn;
            }
            world
                .replay_live((PLAYER, &connection(PLAYER)), (&character, at), &records)
                .expect("the replay");
            let entity = world.player_by_number(PLAYER).expect("the player");
            world
                .world
                .get::<Player>(entity)
                .and_then(|player| player.gear.as_ref()?.drawn())
                .is_some()
        };
        assert!(drawn_after(&[true, true, true]), "the play starts drawn");
        assert!(
            !drawn_after(&[false, true, true]),
            "a later live draw comes from the player's key, which these records do not press"
        );
    }

    #[test]
    fn a_body_far_from_the_live_sim_s_moves_to_it_as_the_next_packet_comes() {
        const PLAYER: u64 = 1;
        const RECORDS: u16 = 6;
        /// The record whose live body is far from the replay's.
        const FAR_AT: u16 = 3;
        let at = Position {
            x: 10.0,
            y: 10.0,
            z: 50.0,
        };
        let live = [at.x + 3.0 * ANCHOR_FROM_M, at.y, at.z];
        let mut records = still_records(RECORDS);
        for record in &mut records {
            record.body = Some([at.x, at.y, at.z]);
        }
        for record in &mut records[usize::from(FAR_AT - 1)..] {
            record.body = Some(live);
        }
        let mut world = world();
        let output = world
            .replay_live(
                (PLAYER, &connection(PLAYER)),
                (&ReplayCharacter::default(), at),
                &records,
            )
            .expect("the replay");
        assert_eq!(output.anchors, [FAR_AT], "once, after the far record");
        let entity = world.player_by_number(PLAYER).expect("the player");
        let body = world
            .world
            .get::<Player>(entity)
            .map(|player| player.tracked.position())
            .expect("the body");
        let [x, y, _] = live;
        assert!(
            body.horizontal_distance(Position { x, y, z: body.z }) <= ANCHOR_FROM_M,
            "{body:?}"
        );
    }

    #[test]
    fn a_sent_state_names_what_each_layer_sets() {
        let state = SentState {
            after_counter: 7,
            number: 7,
            due: SlayerDue::default(),
        };
        assert_eq!(state.layer(0), None);
        assert_eq!(state.layer(1), None);
    }
}
