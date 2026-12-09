// SPDX-License-Identifier: AGPL-3.0-or-later
//! Replays the client input of retail tutorial captures through the sim's own movement of the
//! player ([`nw_sim_core::TrackedBody`], with the sim's reading of each input record:
//! [`sim::camera`]) over the level's ground, and compares the body with retail's own place.
//!
//! Retail's server runs the client's own character controller, so its own place is where the
//! client stands. The share of compared places past [`MEASURE_GAP_M`] is the replay's own measure
//! of the gap (not a client limit: the retail client corrects past
//! [`CorrectionLimits::RETAIL`]); the share past the retail full-correction distance is how often
//! our server would snap the client.
//!
//! Open-loop: a server move of retail (a step of more than [`SERVER_MOVE_M`] between two own
//! places) puts the body at retail's new place, as the sim does with its own moves.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use nw_capture::{CLIENT_TO_SERVER, Decoder, ledger_records};
use nw_content::creature_animations::CreatureAnimations;
use nw_content::layout::ContentLayout;
use nw_content::mob_prefabs::ASSET_ID_LEN;
use nw_content::player_attacks::{BasicAttack, Stance};
use nw_content::player_sequences::PlayerSequences;
use nw_messages::correction::CorrectionLimits;
use nw_messages::{BodyCodec, ClientInputMsg, InputRecord, RECEIVE_INPUT_FROM_CLIENT_TYPE_INDEX};
use nw_sim_core::{
    AmongCharacters, CharacterBody, Ground, LevelGround, MountPaces, Position, TrackedBody,
};
use nw_world::WorldFile;

use crate::ai_trace::{MobTrace, MountSample, PlayerSample, trace_ledger};
use crate::ftue_entities::read_ledger;

/// The replay's own gap measure, m: the share of compared places past it is held under each
/// ledger's cap, the caps of 2026-09-24 measured at this distance. Not a client limit.
pub const MEASURE_GAP_M: f32 = 0.5;
/// A step of retail's own place longer than this between two states is a server move, m (the
/// fastest own movement, a mount's sprint, covers well under it in one state).
pub const SERVER_MOVE_M: f32 = 8.0;
/// The longest gap from an input to the next retail own place that the replay compares, ms (an
/// own state goes out every tick, 33 ms; a longer gap is a load or a cutscene).
pub const MAX_ANSWER_MS: u64 = 100;
/// Half of the input counter's range: a counter newer than the last read lies within it.
const COUNTER_HALF_RANGE: u16 = 0x8000;

/// One compared place.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Compared {
    /// Ms from the first ledger record.
    pub time_ms: u64,
    /// Retail's own place.
    pub retail: Position,
    /// The replayed body.
    pub body: Position,
    /// The record's camera gave the body ([`nw_sim_core::Tracked::consistent`]).
    pub camera: bool,
}

impl Compared {
    /// The distance on the ground plane, m.
    pub fn horizontal_m(&self) -> f32 {
        self.body.horizontal_distance(self.retail)
    }

    /// The height difference, m (positive: the body is higher).
    pub fn height_m(&self) -> f32 {
        self.body.z - self.retail.z
    }
}

/// The summary of a replay.
#[derive(Debug, Clone, PartialEq)]
pub struct ReplaySummary {
    /// Places compared.
    pub compared: usize,
    /// Server moves of retail.
    pub server_moves: usize,
    /// Horizontal error, m: median, 90th and 99th percentile.
    pub horizontal_m: [f32; 3],
    /// Height error (absolute), m: median, 90th and 99th percentile.
    pub height_m: [f32; 3],
    /// Share of places whose distance (3D) passes [`MEASURE_GAP_M`].
    pub past_measure_share: f32,
    /// Share of places whose distance (3D) passes the retail client's full-correction distance.
    pub snapped_share: f32,
    /// Share of places whose record's camera gave nothing.
    pub no_camera_share: f32,
}

/// The client input records of the ledger `bytes`, oldest first, each read once, with the time
/// of the message that carried it (ms from the first ledger record).
pub fn input_records(bytes: &[u8]) -> Vec<(u64, InputRecord, sim::camera::RecordView)> {
    let mut decoder = Decoder::new();
    let mut first_ms = None;
    let mut last_counter: Option<u16> = None;
    let mut out = Vec::new();
    for record in ledger_records(bytes) {
        let Ok(record) = record else {
            break;
        };
        let time_ms = record.time_ms - *first_ms.get_or_insert(record.time_ms);
        let output = decoder.record(&record);
        if record.direction != CLIENT_TO_SERVER {
            continue;
        }
        for delivered in &output.envelopes {
            if delivered.envelope.type_index() != Some(RECEIVE_INPUT_FROM_CLIENT_TYPE_INDEX) {
                continue;
            }
            let Ok(message) = ClientInputMsg::decode(&delivered.envelope.body) else {
                continue;
            };
            let views = sim::camera::record_views(&message.records);
            for (input, view) in message.records.iter().zip(views).rev() {
                let counter = input.u16_after_mask;
                let newer = last_counter.is_none_or(|last| {
                    let ahead = counter.wrapping_sub(last);
                    ahead != 0 && ahead < COUNTER_HALF_RANGE
                });
                if newer {
                    last_counter = Some(counter);
                    out.push((time_ms, input.clone(), view));
                }
            }
        }
    }
    out
}

/// A ride of the replay: retail's own mount states and the mount's speeds. The body gets on and
/// off as retail's `m_isMounted` says, and dashes as retail's dash flag says.
#[derive(Debug, Clone, Copy)]
pub struct Riding<'a> {
    /// Retail's own mount states, in time order.
    pub samples: &'a [MountSample],
    /// The speeds of the mount retail rode.
    pub paces: MountPaces,
}

/// Replays `records` over `ground` with the sea at `sea_level_m` against retail's own places
/// `retail` (in time order), on the mount of `riding` when retail rode; gives every compared
/// place.
pub fn replay(
    records: &[(u64, InputRecord, sim::camera::RecordView)],
    retail: &[PlayerSample],
    moves: &KeyMoves,
    mobs: &MobBodies,
    riding: Option<Riding<'_>>,
    ground: &(impl Ground + ?Sized),
    sea_level_m: f32,
) -> (Vec<Compared>, usize) {
    let mut applied = KeyMovesApplied::default();
    let place = |sample: &PlayerSample| Position {
        x: sample.position[0],
        y: sample.position[1],
        z: sample.position[2],
    };
    let Some(first) = retail.first() else {
        return (Vec::new(), 0);
    };
    let mut body = TrackedBody::new(place(first));
    let mut next = 0;
    let mut last_retail = place(first);
    let mut compared = Vec::new();
    let mut server_moves = 0;
    let mut next_mount = 0;
    for (time_ms, record, view) in records {
        if let Some(riding) = riding {
            while let Some(sample) = riding
                .samples
                .get(next_mount)
                .filter(|sample| sample.time_ms <= *time_ms)
            {
                match sample.mounted {
                    Some(true) if !body.is_mounted() => body.mount(riding.paces),
                    Some(false) => body.dismount(),
                    _ => {}
                }
                if let Some(dashing) = sample.dashing
                    && body.is_mounted()
                {
                    body.set_mount_dash(dashing);
                }
                next_mount += 1;
            }
        }
        let characters = mobs.at(*time_ms);
        let ground = &AmongCharacters {
            ground,
            characters: &characters,
        };
        moves.apply_before(&mut applied, *time_ms, &mut body, ground, sea_level_m);
        // Retail's places up to this input: a server move puts the body there.
        while next < retail.len() && retail[next].time_ms <= *time_ms {
            let at = place(&retail[next]);
            if at.horizontal_distance(last_retail) > SERVER_MOVE_M {
                body.stand_at(at);
                server_moves += 1;
            }
            last_retail = at;
            next += 1;
        }
        let Some(input) = sim::camera::track_input(record, *view, false) else {
            continue;
        };
        let tracked = body.record(input, ground, sea_level_m);
        let answer = retail.get(next).filter(|sample| {
            sample.time_ms.saturating_sub(*time_ms) <= MAX_ANSWER_MS
                && place(sample).horizontal_distance(last_retail) <= SERVER_MOVE_M
        });
        if let Some(answer) = answer {
            compared.push(Compared {
                time_ms: answer.time_ms,
                retail: place(answer),
                body: tracked.position,
                camera: tracked.consistent,
            });
        }
    }
    (compared, server_moves)
}

/// What the client did in a keys-only window ([`key_windows`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Motion {
    /// No movement key and no action.
    Still,
    /// Movement keys, no action.
    Walking,
    /// An action (an attack, a dodge, an ability) started in the window.
    Acting,
    /// The body swam.
    Swimming,
}

/// One keys-only window: how the server's character moved by retail's keys alone, against how
/// retail's own place moved.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct KeyWindow {
    /// Its start, ms from the first ledger record.
    pub start_ms: u64,
    /// What the client did in it.
    pub motion: Motion,
    /// Retail's own place's motion in the window (end less start), m.
    pub retail: [f32; 3],
    /// The character's motion in the window, m.
    pub body: [f32; 3],
}

impl KeyWindow {
    /// The distance between the two motions on the ground plane, m.
    pub fn error_m(&self) -> f32 {
        (self.body[0] - self.retail[0]).hypot(self.body[1] - self.retail[1])
    }
}

/// The time of each of `records` (from [`input_records`]): a message's newest record at the
/// message's time, each older one [`sim::world::INPUT_RECORD_MS`] per counter step before it, as
/// the sim reads them.
pub fn record_times(records: &[(u64, InputRecord, sim::camera::RecordView)]) -> Vec<u64> {
    let mut times = vec![0; records.len()];
    let mut end = records.len();
    while end > 0 {
        let message_ms = records[end - 1].0;
        let newest = records[end - 1].1.u16_after_mask;
        let mut index = end;
        while index > 0 && records[index - 1].0 == message_ms {
            index -= 1;
            let behind = newest.wrapping_sub(records[index].1.u16_after_mask);
            times[index] = message_ms.saturating_sub(u64::from(
                behind.saturating_mul(sim::world::INPUT_RECORD_MS),
            ));
        }
        end = index;
    }
    times
}

/// An attack the sim starts by the attack key ([`sim::world::SimWorld::attack_input`]), whose
/// animation moves its player.
#[derive(Debug, Clone, PartialEq)]
pub struct AttackStart {
    /// The time of the input message whose records start it, ms from the first ledger record:
    /// the sim starts its motion once that message's records moved the body.
    pub message_ms: u64,
    /// When it starts, ms from the first ledger record.
    pub at_ms: u64,
    /// How long before the newest record of its message it started, ms (below 0: after).
    pub since_ms: f32,
    /// The attack it plays.
    pub attack: Arc<BasicAttack>,
    /// The view's yaw in the newest record of its message: the facing its homing looks along.
    pub facing: Option<f32>,
}

impl AttackStart {
    /// Its motion moves `body` over `ground` with the sea at `sea_level_m`, as the sim's does
    /// ([`sim::world::start_attack_motion`]), toward the target of its homing among the
    /// characters of `ground` ([`sim::world::homing_body_among`]).
    pub fn start_on<G: Ground + ?Sized>(
        &self,
        body: &mut TrackedBody,
        ground: &AmongCharacters<'_, G>,
        sea_level_m: f32,
    ) -> Option<Position> {
        let target = sim::world::homing_body_among(
            &self.attack,
            body.position(),
            self.facing,
            ground.characters,
        );
        sim::world::start_attack_motion(
            body,
            &self.attack,
            target,
            self.since_ms,
            ground,
            sea_level_m,
        )
    }
}

/// How the attack key of a player fires at a time, and the stance it attacks with
/// ([`sim::world::KeyFire`]).
pub type KeyStance<'a> = (sim::world::KeyFire, Option<&'a Stance>);

/// What the attack key of a player does to its body after each input message, as the sim does
/// ([`sim::world::SimWorld::attack_input`]): the attacks it starts, then the charge it holds.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct KeyMoves {
    /// The attacks whose animation moves the player, in message order.
    pub attacks: Vec<AttackStart>,
    /// The charges' holds, in message order.
    pub charges: Vec<ChargeHold>,
}

/// How far a replay applied a [`KeyMoves`]: the index of its next attack and next charge.
#[derive(Debug, Clone, Copy, Default)]
struct KeyMovesApplied {
    attacks: usize,
    charges: usize,
}

impl KeyMoves {
    /// Where a replay that starts at `from_ms` takes the moves up: at the first of each whose
    /// message is not before it.
    fn from(&self, from_ms: u64) -> KeyMovesApplied {
        KeyMovesApplied {
            attacks: self
                .attacks
                .partition_point(|attack| attack.message_ms < from_ms),
            charges: self
                .charges
                .partition_point(|charge| charge.message_ms < from_ms),
        }
    }

    /// Applies to `body` over `ground` with the sea at `sea_level_m` every move past `applied`
    /// whose message is before `time_ms`, message by message, the attack of a message before its
    /// charge, as the sim does; gives whether one applied.
    fn apply_before<G: Ground + ?Sized>(
        &self,
        applied: &mut KeyMovesApplied,
        time_ms: u64,
        body: &mut TrackedBody,
        ground: &AmongCharacters<'_, G>,
        sea_level_m: f32,
    ) -> bool {
        let mut moved = false;
        loop {
            let attack = self
                .attacks
                .get(applied.attacks)
                .filter(|attack| attack.message_ms < time_ms);
            let charge = self
                .charges
                .get(applied.charges)
                .filter(|charge| charge.message_ms < time_ms);
            match (attack, charge) {
                (Some(attack), charge)
                    if charge.is_none_or(|charge| attack.message_ms <= charge.message_ms) =>
                {
                    attack.start_on(body, ground, sea_level_m);
                    applied.attacks += 1;
                }
                (_, Some(charge)) => {
                    charge.apply_on(body, ground, sea_level_m);
                    applied.charges += 1;
                }
                (_, None) => return moved,
            }
            moved = true;
        }
    }
}

/// The moves of the attack key of `records` at `times`, whose key fires as `stance_at` says at
/// the time of each message.
///
/// The attacks the sim starts, those whose animation moves the player: as
/// [`sim::world::SimWorld::attack_input`] reads one message, oldest record first, the first attack
/// of a message continues the combo and starts, the others are too fast; with the right-click
/// held in its newest record a stance that aims plays its aimed shot; a spread-shot weapon's
/// swings wait for their hand and start no motion here. A charge the client names that
/// `sequences` answers at once starts its charged attack in the next record
/// ([`sim::world::names_answered_charge`]).
///
/// The charges: one hold for each input message after which the charge's state is new or a
/// charge plays.
pub fn key_moves<'a>(
    records: &[(u64, InputRecord, sim::camera::RecordView)],
    times: &[u64],
    sequences: &PlayerSequences,
    stance_at: impl Fn(u64) -> KeyStance<'a>,
) -> KeyMoves {
    let mut moves = KeyMoves::default();
    let mut last_charge = sim::world::ChargePlay::None;
    key_messages(records, times, sequences, stance_at, |message| {
        let KeyMessage {
            message_ms,
            newest_ms,
            first,
            fire,
            stance,
            newest,
            charge_play,
        } = message;
        let aiming = newest.1.blocking();
        let played = first
            .filter(|_| fire == sim::world::KeyFire::Attacks)
            .and_then(|attack| {
                let played = stance?.played(attack.step, attack.kind, aiming)?;
                played.motion.as_ref()?;
                Some((attack, played))
            });
        if let Some((attack, played)) = played {
            // An attack starts within seconds of its message.
            #[allow(clippy::cast_precision_loss)]
            let since_ms = newest_ms as f32 - attack.started_ms as f32;
            moves.attacks.push(AttackStart {
                message_ms,
                at_ms: attack.started_ms,
                since_ms,
                attack: Arc::new(played.clone()),
                facing: newest.2.view.map(|look| look.yaw),
            });
        }
        if charge_play != last_charge || matches!(charge_play, sim::world::ChargePlay::Plays(_)) {
            moves.charges.push(ChargeHold {
                message_ms,
                play: charge_play,
            });
        }
        last_charge = charge_play;
    });
    moves
}

/// Whether the charge of a combo step plays after one input message
/// ([`sim::world::AttackKeys::charge_play`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChargeHold {
    /// The time of the input message, ms from the first ledger record: the sim holds the body
    /// once that message's records moved it.
    pub message_ms: u64,
    /// What plays after its newest record.
    pub play: sim::world::ChargePlay,
}

impl ChargeHold {
    /// Holds `body` in the charge or lets its keys move it again, as the sim does after the
    /// message ([`TrackedBody::start_charge`], [`TrackedBody::end_charge`]).
    pub fn apply_on(
        &self,
        body: &mut TrackedBody,
        ground: &(impl Ground + ?Sized),
        sea_level_m: f32,
    ) {
        match self.play {
            sim::world::ChargePlay::None => body.end_charge(),
            sim::world::ChargePlay::Waits => {}
            sim::world::ChargePlay::Plays(played_ms) => {
                // A charge of a few seconds.
                #[allow(clippy::cast_precision_loss)]
                body.start_charge(played_ms as f32, ground, sea_level_m);
            }
        }
    }
}

/// One input message as the sim's attack key read it ([`key_messages`]).
struct KeyMessage<'a, 'r> {
    message_ms: u64,
    /// The time of its newest record.
    newest_ms: u64,
    /// The first attack its records start.
    first: Option<sim::world::KeyAttack>,
    fire: sim::world::KeyFire,
    stance: Option<&'a Stance>,
    /// Its newest record.
    newest: &'r (u64, InputRecord, sim::camera::RecordView),
    /// Whether a charge plays after its newest record.
    charge_play: sim::world::ChargePlay,
}

/// Reads the attack key of `records` at `times` message by message, as
/// [`sim::world::SimWorld::attack_input`] does, and gives each message to `each`.
fn key_messages<'a>(
    records: &[(u64, InputRecord, sim::camera::RecordView)],
    times: &[u64],
    sequences: &PlayerSequences,
    stance_at: impl Fn(u64) -> KeyStance<'a>,
    mut each: impl FnMut(KeyMessage<'a, '_>),
) {
    let mut keys = sim::world::AttackKeys::NONE;
    let mut from = 0;
    while from < records.len() {
        let message_ms = records[from].0;
        let to = from + records[from..].partition_point(|(time_ms, ..)| *time_ms == message_ms);
        let (fire, stance) = stance_at(message_ms);
        let mut first = None;
        for ((_, record, view), &record_ms) in records[from..to].iter().zip(&times[from..to]) {
            let share = sim::world::record_share(view.frame_s());
            if sim::world::names_answered_charge(sequences, record) {
                keys.name_charge();
            }
            let attack = keys.read(fire, stance, record, (record_ms, share), first.is_none());
            first = first.or(attack);
        }
        each(KeyMessage {
            message_ms,
            newest_ms: times[to - 1],
            first,
            fire,
            stance,
            newest: &records[to - 1],
            charge_play: keys.charge_play(),
        });
        from = to;
    }
}

/// The mobs of a ledger as bodies on the ground ([`AmongCharacters`]): each one's places until
/// its death (its first `Death` fragment) or its last state, with its creature's capsule radius,
/// or the sim's default capsule for a creature without one
/// ([`sim::mobs::DEFAULT_MOB_CAPSULE`]), as the sim's own mobs stand.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MobBodies {
    mobs: Vec<(f32, MobPlaces)>,
}

/// One mob's places on the ground plane, by time (ms from the first ledger record).
type MobPlaces = Vec<(u64, [f32; 2])>;

/// The fragment names of a creature's deaths hold this.
const DEATH_FRAGMENT: &str = "Death";

impl MobBodies {
    /// The bodies of the mobs of `trace`, with the radii of `creatures`.
    pub fn of(trace: &[MobTrace], creatures: &CreatureAnimations) -> Self {
        let mobs = trace
            .iter()
            .map(|mob| {
                let asset: Option<[u8; ASSET_ID_LEN]> = hex::decode(&mob.asset)
                    .ok()
                    .and_then(|asset| asset.try_into().ok());
                let radius_m = asset
                    .and_then(|asset| creatures.get(&asset)?.collider_radius_m())
                    .unwrap_or(sim::mobs::DEFAULT_MOB_CAPSULE.radius_m);
                let places = mob
                    .samples
                    .iter()
                    .take_while(|sample| {
                        !sample.full_body.as_ref().is_some_and(|entry| {
                            entry
                                .fragment_name
                                .as_deref()
                                .is_some_and(|name| name.contains(DEATH_FRAGMENT))
                        })
                    })
                    .filter_map(|sample| sample.position.map(|at| (sample.time_ms, [at[0], at[1]])))
                    .collect();
                (radius_m, places)
            })
            .collect();
        Self { mobs }
    }

    /// The bodies standing at `time_ms`: each mob's newest place not after it, while it lives.
    pub fn at(&self, time_ms: u64) -> Vec<CharacterBody> {
        self.mobs
            .iter()
            .filter_map(|(radius_m, places)| {
                let last = places.last()?;
                if time_ms > last.0 {
                    return None;
                }
                let index = places.partition_point(|(at_ms, _)| *at_ms <= time_ms);
                let (_, [x, y]) = places.get(index.checked_sub(1)?)?;
                Some(CharacterBody {
                    x: *x,
                    y: *y,
                    radius_m: *radius_m,
                })
            })
            .collect()
    }
}

/// The server's character against retail's own controller. Each window starts `window_ms` of
/// warm-up earlier at retail's own place, so the character is at speed when the window opens;
/// then the window compares the character's motion with retail's, both by retail's input records
/// alone (no camera), the key's `moves` moving it (attacks by their animations, charges holding
/// it). Retail's server ran
/// the client's own controller, so a controller that is the client's moves as retail's place
/// did. Windows with a server move are left out.
pub fn key_windows(
    records: &[(u64, InputRecord, sim::camera::RecordView)],
    retail: &[PlayerSample],
    moves: &KeyMoves,
    mobs: &MobBodies,
    ground: &(impl Ground + ?Sized),
    sea_level_m: f32,
    window_ms: u64,
) -> Vec<KeyWindow> {
    let place = |sample: &PlayerSample| Position {
        x: sample.position[0],
        y: sample.position[1],
        z: sample.position[2],
    };
    // Retail's place at `time_ms`: the newest sample not after it.
    let at = |time_ms: u64| {
        let index = retail.partition_point(|sample| sample.time_ms <= time_ms);
        index.checked_sub(1).map(|index| place(&retail[index]))
    };
    let motion_of = |from: Position, to: Position| [to.x - from.x, to.y - from.y, to.z - from.z];
    let mut windows = Vec::new();
    let (Some(first_ms), Some(last_ms)) = (
        records.first().map(|(time_ms, ..)| *time_ms),
        records.last().map(|(time_ms, ..)| *time_ms),
    ) else {
        return windows;
    };
    let mut warm_ms = first_ms;
    while warm_ms + 2 * window_ms <= last_ms {
        let (start_ms, end_ms) = (warm_ms + window_ms, warm_ms + 2 * window_ms);
        let span = (at(warm_ms), at(start_ms), at(end_ms));
        let moved = retail
            .iter()
            .filter(|sample| (warm_ms..=end_ms).contains(&sample.time_ms))
            .collect::<Vec<_>>()
            .windows(2)
            .any(|pair| place(pair[0]).horizontal_distance(place(pair[1])) > SERVER_MOVE_M);
        let (Some(warm_at), Some(begin), Some(end)) = span else {
            warm_ms = start_ms;
            continue;
        };
        let first = records.partition_point(|(time_ms, ..)| *time_ms < warm_ms);
        let mut body = TrackedBody::new(warm_at);
        let mut body_begin = warm_at;
        let (mut keys, mut acted, mut swam) = (false, false, false);
        let mut applied = moves.from(warm_ms);
        for (time_ms, record, view) in records[first..]
            .iter()
            .take_while(|(time_ms, ..)| *time_ms < end_ms)
        {
            let Some(mut input) = sim::camera::track_input(record, *view, false) else {
                continue;
            };
            input.view = None;
            let characters = mobs.at(*time_ms);
            let ground = AmongCharacters {
                ground,
                characters: &characters,
            };
            let ground = &ground;
            let key_moved =
                moves.apply_before(&mut applied, *time_ms, &mut body, ground, sea_level_m);
            if *time_ms >= start_ms {
                let intent = input.character.intent;
                keys |= intent.forward != 0 || intent.right != 0;
                acted |= input.action_started || intent.dodge || key_moved;
            } else {
                body_begin = body.position();
            }
            body.record(input, ground, sea_level_m);
            if *time_ms >= start_ms {
                swam |= body.is_swimming();
            } else {
                body_begin = body.position();
            }
        }
        if !moved {
            let motion = match (swam, acted, keys) {
                (true, ..) => Motion::Swimming,
                (false, true, _) => Motion::Acting,
                (false, false, true) => Motion::Walking,
                (false, false, false) => Motion::Still,
            };
            windows.push(KeyWindow {
                start_ms,
                motion,
                retail: motion_of(begin, end),
                body: motion_of(body_begin, body.position()),
            });
        }
        warm_ms = start_ms;
    }
    windows
}

/// The summary of `compared`.
pub fn summarize(compared: &[Compared], server_moves: usize) -> ReplaySummary {
    let percentiles = |mut values: Vec<f32>| {
        values.sort_by(f32::total_cmp);
        let at = |share: f32| {
            #[allow(
                clippy::cast_precision_loss,
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "an index into tens of thousands of places"
            )]
            let index = ((values.len().saturating_sub(1)) as f32 * share) as usize;
            values.get(index).copied().unwrap_or(f32::NAN)
        };
        [at(0.5), at(0.9), at(0.99)]
    };
    let distance = |place: &Compared| place.horizontal_m().hypot(place.height_m());
    #[allow(clippy::cast_precision_loss, reason = "counts of tens of thousands")]
    let share = |limit: f32| {
        compared
            .iter()
            .filter(|place| distance(place) > limit)
            .count() as f32
            / compared.len().max(1) as f32
    };
    ReplaySummary {
        compared: compared.len(),
        server_moves,
        horizontal_m: percentiles(compared.iter().map(Compared::horizontal_m).collect()),
        height_m: percentiles(
            compared
                .iter()
                .map(|place| place.height_m().abs())
                .collect(),
        ),
        past_measure_share: share(MEASURE_GAP_M),
        snapped_share: share(CorrectionLimits::RETAIL.full_m),
        no_camera_share: compared.iter().filter(|place| !place.camera).count() as f32
            / compared.len().max(1) as f32,
    }
}

/// The ground of `level` of the content of `layout`, as the sim builds it, and the sea level
/// ([`nw_sim_core::player_level_ground`]).
pub fn level_ground(layout: &ContentLayout, level: &str) -> (LevelGround<Arc<WorldFile>>, f32) {
    nw_sim_core::player_level_ground(layout, level).expect("run `just collision` first")
}

/// The repository root.
pub fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

#[cfg(test)]
mod tests {
    use nw_content::layout::repo_layout;
    use nw_content::player_attacks::{PlayerAttacks, stance_key};

    use super::*;

    /// The weapon the tutorial gives (`1hSwordT2_FTUE`).
    const TUTORIAL_SWORD: &str = "1H_Melee,Sword";
    /// Until when each of [`LEDGERS`] holds the tutorial sword, ms from its first record
    /// (Observed: the own paperdoll's main hand, `run15/lockaim2/seqmine.py`: the blunderbuss from
    /// 448.2 s in the retail run, the great axe from 654.1 s in the Linux run).
    const SWORD_UNTIL_MS: [u64; 2] = [448_200, 654_100];
    const MEDIAN: f32 = 0.5;
    const NINETIETH: f32 = 0.9;

    /// One ledger as the replays read it: retail's own places, the input records, the moves of
    /// the attack key with the tutorial sword, and the mobs' bodies.
    struct Run {
        retail: Vec<PlayerSample>,
        records: Vec<(u64, InputRecord, sim::camera::RecordView)>,
        moves: KeyMoves,
        mobs: MobBodies,
    }

    /// The run of `ledger`, whose player holds the tutorial sword until `sword_until_ms`.
    fn run_of(ledger: &str, sword_until_ms: u64) -> Run {
        let layout = repo_layout();
        let table = PlayerAttacks::load(&layout).expect("run `content-tool player-attacks` first");
        let sword = table
            .stance(stance_key(TUTORIAL_SWORD))
            .expect("the sword's stance");
        let creatures = CreatureAnimations::load(&layout)
            .expect("run `content-tool creature-animations` first");
        let bytes = read_ledger(&repo().join(ledger)).expect("ledger");
        let trace = trace_ledger(&bytes, &[]);
        let records = input_records(&bytes);
        let sequences = PlayerSequences::load(&layout).expect("the player sequence table");
        let moves = key_moves(
            &records,
            &record_times(&records),
            &sequences,
            |message_ms| {
                (
                    sim::world::KeyFire::Attacks,
                    (message_ms < sword_until_ms).then_some(sword),
                )
            },
        );
        Run {
            mobs: MobBodies::of(&trace.mobs, &creatures),
            retail: trace.player,
            records,
            moves,
        }
    }

    /// The value at `share` of the sorted `values`; NaN without values.
    fn quantile(values: &[f32], share: f32) -> f32 {
        #[allow(
            clippy::cast_precision_loss,
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "an index into a few thousand values"
        )]
        let index = (values.len().saturating_sub(1) as f32 * share) as usize;
        values.get(index).copied().unwrap_or(f32::NAN)
    }
    const TUTORIAL_LEVEL: &str = "ftue_v2";
    /// The report's time windows, ms.
    const WINDOW_MS: u64 = 10_000;
    const MS_PER_SECOND: u64 = 1_000;
    const PERCENT: f32 = 100.0;
    /// The tutorial ship's deck lies above this height, m (the deck at 89.3 m, the sea at 20 m).
    const SHIP_DECK_ABOVE_M: f32 = 80.0;
    /// The tutorial level lies west of this x, m; the open world (the start beach at 9,600 m) east.
    const TUTORIAL_WEST_OF_M: f32 = 2_000.0;
    /// Whether a retail place lies in a part of the run.
    type InPart = fn(Position) -> bool;
    /// The parts of a tutorial run the report sums apart.
    const PARTS: [(&str, InPart); 3] = [
        ("ship", |at| {
            at.x < TUTORIAL_WEST_OF_M && at.z > SHIP_DECK_ABOVE_M
        }),
        ("sea and beach", |at| {
            at.x < TUTORIAL_WEST_OF_M && at.z <= SHIP_DECK_ABOVE_M
        }),
        ("open world", |at| at.x >= TUTORIAL_WEST_OF_M),
    ];
    /// The retail captures of the tutorial (a new character, ship to beach), each with the most
    /// share of its places the replay may have past [`MEASURE_GAP_M`] in each of [`PARTS`] (the result of
    /// 2026-09-24 plus 0.02; `None`: the run has no such part). Lower one when a change brings
    /// the share down; a change that passes one is a step back.
    const LEDGERS: [(&str, [Option<f32>; 3]); 2] = [
        (
            "local-data/captures/own/newchar-retail-2026-09-18/ledger.bin",
            [Some(0.93), Some(0.47), Some(0.38)],
        ),
        (
            "local-data/captures/own/newchar-linux-2026-09-12/ledger.bin",
            [Some(0.41), Some(0.54), None],
        ),
    ];

    #[test]
    fn the_server_character_follows_retail_keys_like_the_client_controller() {
        /// One second of keys, after one second of warm-up: short enough that the camera is not
        /// needed, long enough to show speed, acceleration and turning.
        const WINDOW_MS: u64 = 1_000;
        let (ground, sea) = level_ground(&repo_layout(), TUTORIAL_LEVEL);
        for ((ledger, _), sword_until_ms) in LEDGERS.into_iter().zip(SWORD_UNTIL_MS) {
            let Run {
                retail,
                records,
                moves,
                mobs,
            } = run_of(ledger, sword_until_ms);
            let keys_only = key_windows(
                &records,
                &retail,
                &KeyMoves::default(),
                &MobBodies::default(),
                &ground,
                sea,
                WINDOW_MS,
            );
            let windows = key_windows(&records, &retail, &moves, &mobs, &ground, sea, WINDOW_MS);
            println!(
                "{ledger}: {} windows, {} attacks, {} charge holds",
                windows.len(),
                moves.attacks.len(),
                moves.charges.len()
            );
            let acting = |set: &[KeyWindow]| {
                let starts: Vec<u64> = windows
                    .iter()
                    .filter(|window| window.motion == Motion::Acting)
                    .map(|window| window.start_ms)
                    .collect();
                let mut errors: Vec<f32> = set
                    .iter()
                    .filter(|window| starts.contains(&window.start_ms))
                    .map(KeyWindow::error_m)
                    .collect();
                errors.sort_by(f32::total_cmp);
                errors
            };
            for (name, errors) in [
                ("keys only", acting(&keys_only)),
                ("attacks", acting(&windows)),
            ] {
                println!(
                    "  the attack windows by {name}: median {:.2} m, 90% {:.2} m",
                    quantile(&errors, MEDIAN),
                    quantile(&errors, NINETIETH)
                );
            }
            for motion in [
                Motion::Still,
                Motion::Walking,
                Motion::Acting,
                Motion::Swimming,
            ] {
                let mut horizontal: Vec<f32> = windows
                    .iter()
                    .filter(|window| window.motion == motion)
                    .map(KeyWindow::error_m)
                    .collect();
                horizontal.sort_by(f32::total_cmp);
                println!(
                    "  {motion:?}: {} windows, error after 1 s median {:.2} m, 90% {:.2} m",
                    horizontal.len(),
                    quantile(&horizontal, MEDIAN),
                    quantile(&horizontal, NINETIETH)
                );
            }
            assert!(!windows.is_empty(), "{ledger}: no windows");
        }
    }

    #[test]
    #[ignore = "needs the local captures, the build 25810808 content and the open world level files"]
    fn the_mounted_own_movement_replays_against_retail() {
        use nw_content::ContentBundle;
        use nw_content::mounts::MountRules;
        use nw_content::progression::Progression;
        use nw_formats::objectstream::lowercase_crc32;
        /// Retail Hermit's Rally: the first race of the mount quest chain on Moonshadow.
        const LEDGER: &str = "local-data/captures/ow captures extracted/01-Get_Mounts-cd14fc4d0041e80e/\
            ef_tour_0-Hermit-s-Rally/ledger.bin";
        const OPEN_WORLD_LEVEL: &str = "newworld_vitaeeterna";
        const HORSE: &str = "Mount_Horse_1";
        /// Riding after the mount quest's 500 (its success event).
        const RIDING_EXPERIENCE: u32 = 500;
        /// The ride's errors with the rider's camera model: 1.11 m and 0.07 m (median).
        const RIDDEN_MEDIAN_M: f32 = 1.5;
        const RIDDEN_HEIGHT_MEDIAN_M: f32 = 0.2;
        let layout = repo_layout();
        let bundle = ContentBundle::load(&layout).expect("bundle");
        let mounts = MountRules::from_tables(&bundle.tables);
        let progression = Progression::of_tables(&bundle.tables);
        let mount_type = mounts
            .mount(lowercase_crc32(HORSE))
            .and_then(|mount| mounts.mount_type(mount))
            .expect("the horse's type");
        let rank = progression
            .tradeskill(&mount_type.tradeskill)
            .map_or(0, |riding| riding.rank_of(RIDING_EXPERIENCE).0);
        let movement = mounts
            .movement(mount_type, rank)
            .expect("the horse's movement");
        let (ground, sea) = level_ground(&layout, OPEN_WORLD_LEVEL);
        let bytes = read_ledger(&repo().join(LEDGER)).expect("ledger");
        let trace = trace_ledger(&bytes, &[]);
        let records = input_records(&bytes);
        let paces = MountPaces::of(movement);
        let riding = Riding {
            samples: &trace.player_mount,
            paces,
        };
        let (compared, moves) = replay(
            &records,
            &trace.player,
            &KeyMoves::default(),
            &MobBodies::default(),
            Some(riding),
            &ground,
            sea,
        );
        let mounted_at = |time_ms: u64| {
            trace
                .player_mount
                .iter()
                .take_while(|sample| sample.time_ms <= time_ms)
                .filter_map(|sample| sample.mounted)
                .last()
                .unwrap_or(false)
        };
        let (ridden, walked): (Vec<Compared>, Vec<Compared>) =
            compared.iter().partition(|place| mounted_at(place.time_ms));
        let ridden_summary = summarize(&ridden, moves);
        println!("rank {rank}, ridden: {ridden_summary:?}");
        println!("walked: {:?}", summarize(&walked, 0));
        assert!(!ridden.is_empty(), "the ride is compared");
        // The walking camera model held a rider 2.0 m up and 2.69 m behind (median).
        assert!(
            ridden_summary.horizontal_m[0] < RIDDEN_MEDIAN_M,
            "ridden median {} m",
            ridden_summary.horizontal_m[0]
        );
        assert!(
            ridden_summary.height_m[0] < RIDDEN_HEIGHT_MEDIAN_M,
            "ridden height median {} m",
            ridden_summary.height_m[0]
        );
    }

    #[test]
    fn the_tutorial_own_movement_replays_against_retail() {
        let (ground, sea) = level_ground(&repo_layout(), TUTORIAL_LEVEL);
        for ((ledger, most_past_measure), sword_until_ms) in LEDGERS.into_iter().zip(SWORD_UNTIL_MS)
        {
            let Run {
                retail, records, ..
            } = run_of(ledger, sword_until_ms);
            // The sim moves the body by the keys and the camera: not by the attacks' animations,
            // not among the mobs' bodies (the measure of both: the key windows).
            let (compared, moves) = replay(
                &records,
                &retail,
                &KeyMoves::default(),
                &MobBodies::default(),
                None,
                &ground,
                sea,
            );
            let summary = summarize(&compared, moves);
            println!("{ledger}: {summary:?}");
            for window in compared.chunk_by(|a, b| a.time_ms / WINDOW_MS == b.time_ms / WINDOW_MS) {
                let window_summary = summarize(window, 0);
                let first = window[0];
                println!(
                    "  {:>4} s at ({:.0}, {:.0}, {:.1}): h {:.2}/{:.2} m, z {:.2} m, past the measure gap {:.0}%",
                    first.time_ms / MS_PER_SECOND,
                    first.retail.x,
                    first.retail.y,
                    first.retail.z,
                    window_summary.horizontal_m[0],
                    window_summary.horizontal_m[1],
                    window_summary.height_m[0],
                    window_summary.past_measure_share * PERCENT
                );
            }
            for ((part, bounds), most) in PARTS.into_iter().zip(most_past_measure) {
                let inside: Vec<Compared> = compared
                    .iter()
                    .filter(|place| bounds(place.retail))
                    .copied()
                    .collect();
                let part_summary = summarize(&inside, 0);
                println!("  {part}: {part_summary:?}");
                if let Some(most) = most {
                    assert!(
                        part_summary.past_measure_share <= most,
                        "{ledger}, {part}: {} of the places are past the measure gap (at most {most})",
                        part_summary.past_measure_share
                    );
                }
            }
            let mut worst: Vec<&Compared> = compared.iter().collect();
            worst.sort_by(|a, b| {
                b.horizontal_m()
                    .hypot(b.height_m())
                    .total_cmp(&a.horizontal_m().hypot(a.height_m()))
            });
            for place in worst.iter().take(10) {
                println!("  worst {place:?}");
            }
            assert!(summary.compared > 0, "{ledger}: nothing compared");
        }
    }
}
