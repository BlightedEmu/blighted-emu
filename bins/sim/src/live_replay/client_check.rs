// SPDX-License-Identifier: AGPL-3.0-or-later
//! The main score of `sim live-replay`: each own state the server sends, checked as the real
//! client checks it ([`nw_sim_core::take_over`]). For each own state number the client finds its
//! own record of that input counter and compares the four slayer layers; a mismatch is a
//! take-over (the `REPL` line, the rubber banding), unless the fourth layer absorbs it. The place
//! gap of the same counter gives the body pull-in.
//!
//! The client's own record of each counter comes from the client trace:
//! - **traced**: the `layers=` part of the body trace's `OWN` line (`ownaction.js` version 5),
//!   the predicted state the client compares, exactly;
//! - **inferred** (traces before 2026-12-06): from the client's own plays (`RESOLVE play`):
//!   the body layer's sequence at every record from its newest play to the client's next
//!   take-over (`REPL`), the upper layers' sequences only at the record of their own play (the
//!   trace names plays, not their ends). The state and the started counter of an own play are
//!   not traced; those parts are not compared. What the client took from the live sim is the
//!   live sim's choice, not the client's own, so a record that holds it is not compared either
//!   (`client_records` in the parent module).
//!
//! A part neither side's data names is not compared; a part only one side names takes that
//! side's value on both. So a test never counts an Unknown part as a match it is not: it is
//! left out and the report says how many records it compared.

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;

use nw_content::player_slayer::PlayerSlayer;
use nw_sim_core::take_over::{
    self, BodyRest, CorrectionLimits, LAYER_COUNT, LayerRecord, Layers, Mismatch, NO_ID, Part,
    PullIn, UnknownException, Verdict,
};

/// The most mismatched records listed with both sides.
const FIRST_MISMATCHES: usize = 20;
/// A gap between two client records longer than this (ms) is a pause, not play time.
const LONGEST_RECORD_GAP_MS: u64 = 1_000;
/// Milliseconds in one minute.
const MS_PER_MINUTE: f64 = 60_000.0;

/// One layer's change in an own state ([`take_over::WireChange`]).
pub(super) type WireLayer = take_over::WireChange;

/// What is known of one layer.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct KnownLayer {
    /// The state; `None` when not known.
    pub(super) state: Option<i32>,
    /// The started counter; `None` when not known.
    pub(super) started: Option<u16>,
    /// The sequence; `None` when not known.
    pub(super) sequence: Option<i32>,
}

impl KnownLayer {
    /// A layer known whole.
    pub(super) const fn whole(layer: LayerRecord) -> Self {
        Self {
            state: Some(layer.state),
            started: Some(layer.started),
            sequence: Some(layer.sequence),
        }
    }

    /// A layer whose sequence alone is known.
    pub(super) const fn sequence_only(sequence: i32) -> Self {
        Self {
            state: None,
            started: None,
            sequence: Some(sequence),
        }
    }

    /// Applies an own state's change of the layer.
    fn apply(&mut self, (state, started, sequence): WireLayer) {
        let wire = LayerRecord::from_wire(
            state.unwrap_or_default(),
            started.unwrap_or_default(),
            sequence.unwrap_or_default(),
        );
        if state.is_some() {
            self.state = Some(wire.state);
        }
        if started.is_some() {
            self.started = started;
        }
        if sequence.is_some() {
            self.sequence = Some(wire.sequence);
        }
    }

    const fn is_known(self) -> bool {
        self.state.is_some() || self.started.is_some() || self.sequence.is_some()
    }
}

/// What is known of the four layers.
pub(super) type KnownLayers = [KnownLayer; LAYER_COUNT];

/// The record and the server's state with every part only one side names given that side's
/// value on both (a part neither names: none on both); `None` when the client's record of the
/// counter is not known at all.
fn compared_pair(client: &KnownLayers, server: &KnownLayers) -> Option<(Layers, Layers)> {
    if !client.iter().any(|layer| layer.is_known()) {
        return None;
    }
    let pick = |own: Option<i32>, other: Option<i32>| {
        let own = own.or(other).unwrap_or(NO_ID);
        (own, other.unwrap_or(own))
    };
    let mut record = take_over::EMPTY_LAYERS;
    let mut sent = take_over::EMPTY_LAYERS;
    for (layer, (own, other)) in client.iter().zip(server).enumerate() {
        let (state, server_state) = pick(own.state, other.state);
        let (sequence, server_sequence) = pick(own.sequence, other.sequence);
        let started = own.started.or(other.started).unwrap_or_default();
        record[layer] = LayerRecord {
            state,
            started,
            sequence,
        };
        sent[layer] = LayerRecord {
            state: server_state,
            started: other.started.unwrap_or(started),
            sequence: server_sequence,
        };
    }
    Some((record, sent))
}

/// One record of the play, as the check reads it.
pub(super) struct PlayRow {
    /// The record counter.
    pub(super) counter: u16,
    /// The weapon in the hand.
    pub(super) weapon: String,
    /// The client's time of the record, ms.
    pub(super) client_ms: Option<u64>,
    /// The client's own predicted place after the record (body trace `OWN pos`).
    pub(super) client_body: Option<[f32; 3]>,
}

/// One server's own states: the numbers it sent, in order, and its slayer changes by number.
pub(super) struct ServerSide<'a> {
    /// Every own state number sent, in order.
    pub(super) numbers: &'a [u16],
    /// The slayer changes, by own state number, in order.
    pub(super) changes: &'a [(u16, [Option<WireLayer>; LAYER_COUNT])],
    /// The body place of each own state number and whether it stood on the ground (`None`:
    /// not known).
    pub(super) bodies: &'a HashMap<u16, ([f32; 3], Option<bool>)>,
}

/// One mismatched record with both sides.
struct MismatchRow {
    counter: u16,
    weapon: String,
    take_over: bool,
    mismatch: Mismatch,
    record: Layers,
    server: Layers,
}

/// The client's check of one server's own states.
#[derive(Default)]
pub(super) struct ClientCheck {
    /// Own state numbers with a client record of that counter.
    compared: usize,
    /// Own state numbers with no client record known.
    unknown: usize,
    /// Compared with no mismatch.
    same: usize,
    /// Absorbed by the upper-body reaction fix-up.
    absorbed: usize,
    /// Take-overs by weapon and layer.
    take_overs: BTreeMap<(String, usize), usize>,
    /// Runs of take-overs on consecutive own state numbers, by weapon at their first: after a
    /// take-over the client simulates its newer records again from the server's state, which
    /// the replay cannot show, so a run is the lower count and the take-overs the upper.
    episodes: BTreeMap<String, usize>,
    /// Take-overs by layer and part.
    parts: BTreeMap<(usize, Part), usize>,
    /// Take-overs one Unknown exception of the client could still turn into a match.
    rescuable: BTreeMap<UnknownException, usize>,
    /// The first mismatched records.
    first: Vec<MismatchRow>,
    /// Pull-ins by weapon and kind.
    pulls: BTreeMap<(String, PullIn), usize>,
    /// Own state numbers with both places known.
    placed: usize,
}

impl ClientCheck {
    /// Every take-over.
    pub(super) fn take_over_count(&self) -> usize {
        self.take_overs.values().sum()
    }

    /// Every pull-in.
    pub(super) fn pull_count(&self) -> usize {
        self.pulls
            .iter()
            .filter(|((_, kind), _)| *kind != PullIn::None)
            .map(|(_, count)| count)
            .sum()
    }
}

/// Checks `server`'s own states against the client's records `client` (by counter) of the play
/// `rows`, as the client does: each own state number's layers (its changes so far) against the
/// record of that counter (a record the client already took a state of holds that state:
/// `FUN_14486e790` copies the server's state into the record after each compare), and its place
/// against the client's own place.
pub(super) fn check(
    rows: &[PlayRow],
    client: &HashMap<u16, KnownLayers>,
    server: &ServerSide<'_>,
) -> ClientCheck {
    let by_counter: HashMap<u16, &PlayRow> = rows.iter().map(|row| (row.counter, row)).collect();
    let mut result = ClientCheck::default();
    let mut known: KnownLayers = [KnownLayer::default(); LAYER_COUNT];
    let mut changes = server.changes.iter().peekable();
    let mut taken: HashMap<u16, KnownLayers> = HashMap::new();
    let mut previous_take_over: Option<u16> = None;
    let mut previous_body: Option<[f32; 3]> = None;
    for &number in server.numbers {
        while let Some((_, layers)) = changes.next_if(|(at, _)| *at <= number) {
            for (layer, change) in known.iter_mut().zip(layers) {
                if let Some(change) = change {
                    layer.apply(*change);
                }
            }
        }
        let Some(row) = by_counter.get(&number) else {
            result.unknown += 1;
            continue;
        };
        pull(&mut result, row, server, previous_body);
        previous_body = row.client_body;
        let record = taken.get(&number).or_else(|| client.get(&number));
        let Some((own, sent)) = record.and_then(|record| compared_pair(record, &known)) else {
            result.unknown += 1;
            continue;
        };
        taken.insert(number, known);
        result.compared += 1;
        let verdict = take_over::compare(&own, &sent);
        let (mismatch, is_take_over) = match verdict {
            Verdict::Same => {
                result.same += 1;
                continue;
            }
            Verdict::Absorbed(mismatch) => {
                result.absorbed += 1;
                (mismatch, false)
            }
            Verdict::TakeOver(mismatch) => (mismatch, true),
        };
        if is_take_over {
            *result
                .take_overs
                .entry((row.weapon.clone(), mismatch.layer))
                .or_default() += 1;
            *result
                .parts
                .entry((mismatch.layer, mismatch.part))
                .or_default() += 1;
            for exception in mismatch.unknown_exceptions() {
                *result.rescuable.entry(*exception).or_default() += 1;
            }
            if previous_take_over != Some(number.wrapping_sub(1)) {
                *result.episodes.entry(row.weapon.clone()).or_default() += 1;
            }
            previous_take_over = Some(number);
            tracing::debug!(
                counter = number,
                weapon = row.weapon,
                ?mismatch,
                client = ?own,
                server = ?sent,
                "take-over"
            );
        }
        if result.first.len() < FIRST_MISMATCHES {
            result.first.push(MismatchRow {
                counter: number,
                weapon: row.weapon.clone(),
                take_over: is_take_over,
                mismatch,
                record: own,
                server: sent,
            });
        }
    }
    result
}

/// Counts the client's pull-in of `row`'s own state number of `server` (`previous`: the client's
/// own place of the record before, for the rest test).
fn pull(
    result: &mut ClientCheck,
    row: &PlayRow,
    server: &ServerSide<'_>,
    previous: Option<[f32; 3]>,
) {
    let (Some(own), Some((place, grounded))) = (row.client_body, server.bodies.get(&row.counter))
    else {
        return;
    };
    let gap = [place[0] - own[0], place[1] - own[1], place[2] - own[2]];
    // Still: the client's own place did not change since the record before (Inferred: the
    // client's speed parts are not traced). On the ground: the server's body, when known; else
    // not, the stricter limit.
    let rest = BodyRest {
        still: previous == Some(own),
        grounded: grounded.unwrap_or(false),
    };
    // Missed server states: Unknown, none (the stricter full distance).
    let kind = take_over::pull_in(gap, rest, 0, &CorrectionLimits::RETAIL);
    tracing::debug!(
        counter = row.counter,
        weapon = row.weapon,
        ?kind,
        ?place,
        ?gap,
        ?rest,
        "pull-in"
    );
    result.placed += 1;
    *result.pulls.entry((row.weapon.clone(), kind)).or_default() += 1;
}

/// The play time of each weapon, minutes: the client time between each record and the next
/// (gaps over [`LONGEST_RECORD_GAP_MS`] count as that), by the weapon of the first.
pub(super) fn weapon_minutes(rows: &[PlayRow]) -> BTreeMap<String, f64> {
    let mut timed: Vec<(u64, &str)> = rows
        .iter()
        .filter_map(|row| Some((row.client_ms?, row.weapon.as_str())))
        .collect();
    timed.sort_unstable_by_key(|(at, _)| *at);
    let mut minutes: BTreeMap<String, f64> = BTreeMap::new();
    for pair in timed.windows(2) {
        let gap_ms = pair[1]
            .0
            .saturating_sub(pair[0].0)
            .min(LONGEST_RECORD_GAP_MS);
        #[allow(clippy::cast_precision_loss)]
        let gap = gap_ms as f64 / MS_PER_MINUTE;
        *minutes.entry(pair[0].1.to_owned()).or_default() += gap;
    }
    minutes
}

/// `count` per minute of `minutes` (0 with no time).
fn per_minute(count: usize, minutes: f64) -> f64 {
    #[allow(clippy::cast_precision_loss)]
    let count = count as f64;
    if minutes > 0.0 { count / minutes } else { 0.0 }
}

/// A layer as `state/started/sequence` (`-` for none).
fn layer_text(layer: LayerRecord) -> String {
    let id = |value: i32| {
        if value == NO_ID {
            "-".to_owned()
        } else {
            value.to_string()
        }
    };
    format!(
        "{}/{}/{}",
        id(layer.state),
        layer.started,
        id(layer.sequence)
    )
}

/// The fragment of `sequence` (`-` for none or not known).
fn fragment(slayer: Option<&PlayerSlayer>, sequence: i32) -> String {
    u32::try_from(sequence)
        .ok()
        .and_then(|sequence| slayer?.fragment_name(sequence))
        .unwrap_or("-")
        .to_owned()
}

/// Appends the client check of both servers to `text`: totals, take-overs a minute by weapon
/// and layer, the parts and Unknown exceptions, pull-ins, and this build's first mismatched
/// records with both sides.
pub(super) fn section(
    text: &mut String,
    (rows, traced): (&[PlayRow], bool),
    (live, now): (&ClientCheck, &ClientCheck),
    slayer: Option<&PlayerSlayer>,
) {
    let minutes = weapon_minutes(rows);
    let _ = writeln!(text, "## Client take-over check (main score)\n");
    let _ = writeln!(
        text,
        "Each own state, checked as the real client checks it (`nw_sim_core::take_over`): its four \
         slayer layers against the client's own record of the same input counter, exact state, \
         sequence and started counter; a fourth-layer change is absorbed. The client records are \
         {}. A part that the data of neither side names is not compared. Lower is better: each \
         take-over is a rubber band.\n",
        if traced {
            "traced (`OWN layers=`): exact"
        } else {
            "inferred from the client's plays and take-overs: the body layer's sequence at each \
             record, an upper layer's sequence at the record of its own play; states and started \
             counters of own plays are not traced, and a take-over's started counter is the live \
             sim's"
        }
    );
    let _ = writeln!(
        text,
        "| Server | Own states compared | No client record | Same | Absorbed | Take-overs | Take-over runs | Pull-ins (of placed) |"
    );
    let _ = writeln!(text, "|---|---|---|---|---|---|---|---|");
    for (name, side) in [("Live sim", live), ("This build", now)] {
        let _ = writeln!(
            text,
            "| {name} | {} | {} | {} | {} | {} | {} | {} ({}) |",
            side.compared,
            side.unknown,
            side.same,
            side.absorbed,
            side.take_over_count(),
            side.episodes.values().sum::<usize>(),
            side.pull_count(),
            side.placed,
        );
    }
    let _ = writeln!(text, "\n### Take-overs a minute by weapon and layer\n");
    let _ = writeln!(
        text,
        "| Weapon | Layer | Minutes | Live sim | Live / min | This build | Now / min |"
    );
    let _ = writeln!(text, "|---|---|---|---|---|---|---|");
    let keys: std::collections::BTreeSet<&(String, usize)> = live
        .take_overs
        .keys()
        .chain(now.take_overs.keys())
        .collect();
    for key in keys {
        let (weapon, layer) = key;
        let weapon_minutes = minutes.get(weapon).copied().unwrap_or_default();
        let live_count = live.take_overs.get(key).copied().unwrap_or_default();
        let now_count = now.take_overs.get(key).copied().unwrap_or_default();
        let _ = writeln!(
            text,
            "| {weapon} | {layer} | {weapon_minutes:.2} | {live_count} | {:.1} | {now_count} | {:.1} |",
            per_minute(live_count, weapon_minutes),
            per_minute(now_count, weapon_minutes),
        );
    }
    let all_minutes: f64 = minutes.values().sum();
    let _ = writeln!(
        text,
        "| all | all | {all_minutes:.2} | {} | {:.1} | {} | {:.1} |\n",
        live.take_over_count(),
        per_minute(live.take_over_count(), all_minutes),
        now.take_over_count(),
        per_minute(now.take_over_count(), all_minutes),
    );
    let _ = writeln!(text, "### Take-overs by layer and part\n");
    let _ = writeln!(text, "| Layer | Part | Live sim | This build |");
    let _ = writeln!(text, "|---|---|---|---|");
    let parts: std::collections::BTreeSet<&(usize, Part)> =
        live.parts.keys().chain(now.parts.keys()).collect();
    for key in parts {
        let _ = writeln!(
            text,
            "| {} | {} | {} | {} |",
            key.0,
            key.1.name(),
            live.parts.get(key).copied().unwrap_or_default(),
            now.parts.get(key).copied().unwrap_or_default(),
        );
    }
    let _ = writeln!(
        text,
        "\nTake-overs that an exception of the client whose data is Unknown here could still turn \
         into a match (they are counted as take-overs):\n"
    );
    let _ = writeln!(text, "| Unknown exception | Live sim | This build |");
    let _ = writeln!(text, "|---|---|---|");
    let exceptions: std::collections::BTreeSet<&UnknownException> =
        live.rescuable.keys().chain(now.rescuable.keys()).collect();
    for exception in exceptions {
        let _ = writeln!(
            text,
            "| {} | {} | {} |",
            exception.name(),
            live.rescuable.get(exception).copied().unwrap_or_default(),
            now.rescuable.get(exception).copied().unwrap_or_default(),
        );
    }
    pull_table(text, live, now);
    first_table(text, now, slayer);
}

/// The pull-ins of both servers by weapon.
fn pull_table(text: &mut String, live: &ClientCheck, now: &ClientCheck) {
    let _ = writeln!(
        text,
        "\n### Body pull-ins (`FUN_144870090`, retail limits)\n"
    );
    if live.placed == 0 && now.placed == 0 {
        let _ = writeln!(
            text,
            "The play holds no client own place (`client_body`, from the body trace's `OWN pos`): \
             not traced.\n"
        );
        return;
    }
    let _ = writeln!(
        text,
        "The server's own state place against the client's own place of the same counter. Still: \
         the client's place did not move since the record before (Inferred). The live sim's \
         ground state is not in its log: its records take the moving limit.\n"
    );
    let _ = writeln!(
        text,
        "| Weapon | Live blend | Live snap | Now blend | Now snap |"
    );
    let _ = writeln!(text, "|---|---|---|---|---|");
    let weapons: std::collections::BTreeSet<&String> = live
        .pulls
        .keys()
        .chain(now.pulls.keys())
        .map(|(weapon, _)| weapon)
        .collect();
    for weapon in weapons {
        let count = |side: &ClientCheck, kind: PullIn| {
            side.pulls
                .get(&(weapon.clone(), kind))
                .copied()
                .unwrap_or_default()
        };
        let _ = writeln!(
            text,
            "| {weapon} | {} | {} | {} | {} |",
            count(live, PullIn::Blend),
            count(live, PullIn::Snap),
            count(now, PullIn::Blend),
            count(now, PullIn::Snap),
        );
    }
}

/// This build's first mismatched records with both sides and the fragments that played.
fn first_table(text: &mut String, now: &ClientCheck, slayer: Option<&PlayerSlayer>) {
    let _ = writeln!(
        text,
        "\n### This build: the first {FIRST_MISMATCHES} mismatched records\n"
    );
    let _ = writeln!(
        text,
        "Layers as state/started/sequence (`-`: none), L0 to L3.\n"
    );
    let _ = writeln!(
        text,
        "| Counter | Weapon | Verdict | Layer | Part | Client record | Server state | Client fragment | Server fragment |"
    );
    let _ = writeln!(text, "|---|---|---|---|---|---|---|---|---|");
    let all = |layers: &Layers| {
        layers
            .iter()
            .map(|layer| layer_text(*layer))
            .collect::<Vec<_>>()
            .join(" ")
    };
    for row in &now.first {
        let _ = writeln!(
            text,
            "| {} | {} | {} | {} | {} | {} | {} | {} | {} |",
            row.counter,
            row.weapon,
            if row.take_over {
                "take-over"
            } else {
                "absorbed"
            },
            row.mismatch.layer,
            row.mismatch.part.name(),
            all(&row.record),
            all(&row.server),
            fragment(slayer, row.mismatch.record.sequence),
            fragment(slayer, row.mismatch.server.sequence),
        );
    }
    let _ = writeln!(text);
}

#[cfg(test)]
mod tests {
    use super::*;

    const STAND: LayerRecord = LayerRecord {
        state: 30,
        started: 1,
        sequence: 1080,
    };

    fn row(counter: u16, body: Option<[f32; 3]>) -> PlayRow {
        PlayRow {
            counter,
            weapon: "2hGreatSwordT3".to_owned(),
            client_ms: Some(1_000 + u64::from(counter) * 33),
            client_body: body,
        }
    }

    fn stand_layers() -> KnownLayers {
        let mut layers = [KnownLayer::whole(LayerRecord::EMPTY); LAYER_COUNT];
        layers[0] = KnownLayer::whole(STAND);
        layers
    }

    /// An own state change of layer 0 to wire `state`, `started`, `sequence`.
    fn body_change(state: u64, started: u16, sequence: u64) -> [Option<WireLayer>; LAYER_COUNT] {
        [
            Some((Some(state), Some(started), Some(sequence))),
            Some((Some(0), Some(0), Some(0))),
            Some((Some(0), Some(0), Some(0))),
            Some((Some(0), Some(0), Some(0))),
        ]
    }

    #[test]
    fn a_known_part_on_one_side_takes_that_value_on_both() {
        let client = [KnownLayer::sequence_only(1080); LAYER_COUNT];
        let mut server = [KnownLayer::default(); LAYER_COUNT];
        server[0] = KnownLayer::whole(STAND);
        let (record, sent) = compared_pair(&client, &server).expect("a pair");
        assert_eq!(record[0], STAND);
        assert_eq!(sent[0], STAND);
        assert_eq!(take_over::compare(&record, &sent), Verdict::Same);
        assert_eq!(
            compared_pair(&[KnownLayer::default(); LAYER_COUNT], &server),
            None
        );
    }

    #[test]
    fn a_wire_change_updates_only_the_parts_it_sends() {
        let mut layer = KnownLayer::whole(STAND);
        layer.apply((None, None, Some(3050)));
        assert_eq!(layer.sequence, Some(3049));
        assert_eq!(layer.state, Some(30));
        assert_eq!(layer.started, Some(1));
    }

    #[test]
    fn each_own_state_number_is_checked_once_against_its_record() {
        let rows: Vec<PlayRow> = (10..=13).map(|counter| row(counter, None)).collect();
        let client: HashMap<u16, KnownLayers> =
            (10..=13).map(|counter| (counter, stand_layers())).collect();
        // Number 12 sends a dodge (wire 26/12/3050) the client did not predict; 13 keeps it.
        let changes = vec![
            (10, body_change(31, 1, 1081)),
            (12, body_change(26, 12, 3050)),
        ];
        let numbers = [10, 11, 12, 12, 13];
        let bodies = HashMap::new();
        let result = check(
            &rows,
            &client,
            &ServerSide {
                numbers: &numbers,
                changes: &changes,
                bodies: &bodies,
            },
        );
        assert_eq!(result.compared, 5);
        assert_eq!(
            result.same, 3,
            "10, 11 and the echo of 12 against the copied state"
        );
        // 12 takes over; 13 takes over again: the replay holds the client's own record of 13 as
        // traced, not as the client simulates it again from 12 (a run counts once).
        assert_eq!(result.take_over_count(), 2);
        assert_eq!(
            result.episodes.values().sum::<usize>(),
            1,
            "one run: 12 and 13"
        );
        assert_eq!(result.first[0].counter, 12);
        assert_eq!(result.first[0].mismatch.part, Part::Sequence);
    }

    #[test]
    fn a_number_with_no_client_record_is_not_compared() {
        let rows = vec![row(10, None)];
        let changes = vec![(10, body_change(31, 1, 1081))];
        let bodies = HashMap::new();
        let result = check(
            &rows,
            &HashMap::new(),
            &ServerSide {
                numbers: &[10, 11],
                changes: &changes,
                bodies: &bodies,
            },
        );
        assert_eq!((result.compared, result.unknown), (0, 2));
    }

    #[test]
    fn two_centimetres_are_pulled_in_unless_the_client_stands_still_on_known_ground() {
        let rows = vec![
            row(10, Some([1.0, 1.0, 1.0])),
            row(11, Some([1.0, 1.0, 1.0])),
        ];
        let changes = Vec::new();
        let bodies = HashMap::from([
            (10, ([1.02, 1.0, 1.0], Some(true))),
            (11, ([1.02, 1.0, 1.0], None)),
        ]);
        let result = check(
            &rows,
            &HashMap::new(),
            &ServerSide {
                numbers: &[10, 11],
                changes: &changes,
                bodies: &bodies,
            },
        );
        // 10: no record before, so not still: the moving limit pulls 2 cm. 11: still, but the
        // ground is not known: the moving limit again.
        assert_eq!(result.placed, 2);
        assert_eq!(result.pull_count(), 2);
    }

    #[test]
    fn play_time_is_split_by_weapon_and_pauses_are_cut() {
        let mut rows: Vec<PlayRow> = (0..3).map(|counter| row(counter, None)).collect();
        rows[2].client_ms = Some(1_066 + 60_000);
        let minutes = weapon_minutes(&rows);
        let expected = (33.0 + 1_000.0) / MS_PER_MINUTE;
        assert!((minutes["2hGreatSwordT3"] - expected).abs() < 1e-9);
    }
}
