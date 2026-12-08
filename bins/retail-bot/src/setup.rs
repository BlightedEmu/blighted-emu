// SPDX-License-Identifier: AGPL-3.0-or-later
//! The character at the start of a window (design 2.3 and 2.4), read from the server's
//! messages with `nw-messages` readers only.
//!
//! [`StartReader`] keeps what one side's server sent of the own player up to a time: the own
//! state ([`crate::own_state`]), the level ([`ProgressionState`], type 899), the weapon
//! masteries and the other categorical progressions ([`CategoricalProgressionState`], type 911),
//! the health ([`VitalsState`]) and the level map ([`LevelInfoChangedMsg`], type 1635). The
//! retail side gives the setup ([`StartReader::setup`]: the GM lines and one "cannot yet" line
//! per item no GM line matches); both sides give the precheck ([`StartReader::differences`]).
//!
//! The GM lines are those of the sim's chat commands (`bins/sim/src/world/gm_chat.rs`):
//! `!level <level>` (one-based), `!tp <x> <y> <z>` (`f32` numbers) and `!heal` (full health).

use std::fmt::Write as _;

use nw_capture::{RawMessage, SERVER_TO_CLIENT};
use nw_messages::{
    BodyCodec, CategoricalProgressionState, InputPosition, LEVEL_INFO_CHANGED_MSG_TYPE_INDEX,
    LevelInfoChangedMsg, MasteryEntry, MemberState, ProgressionState, ReplicatedList,
    SLAYER_LAYERS, VitalsState,
};
use nw_reflect::Envelope;

use crate::judge::distance_m;
use crate::own_state::{KeptState, OwnStateReader, Unread, own_members, server_envelopes};

/// The one-based level of a zero-based level 0: retail sends the level only above 0
/// (`nw_messages::progression`, `ProgressionState::login_at_level`), so a side whose server
/// sent progression states but no level is at level 1 (Inferred).
const FIRST_LEVEL: u32 = 1;
/// Digits after the point of a place or a gap.
const METRE_DIGITS: usize = 3;
/// The start of a "cannot yet" line.
pub const CANNOT_YET: &str = "cannot yet: ";

/// The setup items that no GM line matches, whatever the ledger holds (design 2.3).
const NO_GM_COMMAND: [&str; 5] = [
    "tree picks and pool points (3681, 185): no GM command",
    "attributes (129): no GM command",
    "worn gear (3183): `!give` puts an item in the bag only, it does not wear it",
    "perks and gear score of the items: no GM command",
    "stamina, mana, stance and slayer layers: no GM command; the precheck compares the layers",
];
/// The faction: the state (3152) has no `nw-messages` reader (`faction_state.rs` writes it
/// only), so the retail faction cannot be read for `!faction`.
const FACTION_CANNOT_YET: &str = "faction (3152): no nw-messages reader of the state";

/// The level map of a 1635.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LevelMap {
    /// The map name.
    pub name: String,
    /// `reserved`: 0 in the open world, the instance phase id in the tutorial.
    pub reserved: u64,
    /// The level's client context.
    pub client_context: u8,
}

/// The three lists of the categorical progression, as the last states left them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Masteries {
    seen: bool,
    ids: Vec<u32>,
    ranks: Vec<u16>,
    points: Vec<u64>,
}

impl Masteries {
    fn add(&mut self, state: &CategoricalProgressionState) -> Result<(), String> {
        self.seen = true;
        apply(&mut self.ids, state.progression_ids.as_ref())?;
        apply(&mut self.ranks, state.ranks.as_ref())?;
        apply(&mut self.points, state.points.as_ref())
    }

    /// The entries, when the three lists have one length.
    fn entries(&self) -> Option<Vec<MasteryEntry>> {
        (self.ids.len() == self.ranks.len() && self.ids.len() == self.points.len()).then(|| {
            self.ids
                .iter()
                .zip(&self.ranks)
                .zip(&self.points)
                .map(|((id, rank), points)| MasteryEntry {
                    progression_id: *id,
                    rank: *rank,
                    points: *points,
                })
                .collect()
        })
    }
}

/// `list` after `sent`: a full list replaces it, a change sets an element or appends one at the
/// old length (`nw_messages::list_delta`).
fn apply<T: Copy>(list: &mut Vec<T>, sent: Option<&ReplicatedList<T>>) -> Result<(), String> {
    match sent {
        None => {}
        Some(ReplicatedList::Full(full)) => list.clone_from(&full.elements),
        Some(ReplicatedList::Changes(changes)) => {
            for change in changes {
                let index = usize::try_from(change.index).unwrap_or(usize::MAX);
                match index.cmp(&list.len()) {
                    std::cmp::Ordering::Less => list[index] = change.value,
                    std::cmp::Ordering::Equal => list.push(change.value),
                    std::cmp::Ordering::Greater => {
                        return Err(format!(
                            "a list change at {index} after {} elements",
                            list.len()
                        ));
                    }
                }
            }
        }
    }
    Ok(())
}

/// What one side's server sent of the own player so far.
#[derive(Debug, Default)]
pub struct StartReader {
    own: OwnStateReader,
    progression_seen: bool,
    level: Option<u32>,
    health: Option<f32>,
    health_max: Option<f32>,
    masteries: Masteries,
    map: Option<LevelMap>,
    unread: Vec<Unread>,
}

impl StartReader {
    /// The retail start: the server messages of `messages` (one connection, in ledger order)
    /// before `start_ms`.
    pub fn read(messages: &[RawMessage], start_ms: u64) -> Self {
        let mut reader = Self::default();
        for message in messages
            .iter()
            .filter(|message| message.direction == SERVER_TO_CLIENT && message.time_ms < start_ms)
        {
            let read = server_envelopes(&message.payload).and_then(|envelopes| {
                envelopes
                    .iter()
                    .try_for_each(|envelope| reader.add(message.record, message.time_ms, envelope))
            });
            if let Err(reason) = read {
                reader.unread.push(Unread {
                    record: message.record,
                    reason,
                });
            }
        }
        reader
    }

    /// Adds one server envelope, of record `record` at `time_ms`.
    ///
    /// # Errors
    ///
    /// Returns the reason when a bundle, a 1635 or an own member does not read.
    pub fn add(&mut self, record: u32, time_ms: u64, envelope: &Envelope) -> Result<(), String> {
        if envelope.type_index() == Some(LEVEL_INFO_CHANGED_MSG_TYPE_INDEX) {
            let level =
                LevelInfoChangedMsg::decode(&envelope.body).map_err(|error| error.to_string())?;
            self.map = Some(LevelMap {
                name: String::from_utf8_lossy(level.level.map_name).into_owned(),
                reserved: level.reserved,
                client_context: level.client_context,
            });
            return Ok(());
        }
        let members = own_members(envelope)?;
        for member in &members {
            match &member.state {
                MemberState::Progression(progression) => self.add_progression(progression),
                MemberState::Vitals(vitals) => self.add_vitals(vitals),
                MemberState::CategoricalProgression(state) => self.masteries.add(state)?,
                _ => {}
            }
        }
        self.own.add_members(record, time_ms, &members)
    }

    fn add_progression(&mut self, progression: &ProgressionState) {
        self.progression_seen = true;
        self.level = progression.level.or(self.level);
    }

    fn add_vitals(&mut self, vitals: &VitalsState) {
        if let Some(slot) = &vitals.slot_0 {
            self.health = slot.health_amount.or(self.health);
            self.health_max = slot.health_max.or(self.health_max);
        }
    }

    /// What the side has after its last own state; `None` before any.
    pub fn own(&self) -> Option<&KeptState> {
        self.own.states().last().map(|state| &state.kept)
    }

    /// The number of own states read.
    pub fn own_states(&self) -> usize {
        self.own.states().len()
    }

    /// The map of the last 1635.
    pub const fn map(&self) -> Option<&LevelMap> {
        self.map.as_ref()
    }

    /// The one-based level: the last level sent, or [`FIRST_LEVEL`] when progression states
    /// came without one; `None` before any progression state.
    fn level(&self) -> Option<u32> {
        match self.level {
            Some(level) => Some(level + 1),
            None => self.progression_seen.then_some(FIRST_LEVEL),
        }
    }

    /// The setup of this start (design 2.3): the GM lines in the order to send them, then one
    /// "cannot yet" line per item that no GM line matches.
    pub fn setup(&self) -> Setup {
        let mut setup = Setup::default();
        match self.level() {
            Some(level) => setup.gm_lines.push(format!("!level {level}")),
            None => setup.cannot("level: no progression state before the start".to_owned()),
        }
        match self.own().and_then(|own| own.place) {
            Some(place) => {
                setup
                    .gm_lines
                    .push(format!("!tp {} {} {}", place.x, place.y, place.z()))
            }
            None => setup.cannot("place: no own place before the start".to_owned()),
        }
        match (self.health, self.health_max) {
            (Some(health), Some(max)) if health == max => setup.gm_lines.push("!heal".to_owned()),
            (Some(health), Some(max)) => setup.cannot(format!(
                "health {health} of {max}: `!heal` sets full health only"
            )),
            _ => setup.cannot("health: no vitals before the start".to_owned()),
        }
        match (self.masteries.seen, self.masteries.entries()) {
            (false, _) => setup.cannot(
                "weapon masteries: no categorical progression state before the start".to_owned(),
            ),
            (true, None) => setup.cannot(
                "weapon masteries: the id, rank and points lists differ in length".to_owned(),
            ),
            (true, Some(entries)) => {
                for entry in entries {
                    setup.cannot(format!(
                        "progression {:#010x} rank {} points {}: `!mastery` takes the text id, \
                         the ledger has its CRC-32 only",
                        entry.progression_id,
                        u32::from(entry.rank) + 1,
                        entry.points
                    ));
                }
            }
        }
        for item in NO_GM_COMMAND {
            setup.cannot(item.to_owned());
        }
        setup.cannot(FACTION_CANNOT_YET.to_owned());
        setup.cannot(match &self.map {
            Some(map) => format!(
                "level or instance: retail is on {} (reserved {}); no GM command changes it, \
                 the precheck compares it",
                map.name, map.reserved
            ),
            None => "level or instance: no 1635 before the start".to_owned(),
        });
        for unread in &self.unread {
            setup.cannot(format!(
                "server record {} does not read ({}): a setup value in it is missing",
                unread.record, unread.reason
            ));
        }
        setup
    }

    /// The start fields of `ours` that differ from this side's (design 2.4): the own state's
    /// layer states and sequences (their start times count on each side's own clock), its place,
    /// its movement flags, and the level map.
    pub fn differences(&self, ours: &Self) -> Vec<String> {
        let mut out = Vec::new();
        match (self.own(), ours.own()) {
            (Some(retail), Some(our)) => own_differences(retail, our, &mut out),
            (retail, our) => out.push(format!(
                "own state: retail {}, ours {}",
                presence(retail.is_some()),
                presence(our.is_some())
            )),
        }
        let name = |map: Option<&LevelMap>| map.map(|map| map.name.clone());
        if name(self.map()) != name(ours.map()) {
            out.push(format!(
                "level map: retail {:?}, ours {:?}",
                name(self.map()),
                name(ours.map())
            ));
        }
        out
    }
}

fn presence(present: bool) -> &'static str {
    if present { "has one" } else { "has none" }
}

fn own_differences(retail: &KeptState, ours: &KeptState, out: &mut Vec<String>) {
    for layer in 0..SLAYER_LAYERS {
        let (left, right) = (retail.layers[layer], ours.layers[layer]);
        if left.state != right.state {
            out.push(format!(
                "L{layer} state: retail {:?}, ours {:?}",
                left.state, right.state
            ));
        }
        if left.sequence != right.sequence {
            out.push(format!(
                "L{layer} sequence: retail {:?}, ours {:?}",
                left.sequence, right.sequence
            ));
        }
    }
    if retail.place != ours.place {
        let gap = retail
            .place
            .zip(ours.place)
            .map(|(left, right)| format!("{:.METRE_DIGITS$}", distance_m(left, right)));
        out.push(format!(
            "place: retail {}, ours {}, gap {} m",
            place_text(retail.place),
            place_text(ours.place),
            gap.as_deref().unwrap_or("-")
        ));
    }
    if retail.data_bits != ours.data_bits {
        out.push(format!(
            "data bits: retail {:?}, ours {:?}",
            retail.data_bits, ours.data_bits
        ));
    }
}

fn place_text(place: Option<InputPosition>) -> String {
    place.map_or_else(
        || "-".to_owned(),
        |at| format!("{},{},{}", at.x, at.y, at.z()),
    )
}

/// The setup of a window: the GM lines and what they cannot match.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Setup {
    /// The GM lines, in the order to send them.
    pub gm_lines: Vec<String>,
    /// One line per item that no GM line matches.
    pub cannot_yet: Vec<String>,
}

impl Setup {
    fn cannot(&mut self, item: String) {
        self.cannot_yet.push(item);
    }

    /// The GM lines, then one `cannot yet: <item>` line per item.
    pub fn render(&self) -> String {
        let mut out = String::new();
        for line in &self.gm_lines {
            // Writes to a `String` do not fail.
            let _ = writeln!(out, "{line}");
        }
        for item in &self.cannot_yet {
            let _ = writeln!(out, "{CANNOT_YET}{item}");
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use nw_capture::test_support::envelope;
    use nw_capture::{connection_messages, connections};
    use nw_messages::{
        AlcState, BundleMember, FullList, ListChange, MasteryChange, MasteryFields,
        REPLICATED_STATE_BUNDLE_TYPE_INDEX,
    };

    use super::*;
    use crate::test_data::{OWN_ALC_KEY, OwnAlc, TestLedger, own_bundle_body};

    /// Member keys of the test bundles (any key reads; the class names the state).
    const PROGRESSION_KEY: u64 = 70;
    const VITALS_KEY: u64 = 3;
    const CATEGORICAL_KEY: u64 = 65;
    const LEVEL: u32 = 4;
    const EXPERIENCE: u32 = 100;
    const HEALTH_MAX: u32 = 500;
    const MASTERY: MasteryEntry = MasteryEntry {
        progression_id: 0x1234_5678,
        rank: 2,
        points: 30,
    };
    const VERSION: u64 = 1;
    const RAISED_RANK: u16 = 3;

    fn bundle(members: Vec<BundleMember>) -> Vec<u8> {
        envelope(REPLICATED_STATE_BUNDLE_TYPE_INDEX, own_bundle_body(members))
    }

    fn place() -> InputPosition {
        InputPosition::from_metres(10.5, 20.25, 30.0).expect("finite")
    }

    fn start_of(ledger: &TestLedger, start_ms: u64) -> StartReader {
        let bytes = ledger.bytes();
        let span = connections(&bytes).expect("connections")[0];
        let messages = connection_messages(&bytes, span.id)
            .expect("messages")
            .messages;
        StartReader::read(&messages, start_ms)
    }

    #[test]
    fn a_full_start_gives_level_place_and_heal_lines() {
        let mut ledger = TestLedger::default();
        ledger
            .server(&[envelope(
                LEVEL_INFO_CHANGED_MSG_TYPE_INDEX,
                LevelInfoChangedMsg::open_world(1, 1, 0)
                    .encode()
                    .expect("1635"),
            )])
            .server(&[bundle(vec![
                BundleMember {
                    component: PROGRESSION_KEY,
                    state: MemberState::Progression(ProgressionState::login_at_level(
                        LEVEL, EXPERIENCE,
                    )),
                },
                BundleMember {
                    component: VITALS_KEY,
                    state: MemberState::Vitals(VitalsState::player(HEALTH_MAX, HEALTH_MAX)),
                },
                BundleMember {
                    component: CATEGORICAL_KEY,
                    state: MemberState::CategoricalProgression(CategoricalProgressionState::full(
                        VERSION,
                        &[MASTERY],
                    )),
                },
                BundleMember {
                    component: OWN_ALC_KEY,
                    state: MemberState::Alc(AlcState::at_position(place())),
                },
            ])]);
        let setup = start_of(&ledger, u64::MAX).setup();
        let at = place();
        assert_eq!(
            setup.gm_lines,
            [
                format!("!level {}", LEVEL + 1),
                format!("!tp {} {} {}", at.x, at.y, at.z()),
                "!heal".to_owned()
            ]
        );
        assert!(
            setup
                .cannot_yet
                .iter()
                .any(|item| item.starts_with("progression 0x12345678 rank 3 points 30")),
            "{setup:?}"
        );
        assert!(
            setup
                .cannot_yet
                .iter()
                .any(|item| item == FACTION_CANNOT_YET)
        );
        let text = setup.render();
        assert!(text.starts_with("!level 5\n"));
        assert!(
            text.lines()
                .skip(3)
                .all(|line| line.starts_with(CANNOT_YET))
        );
    }

    #[test]
    fn a_start_before_any_state_matches_nothing() {
        let mut ledger = TestLedger::default();
        ledger.server(&[OwnAlc::default().bundle_envelope()]);
        let setup = start_of(&ledger, 0).setup();
        assert!(setup.gm_lines.is_empty());
        for item in ["level:", "place:", "health:", "weapon masteries:"] {
            assert!(
                setup.cannot_yet.iter().any(|line| line.starts_with(item)),
                "{item}"
            );
        }
    }

    #[test]
    fn a_progression_without_a_level_is_level_one_and_health_not_full_is_named() {
        let mut ledger = TestLedger::default();
        ledger.server(&[bundle(vec![
            BundleMember {
                component: PROGRESSION_KEY,
                state: MemberState::Progression(ProgressionState::login(EXPERIENCE)),
            },
            BundleMember {
                component: VITALS_KEY,
                state: MemberState::Vitals(VitalsState::player(HEALTH_MAX - 1, HEALTH_MAX)),
            },
        ])]);
        let setup = start_of(&ledger, u64::MAX).setup();
        assert_eq!(setup.gm_lines, [format!("!level {FIRST_LEVEL}")]);
        assert!(
            setup
                .cannot_yet
                .iter()
                .any(|line| line.starts_with("health 499 of 500"))
        );
    }

    #[test]
    fn a_mastery_change_sets_and_appends_entries() {
        let mut masteries = Masteries::default();
        masteries
            .add(&CategoricalProgressionState::full(VERSION, &[MASTERY]))
            .expect("full");
        let raised = MasteryEntry {
            rank: RAISED_RANK,
            ..MASTERY
        };
        masteries
            .add(&CategoricalProgressionState::changes(
                VERSION,
                &[
                    MasteryChange {
                        index: 0,
                        entry: raised,
                        fields: MasteryFields::RANK_AND_POINTS,
                    },
                    MasteryChange {
                        index: 1,
                        entry: MASTERY,
                        fields: MasteryFields::ALL,
                    },
                ],
            ))
            .expect("changes");
        assert_eq!(masteries.entries(), Some(vec![raised, MASTERY]));
        let mut list = vec![1_u32];
        let gap = ReplicatedList::Changes(vec![ListChange {
            index: 2,
            version: VERSION,
            value: 3,
        }]);
        assert!(apply(&mut list, Some(&gap)).is_err());
        let full = ReplicatedList::Full(FullList {
            version: Some(VERSION),
            elements: vec![7, 8],
        });
        apply(&mut list, Some(&full)).expect("full");
        assert_eq!(list, [7, 8]);
    }

    #[test]
    fn the_precheck_names_each_field_that_differs() {
        let mut retail = TestLedger::default();
        retail.server(&[OwnAlc {
            body_state: Some(2),
            data_bits: Some(1),
            ..OwnAlc::default()
        }
        .bundle_envelope()]);
        let retail = start_of(&retail, u64::MAX);
        assert!(retail.differences(&retail).is_empty(), "the same start");
        let mut ours = TestLedger::default();
        ours.server(&[OwnAlc {
            body_state: Some(3),
            data_bits: Some(1),
            ..OwnAlc::default()
        }
        .bundle_envelope()]);
        let ours = start_of(&ours, u64::MAX);
        assert_eq!(
            retail.differences(&ours),
            ["L0 state: retail Some(2), ours Some(3)"]
        );
        assert_eq!(
            retail.differences(&StartReader::default()),
            ["own state: retail has one, ours has none"]
        );
    }

    #[cfg(feature = "local-data")]
    #[test]
    fn the_newchar_ledger_gives_a_setup() {
        let Some(ledger) =
            crate::retail_ledgers::read_retail_ledger(crate::retail_ledgers::NEWCHAR_LEDGER)
        else {
            return;
        };
        let span = connections(&ledger).expect("connections")[0];
        let read = connection_messages(&ledger, span.id).expect("messages");
        let states = crate::own_state::own_states(&read.messages).states;
        let found = crate::window::candidates(span.id, &read.messages, &states);
        let Some(window) = found
            .iter()
            .find(|candidate| candidate.check.is_ok())
            .map(|candidate| candidate.window)
        else {
            panic!("no clean window");
        };
        let setup = StartReader::read(&read.messages, window.from_ms).setup();
        println!("{}", setup.render());
        assert!(
            setup.gm_lines.iter().any(|line| line.starts_with("!tp ")),
            "the place is read"
        );
        assert!(
            setup
                .gm_lines
                .iter()
                .any(|line| line.starts_with("!level ")),
            "the level is read"
        );
    }
}
