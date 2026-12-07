// SPDX-License-Identifier: AGPL-3.0-or-later
//! The client's own check of each own state the server sends (build 25810808; findings
//! `2026-12-06-client-take-over-check.md` of the research repository, read again in the
//! decompile of `local-data/re-sweep/`): the one home of the rule that says when the real client
//! takes over its own player (replays its inputs from the server's state, the `REPL` line of the
//! client trace) and when it pulls its body in. The live replay (`sim live-replay`) and the test
//! bot's own state check use it, so that no test passes a state the client would refuse.
//!
//! **Take-over** (Observed, `FUN_14486e790` → `FUN_14485c910` → event `0x49e034ee` →
//! `FUN_141ff9f40` → `FUN_1421ae2c0`): the client finds its own record of the input counter the
//! server's state names, and compares the four slayer layers of the record with the server's,
//! in layer order, each by exact equality ([`compare`]). Sequence time, body place, body turn and
//! look are not read. When a layer does not match, `FUN_14486c3b0` first absorbs the mismatch
//! with an upper-body reaction fix-up when the fourth layer's state or started counter differ
//! ([`Verdict::Absorbed`]); else the client takes over.
//!
//! **Body pull-in** (Observed, `FUN_144870090`): the place gap of the same counter is pulled in
//! with no replay of inputs ([`pull_in`]).
//!
//! **Unknown** parts of the client's check, which no caller here can answer (each mismatch names
//! the ones that could still turn it into a match, [`Mismatch::unknown_exceptions`]):
//! - the predicted components of the list at ALC `+0xcf0` and their compares (`FUN_14486e790`);
//! - bit 13 of the state's `u16` at `+0x450` (a difference is a mismatch, `FUN_14485c910`);
//! - the state slots `0x1f8`, `0x200` and `0x210` and the client flag `+0x16d3`, which skip the
//!   compare (`FUN_14485bb20`, `FUN_14485c910`);
//! - the object of ALC slot `0x8f0` (`FUN_145c52f10`, its slot 8), which skips the take-over;
//! - the answer of the player script to event `0xedf9a8c5` (`FUN_14486c3b0`), which can decide
//!   the absorb before the fourth layer is read;
//! - the client's full reset when the state's teleport byte (`+0xb`) changes (`FUN_14486fbb0`):
//!   no compare, the state is taken as it is.

use crate::cage_runner::LayerPlay;

/// The slayer layers of a player's state (Observed: the `REPL` lines of the client trace give
/// `L0` to `L3`; the server's own state children 13 to 24).
pub const LAYER_COUNT: usize = 4;
/// A layer's state or sequence that is none (Observed: `seq=-1` and `state=-1` in `REPL` lines).
pub const NO_ID: i32 = -1;
/// A wire state or sequence of 0 is none; others are the client's number plus one (Observed: of
/// the live states the client took in two traced plays, 1,327 of 1,327 carried each layer's
/// state as the client's plus one; `alc.rs` `SECOND_STATE_WIRE_OFFSET`).
const WIRE_NONE: u64 = 0;
/// The layer the upper-body reaction fix-up reads: `FUN_14486c3b0` compares the server's and the
/// record's `+0x30` (state) and `+0x34` (started) of the layer vector, 16 bytes a layer (it
/// reads it only when both vectors hold at least three layers; a player's hold
/// [`LAYER_COUNT`]).
const REACTION_LAYER: usize = 3;

/// One slayer layer of a state, as `FUN_1421ae2c0` reads it (16 bytes: `+0` state id, `+4` the
/// started counter, `+8` sequence id, `+0xc` sequence time, which is not compared).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct LayerRecord {
    /// The slayer state, counted from 0; [`NO_ID`] for none.
    pub state: i32,
    /// The input counter the state started in (the record's `u16` at `+4`).
    pub started: u16,
    /// The sequence, counted from 0; [`NO_ID`] for none.
    pub sequence: i32,
}

impl LayerRecord {
    /// A layer with no state and no sequence (Observed: `L2:state=-1,started=0x0,seq=-1`).
    pub const EMPTY: Self = Self {
        state: NO_ID,
        started: 0,
        sequence: NO_ID,
    };

    /// The layer of a wire state number `state`, its started counter and wire sequence number
    /// `sequence` ([`WIRE_NONE`]).
    #[must_use]
    pub fn from_wire(state: u64, started: u16, sequence: u64) -> Self {
        Self {
            state: client_id(state),
            started,
            sequence: client_id(sequence),
        }
    }

    /// Whether the client skips the layer: state and sequence are none on this side
    /// (`FUN_1421ae2c0` skips a layer whose four ids are all -1; see [`compare`]).
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.state == NO_ID && self.sequence == NO_ID
    }
}

/// The client's number of a wire number ([`WIRE_NONE`] is [`NO_ID`]).
fn client_id(wire: u64) -> i32 {
    if wire == WIRE_NONE {
        NO_ID
    } else {
        i32::try_from(wire - 1).unwrap_or(NO_ID)
    }
}

/// The four layers of one state.
pub type Layers = [LayerRecord; LAYER_COUNT];

/// The four layers of a state that plays nothing.
pub const EMPTY_LAYERS: Layers = [LayerRecord::EMPTY; LAYER_COUNT];

/// One layer's change in an own state: the wire state, the started counter and the wire
/// sequence, each `None` when the state leaves it as it was (Observed: the own state children 13
/// to 24 come only on a change, `alc.rs` `SlayerState`).
pub type WireChange = (Option<u64>, Option<u16>, Option<u64>);

impl LayerRecord {
    /// This layer after an own state's change `change`: each part it sends takes the place of
    /// this one's.
    #[must_use]
    pub fn with_change(self, (state, started, sequence): WireChange) -> Self {
        Self {
            state: state.map_or(self.state, client_id),
            started: started.unwrap_or(self.started),
            sequence: sequence.map_or(self.sequence, client_id),
        }
    }
}

/// A player's own record of the four layers, kept record by record from the layers its script
/// runner plays ([`crate::cage_runner::CageRunner::step`]): a layer that plays a sequence holds its state, the
/// counter of the record its fragment (or state) started in and its sequence; a layer that
/// stopped holds none from the record it stopped in; a layer that never played keeps what the
/// player had (the spawn state's). Inferred: the same rule the server's own states follow from
/// the same runner (sim `SlayerTrack::cage_step` and `cage_due`), so a client runner and the
/// server's give the same record when they read the same records.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnRecord {
    layers: Layers,
    /// The play of each layer in the record before.
    plays: [Option<LayerPlay>; LAYER_COUNT],
}

impl OwnRecord {
    /// A record that holds `layers` (the spawn state's) and plays nothing yet.
    #[must_use]
    pub fn new(layers: Layers) -> Self {
        Self {
            layers,
            plays: Default::default(),
        }
    }

    /// The layers it holds.
    #[must_use]
    pub const fn layers(&self) -> &Layers {
        &self.layers
    }

    /// Takes the layers `plays` of the runner after the record of counter `counter`; the
    /// layers of that record.
    pub fn step(&mut self, plays: &[LayerPlay], counter: u16) -> Layers {
        for (layer, (own, before)) in self.layers.iter_mut().zip(&mut self.plays).enumerate() {
            let now = plays
                .iter()
                .find(|play| usize::from(play.layer) == layer && play.sequence.is_some());
            match (now, before.as_ref()) {
                (Some(now), before) => {
                    let fresh = before.is_none_or(|before| {
                        before.started_ms != now.started_ms || before.state != now.state
                    });
                    *own = LayerRecord {
                        state: i32::from(now.state),
                        started: if fresh { counter } else { own.started },
                        sequence: now
                            .sequence
                            .and_then(|sequence| i32::try_from(sequence).ok())
                            .unwrap_or(NO_ID),
                    };
                }
                (None, Some(_)) => {
                    *own = LayerRecord {
                        started: counter,
                        ..LayerRecord::EMPTY
                    };
                }
                (None, None) => {}
            }
            *before = now.cloned();
        }
        self.layers
    }
}

/// The part of a layer that did not match, in the order `FUN_1421ae2c0` decides them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Part {
    /// The sequence ids differ.
    Sequence,
    /// The state ids differ.
    State,
    /// The started counters differ (state and sequence match).
    Started,
}

impl Part {
    /// A short name for reports.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Sequence => "sequence",
            Self::State => "state",
            Self::Started => "started",
        }
    }
}

/// An exception of the client's compare whose data this build does not hold: it could turn a
/// mismatch into a match. A mismatch is still counted as a take-over: no test passes what the
/// client might refuse.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum UnknownException {
    /// A character value (the server's state object, slot `0x50`) equal to the player script's
    /// constant `+0xef0` makes the sequences match (`FUN_1421ae2c0`). Value and constant:
    /// Unknown.
    CharacterValue,
    /// Both sequences give the same value of the script instance's slot `0x2a0`, and one of the
    /// two sequence entries (slot `0x1f0`) has flag bit 6, 7 or 8 (`FUN_1421ae2c0`). The values
    /// and the flags: Unknown.
    SequenceGroup,
    /// One state is none and the other equals the player script's constant `+0x1160`
    /// (`FUN_1421ae2c0`). The constant: Unknown (Inferred: the upper layer's state with no
    /// action, 44, which the client holds while the server's stopped slot sends none).
    RestState,
    /// The started counters count only when the player script's handler of event `0x336fb11c`
    /// (`FUN_14214cbe0`) sets byte `+0x31`: for some server states (script constants `+0xf20`,
    /// `+0x9b0`), a character value (`+0x920`) and some tags. The full list: Unknown.
    StartedCompare,
}

impl UnknownException {
    /// A short name for reports.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::CharacterValue => "character value (+0xef0)",
            Self::SequenceGroup => "sequence group (slot 0x2a0, flags 6-8)",
            Self::RestState => "rest state (+0x1160)",
            Self::StartedCompare => "started compare list (FUN_14214cbe0)",
        }
    }
}

/// The unknown exceptions of a sequence mismatch.
const SEQUENCE_EXCEPTIONS: [UnknownException; 2] = [
    UnknownException::CharacterValue,
    UnknownException::SequenceGroup,
];
/// The unknown exception of a state mismatch with one side none.
const REST_STATE_EXCEPTIONS: [UnknownException; 1] = [UnknownException::RestState];
/// The unknown exception of a started mismatch.
const STARTED_EXCEPTIONS: [UnknownException; 1] = [UnknownException::StartedCompare];

/// The first layer that did not match, with both sides.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mismatch {
    /// The layer, 0 to 3.
    pub layer: usize,
    /// What did not match.
    pub part: Part,
    /// The client's own record of the layer.
    pub record: LayerRecord,
    /// The server's state of the layer.
    pub server: LayerRecord,
}

impl Mismatch {
    /// The exceptions of the client whose data is Unknown here and that could make this layer
    /// match.
    #[must_use]
    pub fn unknown_exceptions(&self) -> &'static [UnknownException] {
        match self.part {
            Part::Sequence => &SEQUENCE_EXCEPTIONS,
            Part::State if self.record.state == NO_ID || self.server.state == NO_ID => {
                &REST_STATE_EXCEPTIONS
            }
            Part::State => &[],
            Part::Started => &STARTED_EXCEPTIONS,
        }
    }
}

/// What the client does with one own state the server sends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// Every layer matches: no take-over.
    Same,
    /// A layer does not match, but the fourth layer's state or started counter differ: the
    /// client fixes up the upper-body reaction and does not take over (`FUN_14486c3b0`; console
    /// variable `IgnoreUpperBodyReactions`, default 1, "Set to skip rollbacks by upper body
    /// reactions.", registered in `FUN_14485f060`).
    Absorbed(Mismatch),
    /// The client takes over: it copies the server's state into its record and replays its
    /// newer inputs (`FUN_142a25ba0`, `FUN_14486f2a0`).
    TakeOver(Mismatch),
}

impl Verdict {
    /// Whether the client takes over.
    #[must_use]
    pub const fn is_take_over(&self) -> bool {
        matches!(self, Self::TakeOver(_))
    }
}

/// The part of `server` that does not match `record` for one layer, by `FUN_1421ae2c0`: a layer
/// with state and sequence none on both sides is skipped; else the sequences must be equal, the
/// states must be equal, and the started counters must be equal ([`UnknownException`] lists the
/// exceptions this build cannot answer; they are not applied).
#[must_use]
pub fn layer_part(record: LayerRecord, server: LayerRecord) -> Option<Part> {
    if record.is_empty() && server.is_empty() {
        None
    } else if record.sequence != server.sequence {
        Some(Part::Sequence)
    } else if record.state != server.state {
        Some(Part::State)
    } else if record.started != server.started {
        Some(Part::Started)
    } else {
        None
    }
}

/// What the client does with a server state of layers `server` against its own record `record`
/// of the same input counter: the first layer that does not match (`FUN_1421ae2c0` stops at the
/// first), then the upper-body reaction fix-up of `FUN_14486c3b0` (the fourth layer's state or
/// started counter differ: absorbed), else a take-over.
#[must_use]
pub fn compare(record: &Layers, server: &Layers) -> Verdict {
    let Some(mismatch) = record
        .iter()
        .zip(server)
        .enumerate()
        .find_map(|(layer, (own, sent))| {
            layer_part(*own, *sent).map(|part| Mismatch {
                layer,
                part,
                record: *own,
                server: *sent,
            })
        })
    else {
        return Verdict::Same;
    };
    let (own, sent) = (record[REACTION_LAYER], server[REACTION_LAYER]);
    let reaction_differs = own.state != sent.state || own.started != sent.started;
    if reaction_differs {
        Verdict::Absorbed(mismatch)
    } else {
        Verdict::TakeOver(mismatch)
    }
}

/// The client's place correction limits (`g_localPlayer_*`, defaults written at `0x140FEC21A`,
/// registered by `FUN_141031800`; `docs/client-patch.md`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CorrectionLimits {
    /// `CorrectionThreshold` (`+0x2f0`): no correction while the gap is at most this, m.
    pub threshold_m: f32,
    /// `IdleHorizontalCorrectionThreshold` (`+0x2f8`): at rest on the ground, no correction while
    /// the gap on the ground plane is at most this, m.
    pub idle_horizontal_m: f32,
    /// `IdleVerticalCorrectionThreshold` (`+0x2f4`): and the height gap at most this, m.
    pub idle_vertical_m: f32,
    /// `ErrorDistanceForFullCorrection` (`+0x304`): past this (plus the missed states' share) the
    /// whole gap is pulled in at once, m.
    pub full_m: f32,
    /// `AddedErrorDistancePerMissedServerState` (`+0x2fc`), m.
    pub per_missed_state_m: f32,
    /// `AddedErrorDistanceMaxMissedServerStates` (`+0x300`).
    pub max_missed_states: u16,
}

impl CorrectionLimits {
    /// The retail client's limits. A client patched by `scripts/patch-client.py` has looser
    /// ones; a test checks against these, the strictest.
    pub const RETAIL: Self = Self {
        threshold_m: 0.01,
        idle_horizontal_m: 0.3,
        idle_vertical_m: 0.5,
        full_m: 1.0,
        per_missed_state_m: 0.4,
        max_missed_states: 5,
    };

    /// The limits of the client patched by `scripts/patch-client.py` (`CORRECTION_LIMIT_M`, since
    /// 2026-12-01): the correction threshold and the idle horizontal threshold raised to 0.5 m,
    /// the others retail's.
    pub const PATCHED: Self = Self {
        threshold_m: 0.5,
        idle_horizontal_m: 0.5,
        ..Self::RETAIL
    };
}

/// What the client does with the place gap of one own state ([`pull_in`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum PullIn {
    /// No correction.
    None,
    /// The gap is pulled in step by step (`FUN_14486c020`: a share of it each local step until
    /// the blend reaches 1; the share per step: Unknown).
    Blend,
    /// The whole remaining gap is pulled in at once (`ApplyCorrection`).
    Snap,
}

/// What the client's body was doing at the record, for [`pull_in`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BodyRest {
    /// Every speed part of the predicted state is below the client's small epsilon
    /// (`DAT_14a310fd0`, value Unknown): a caller that cannot tell gives `false`, the stricter
    /// limit.
    pub still: bool,
    /// The predicted state stands on the ground (state slot `0xe0`, Inferred).
    pub grounded: bool,
}

/// What the client does with the gap `gap` (server place minus the own record's place of the
/// same counter, m: x, y, height) after `missed_states` missed server states, by `limits`
/// (`FUN_144870090`): at rest on the ground, nothing while the plane gap and the height gap are
/// within the idle limits; nothing while the gap is within the threshold; the whole gap at once
/// past the full distance plus the missed states' share; else a blend. The slow-down path of
/// input bit 0 (`ApplyCorrectionSlowDownEnd`) and the physics snap after failed corrections
/// (`FUN_144859cf0`) are not part of it (their inputs: Unknown).
#[must_use]
pub fn pull_in(
    gap: [f32; 3],
    rest: BodyRest,
    missed_states: u16,
    limits: &CorrectionLimits,
) -> PullIn {
    let [x, y, height] = gap;
    let plane = x.hypot(y);
    let distance = plane.hypot(height);
    if rest.still
        && rest.grounded
        && plane <= limits.idle_horizontal_m
        && height.abs() <= limits.idle_vertical_m
    {
        return PullIn::None;
    }
    if distance <= limits.threshold_m {
        return PullIn::None;
    }
    let missed = f32::from(missed_states.min(limits.max_missed_states));
    if distance <= limits.full_m + missed * limits.per_missed_state_m {
        PullIn::Blend
    } else {
        PullIn::Snap
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A layer of `state`, `started` and `sequence`.
    const fn layer(state: i32, started: u16, sequence: i32) -> LayerRecord {
        LayerRecord {
            state,
            started,
            sequence,
        }
    }

    /// The layers of the first `REPL all` line of the 2026-12-06 14:28 UTC trace
    /// (`live-20261206d/slayer.log`): `L0:state=30,started=0x1,seq=1080 L1:state=44,started=0x1,
    /// seq=-1 L2:state=-1,started=0x0,seq=-1 L3:state=-1,started=0x0,seq=-1`.
    const STAND: Layers = [
        layer(30, 1, 1080),
        layer(44, 1, NO_ID),
        LayerRecord::EMPTY,
        LayerRecord::EMPTY,
    ];

    #[test]
    fn a_change_replaces_only_the_parts_it_sends() {
        let before = layer(30, 1, 1080);
        assert_eq!(
            before.with_change((None, None, Some(1101))),
            layer(30, 1, 1100)
        );
        assert_eq!(
            before.with_change((Some(0), Some(9), Some(0))),
            layer(NO_ID, 9, NO_ID)
        );
        assert_eq!(before.with_change((None, None, None)), before);
    }

    /// A play of `layer` in `state` with `sequence`, its fragment started at `started_ms`.
    fn play(layer: u8, state: u8, sequence: Option<u32>, started_ms: u64) -> LayerPlay {
        LayerPlay {
            layer,
            state,
            sequence,
            fragment: String::new(),
            started_ms,
        }
    }

    #[test]
    fn the_own_record_restarts_a_layer_only_when_its_fragment_or_state_starts_again() {
        let mut record = OwnRecord::new(STAND);
        // The upper layers never played: they keep the spawn state's.
        let first = record.step(&[play(0, 30, Some(1080), 0)], 5);
        assert_eq!(first[0], layer(30, 5, 1080));
        assert_eq!(first[1], STAND[1]);
        // The same fragment on: the started counter stays; a sequence change alone keeps it too.
        assert_eq!(
            record.step(&[play(0, 30, Some(1080), 0)], 6)[0],
            layer(30, 5, 1080)
        );
        assert_eq!(
            record.step(&[play(0, 30, Some(1081), 0)], 7)[0],
            layer(30, 5, 1081)
        );
        // A new fragment start: the counter of its record.
        assert_eq!(
            record.step(&[play(0, 30, Some(1081), 99)], 8)[0],
            layer(30, 8, 1081)
        );
    }

    #[test]
    fn an_upper_layer_that_stops_is_none_from_its_record() {
        let mut record = OwnRecord::new(STAND);
        let playing = [play(0, 30, Some(1080), 0), play(1, 2, Some(500), 0)];
        assert_eq!(record.step(&playing, 3)[1], layer(2, 3, 500));
        // The upper layer at rest gives no sequence: it stopped.
        let rest = [play(0, 30, Some(1080), 0), play(1, 44, None, 0)];
        let stopped = record.step(&rest, 4);
        assert_eq!(stopped[1], layer(NO_ID, 4, NO_ID));
        assert!(stopped[1].is_empty());
        assert_eq!(record.layers()[1], stopped[1]);
    }

    #[test]
    fn a_wire_layer_is_the_client_number_plus_one() {
        // Live own state of play-20261206c: layer 0 `[27, 382, 2422]`.
        assert_eq!(LayerRecord::from_wire(27, 382, 2422), layer(26, 382, 2421));
        assert_eq!(LayerRecord::from_wire(0, 9, 0), layer(NO_ID, 9, NO_ID));
    }

    #[test]
    fn the_same_layers_are_no_take_over() {
        assert_eq!(compare(&STAND, &STAND), Verdict::Same);
    }

    #[test]
    fn sequence_time_is_not_part_of_the_layer() {
        // The record holds no time: two states that differ only in sequence time are equal.
        let later = STAND;
        assert_eq!(compare(&STAND, &later), Verdict::Same);
    }

    #[test]
    fn another_sequence_on_the_body_layer_is_a_take_over() {
        // `REPL all` of 19:29:14.481: the server's L0 `state=25,started=0x18a,seq=3049` while
        // the client still stood.
        let mut server = STAND;
        server[0] = layer(25, 0x18a, 3049);
        let Verdict::TakeOver(mismatch) = compare(&STAND, &server) else {
            panic!("a take-over");
        };
        assert_eq!((mismatch.layer, mismatch.part), (0, Part::Sequence));
        assert_eq!(
            mismatch.unknown_exceptions(),
            &[
                UnknownException::CharacterValue,
                UnknownException::SequenceGroup
            ]
        );
    }

    #[test]
    fn the_first_layer_that_differs_is_the_one_named() {
        let mut server = STAND;
        server[1] = layer(33, 400, 2774);
        server[2] = layer(35, 400, 927);
        let Verdict::TakeOver(mismatch) = compare(&STAND, &server) else {
            panic!("a take-over");
        };
        assert_eq!(mismatch.layer, 1);
    }

    #[test]
    fn a_stopped_upper_slot_against_the_rest_state_is_a_state_mismatch_with_an_unknown_rescue() {
        // The server's stopped second slot (wire 16=00) against the client's rest state 44.
        let mut server = STAND;
        server[1] = LayerRecord::from_wire(0, 1, 0);
        let Verdict::TakeOver(mismatch) = compare(&STAND, &server) else {
            panic!("a take-over");
        };
        assert_eq!((mismatch.layer, mismatch.part), (1, Part::State));
        assert_eq!(
            mismatch.unknown_exceptions(),
            &[UnknownException::RestState]
        );
    }

    #[test]
    fn a_state_mismatch_with_both_states_set_has_no_rescue() {
        let mut server = STAND;
        server[0] = layer(31, 1, 1080);
        let Verdict::TakeOver(mismatch) = compare(&STAND, &server) else {
            panic!("a take-over");
        };
        assert_eq!(mismatch.part, Part::State);
        assert!(mismatch.unknown_exceptions().is_empty());
    }

    #[test]
    fn a_new_start_of_the_same_sequence_differs_in_the_started_counter_only() {
        // `REPL all` 19:29:14.481 and 19:29:16.160: L0 `state=25,seq=3049`, started 0x18a and
        // then 0x1bd.
        let mut record = STAND;
        record[0] = layer(25, 0x18a, 3049);
        let mut server = STAND;
        server[0] = layer(25, 0x1bd, 3049);
        let Verdict::TakeOver(mismatch) = compare(&record, &server) else {
            panic!("a take-over");
        };
        assert_eq!(mismatch.part, Part::Started);
        assert_eq!(
            mismatch.unknown_exceptions(),
            &[UnknownException::StartedCompare]
        );
    }

    #[test]
    fn an_empty_layer_on_both_sides_is_skipped_whatever_its_started_counter() {
        let mut server = STAND;
        server[2].started = 77;
        let record = STAND;
        // Layer 2 is skipped; layer 3 is empty on both sides and equal: no reaction change.
        assert_eq!(compare(&record, &server), Verdict::Same);
    }

    #[test]
    fn a_change_of_the_fourth_layer_is_absorbed_as_an_upper_body_reaction() {
        let mut server = STAND;
        server[3] = layer(20, 500, 4100);
        let Verdict::Absorbed(mismatch) = compare(&STAND, &server) else {
            panic!("absorbed");
        };
        assert_eq!(mismatch.layer, 3);
        // With the fourth layer the same, a body mismatch is a take-over again.
        let mut record = STAND;
        record[3] = server[3];
        server[0] = layer(25, 600, 3049);
        assert!(compare(&record, &server).is_take_over());
    }

    #[test]
    fn a_gap_at_rest_on_the_ground_within_the_idle_limits_is_not_pulled() {
        let rest = BodyRest {
            still: true,
            grounded: true,
        };
        let limits = CorrectionLimits::RETAIL;
        assert_eq!(pull_in([0.2, 0.2, 0.4], rest, 0, &limits), PullIn::None);
        assert_eq!(pull_in([0.25, 0.25, 0.0], rest, 0, &limits), PullIn::Blend);
    }

    #[test]
    fn a_moving_body_is_pulled_past_one_centimetre_and_snapped_past_the_full_distance() {
        let moving = BodyRest {
            still: false,
            grounded: true,
        };
        let limits = CorrectionLimits::RETAIL;
        assert_eq!(pull_in([0.005, 0.0, 0.0], moving, 0, &limits), PullIn::None);
        assert_eq!(pull_in([0.02, 0.0, 0.0], moving, 0, &limits), PullIn::Blend);
        assert_eq!(pull_in([1.1, 0.0, 0.0], moving, 0, &limits), PullIn::Snap);
        // Each missed state adds 0.4 m, at most five: 3.0 m.
        assert_eq!(pull_in([1.1, 0.0, 0.0], moving, 1, &limits), PullIn::Blend);
        assert_eq!(pull_in([2.9, 0.0, 0.0], moving, 9, &limits), PullIn::Blend);
        assert_eq!(pull_in([3.1, 0.0, 0.0], moving, 9, &limits), PullIn::Snap);
    }

    #[test]
    fn a_still_body_in_the_air_takes_the_moving_threshold() {
        let falling = BodyRest {
            still: true,
            grounded: false,
        };
        let limits = CorrectionLimits::RETAIL;
        assert_eq!(pull_in([0.2, 0.0, 0.0], falling, 0, &limits), PullIn::Blend);
    }

    #[test]
    fn the_patched_client_leaves_a_gap_up_to_half_a_metre_and_snaps_as_retail() {
        let moving = BodyRest {
            still: false,
            grounded: true,
        };
        let limits = CorrectionLimits::PATCHED;
        assert_eq!(pull_in([0.4, 0.0, 0.0], moving, 0, &limits), PullIn::None);
        assert_eq!(pull_in([0.6, 0.0, 0.0], moving, 0, &limits), PullIn::Blend);
        assert_eq!(pull_in([1.1, 0.0, 0.0], moving, 0, &limits), PullIn::Snap);
    }
}
