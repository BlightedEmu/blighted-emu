// SPDX-License-Identifier: AGPL-3.0-or-later
//! The bot's own state check: for each input record it sends, the bot keeps its body place and,
//! for a record of a retail client's play ([`crate::retail_play`]), what that client played
//! after it (its own four slayer layers); it checks each own state of the server against the
//! record of the counter the state names, by the client's own rule ([`nw_sim_core::take_over`]).
//! A take-over (the client throws its own play away and plays the server's, the rubber banding)
//! or a body pull-in fails the bot's report.
//!
//! The bot never decides its layers with the server's rules: the script runner of `nw-sim-core`
//! is the server's own code, and a bot that runs it agrees with the server by its make
//! (2026-12-08: the bot runs of that night proved nothing about the retail client). A record
//! the bot made itself (a walk, a quest step) holds no layers of a retail client: its own state
//! is checked for the body place only, and the report counts it apart.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::fmt::Write as _;
use std::sync::Arc;

use nw_content::Tables;
use nw_content::layout::ContentLayout;
use nw_content::player_slayer::{PlayerSlayer, PlayerSlayerError};
use nw_content::starter::StarterKits;
use nw_messages::abilities::PersistentAbilities;
use nw_messages::paperdoll::{PaperdollState, SlotBits, slot};
use nw_messages::wire::Reader;
use nw_messages::{
    AlcState, ClientInputMsg, ItemRecord, MemberState, ReplicatedList, SlotUpdate, WorldPosition,
};
use nw_sim_core::Position;
use nw_sim_core::take_over::{
    self, BodyRest, CorrectionLimits, LAYER_COUNT, LayerRecord, Layers, PullIn, Verdict, WireChange,
};
use thiserror::Error;

use crate::retail_play::with_server;
use crate::view::apply_list;

/// The own state child of the low byte of the state number, `idRel` (Observed: the slayer note
/// of the research repository; `alc.rs` `ID_REL_CHILD`).
const NUMBER_LOW_CHILD: usize = 0;
/// The own state child of the high byte of the state number, `idAbs`, sent on its change
/// (Observed: `alc.rs` `ID_ABS_CHILD`, `KnownStamp`).
const NUMBER_HIGH_CHILD: usize = 25;
/// The own state child of the teleport number: the client puts its player at the server's
/// place, with no compare, when it changes (Observed: `alc.rs` `TELEPORT_CHILD`,
/// `FUN_14486fbb0`).
const TELEPORT_CHILD: usize = 31;
/// The state, started and sequence children of each layer, in layer order (Observed: `alc.rs`
/// children 13 to 24; the state and the sequence prefix-coded, the started counter a big-endian
/// `u16`).
const LAYER_CHILDREN: [[usize; 3]; LAYER_COUNT] =
    [[13, 14, 15], [16, 17, 18], [19, 20, 21], [22, 23, 24]];
/// Bits in one byte of a slot map.
const BITS_PER_BYTE: u32 = 8;
/// The records kept for the check: some seconds of input at the client's frame rate, more than
/// the own states ever lag (Observed: an input holds at most 5 records back to the newest one
/// answered, `client_input.rs` module text).
const KEPT_RECORDS: usize = 512;
/// The mismatches listed with both sides.
const LISTED_MISMATCHES: usize = 20;
/// The main-hand option slots, in option order.
const MAIN_HAND_OPTIONS: [u32; 3] = [
    slot::MAIN_HAND_OPTION_1,
    slot::MAIN_HAND_OPTION_2,
    slot::MAIN_HAND_OPTION_3,
];

/// A table the check needs did not load.
#[derive(Debug, Error)]
pub enum OwnStateCheckError {
    /// The player slayer table.
    #[error("player slayer table: {0}")]
    Slayer(#[from] PlayerSlayerError),
}

/// The tables of the check, loaded once for every bot of a run.
pub struct OwnStateContent {
    slayer: PlayerSlayer,
    kits: StarterKits,
}

impl OwnStateContent {
    /// The tables of `layout`, with the item rows of `tables`.
    ///
    /// # Errors
    ///
    /// Returns [`OwnStateCheckError`] when a table does not load.
    pub fn load(layout: &ContentLayout, tables: &Tables) -> Result<Self, OwnStateCheckError> {
        Ok(Self {
            slayer: PlayerSlayer::load(layout)?,
            kits: StarterKits::from_tables(tables),
        })
    }

    /// The item catalog.
    pub const fn kits(&self) -> &StarterKits {
        &self.kits
    }

    /// The name of the fragment of slayer sequence `sequence` (counted from 0); `None` for no
    /// sequence or one the player's slayer table does not know.
    fn fragment_of(&self, sequence: i32) -> Option<&str> {
        u32::try_from(sequence)
            .ok()
            .and_then(|sequence| self.slayer.fragment_name(sequence))
    }
}

/// One own update of the bot's player from a bundle: its ALC state, paper doll state and mapped
/// abilities, when the group carries them, and its place after the slots were resolved.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct OwnUpdate {
    /// The ALC state.
    pub alc: Option<AlcState>,
    /// The paper doll state.
    pub paperdoll: Option<Box<PaperdollState>>,
    /// The mapped abilities of every weapon tree (`persistentAbilityData`).
    pub abilities: Option<PersistentAbilities>,
    /// The place.
    pub position: Option<WorldPosition>,
}

impl OwnUpdate {
    /// The own update of `update` (a group of the bot's own player).
    pub fn of(update: &SlotUpdate) -> Self {
        let mut own = Self {
            position: update.position,
            ..Self::default()
        };
        for member in &update.members {
            match &member.state {
                MemberState::Alc(alc) => own.alc = Some(alc.clone()),
                MemberState::Paperdoll(paperdoll) => own.paperdoll = Some(paperdoll.clone()),
                MemberState::Abilities(abilities) => {
                    own.abilities.clone_from(&abilities.persistent);
                }
                _ => {}
            }
        }
        own
    }
}

/// What one own state says: its number, its teleport number, and each layer's change.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct OwnState {
    number_low: Option<u8>,
    number_high: Option<u8>,
    teleport: Option<u8>,
    changes: [Option<WireChange>; LAYER_COUNT],
}

impl OwnState {
    /// Reads the slot-0 children of `alc`; `None` when the body does not walk.
    fn read(alc: &AlcState) -> Option<Self> {
        let children = alc.slot0_children().ok()?;
        let child = |number: usize| {
            children
                .iter()
                .find(|(child, _)| *child == number)
                .map(|(_, bytes)| bytes.as_slice())
        };
        let prefixed =
            |number: usize| child(number).and_then(|bytes| Reader::new(bytes).prefixed().ok());
        let counter = |number: usize| {
            child(number)
                .and_then(|bytes| bytes.try_into().ok())
                .map(u16::from_be_bytes)
        };
        let changes = LAYER_CHILDREN.map(|[state, started, sequence]| {
            let change = (prefixed(state), counter(started), prefixed(sequence));
            (change.0.is_some() || change.1.is_some() || change.2.is_some()).then_some(change)
        });
        Some(Self {
            number_low: child(NUMBER_LOW_CHILD).and_then(|bytes| bytes.first().copied()),
            number_high: child(NUMBER_HIGH_CHILD).and_then(|bytes| bytes.first().copied()),
            teleport: child(TELEPORT_CHILD).and_then(|bytes| bytes.first().copied()),
            changes,
        })
    }
}

/// The bot's worn items and hands, as its own paper doll states say them.
#[derive(Debug, Clone, Default, PartialEq)]
struct OwnGear {
    visible_slots: Vec<u32>,
    visible_items: Vec<ItemRecord>,
    hidden_slots: Vec<u32>,
    hidden_items: Vec<ItemRecord>,
    sheathed: Option<SlotBits>,
}

/// Whether `bits` holds slot `slot_id`.
fn holds(bits: SlotBits, slot_id: u32) -> bool {
    usize::try_from(slot_id / BITS_PER_BYTE)
        .ok()
        .and_then(|byte| bits.0.get(byte))
        .is_some_and(|byte| byte & (1 << (slot_id % BITS_PER_BYTE)) != 0)
}

/// Applies a replicated list change to `list` when it carries one.
fn apply_some<T: Clone + Default>(list: &mut Vec<T>, change: Option<&ReplicatedList<T>>) {
    if let Some(change) = change {
        apply_list(list, change);
    }
}

impl OwnGear {
    fn apply(&mut self, state: &PaperdollState) {
        if let Some(owner) = &state.owner {
            apply_some(&mut self.visible_items, owner.visible_items.as_ref());
            apply_some(&mut self.hidden_slots, owner.hidden_slots.as_ref());
            apply_some(&mut self.hidden_items, owner.hidden_items.as_ref());
        }
        if let Some(public) = &state.public {
            apply_some(&mut self.visible_slots, public.visible_slots.as_ref());
            self.sheathed = public.sheathed.or(self.sheathed);
        }
    }

    /// The client item index worn in slot `slot_id`.
    fn worn(&self, slot_id: u32) -> Option<u32> {
        let find = |slots: &[u32], items: &[ItemRecord]| {
            slots
                .iter()
                .position(|own| *own == slot_id)
                .and_then(|index| items.get(index))
                .map(|item| item.item_index)
                .filter(|index| *index != 0)
        };
        find(&self.visible_slots, &self.visible_items)
            .or_else(|| find(&self.hidden_slots, &self.hidden_items))
    }

    /// The main-hand option drawn: a worn one the sheathe map leaves out (Observed: `Hands`
    /// sheathes every weapon slot but the drawn one).
    fn drawn(&self) -> Option<u32> {
        let sheathed = self.sheathed?;
        MAIN_HAND_OPTIONS
            .into_iter()
            .find(|option| !holds(sheathed, *option) && self.worn(*option).is_some())
    }
}

/// What a retail client played after one record ([`crate::retail_play`]): its own layers
/// (`None` for a layer it did not play by its own rule) and the weapon in its hand.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientPlayed {
    /// Its own layers, by the counters the bot sent.
    pub layers: [Option<LayerRecord>; LAYER_COUNT],
    /// The weapon item in its hand.
    pub weapon: String,
}

/// What the bot keeps of one record it sent.
#[derive(Debug, Clone, PartialEq)]
struct OwnStep {
    /// What the retail client played after it; `None` for a record the bot made itself.
    played: Option<ClientPlayed>,
    place: Option<Position>,
    /// Its place did not change since the record before.
    still: bool,
}

/// The result of the bot's own state check.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct OwnStateReport {
    /// Why the check did not run; `None` when it ran.
    pub not_run: Option<String>,
    /// Records sent.
    pub records: usize,
    /// Records of a retail client's play among them.
    pub retail_records: usize,
    /// Records sent before the first own state (kept by no record).
    pub before_spawn: usize,
    /// Own states compared with a record (its body place).
    pub compared: usize,
    /// Of those, the own states of a record the bot made itself: their layers are not compared.
    pub own_records: usize,
    /// Of those, the own states of a retail record with no layer of the client's own rule
    /// ([`crate::retail_play`]): their layers are not compared.
    pub no_own_layer: usize,
    /// Own states that name no record the bot kept.
    pub no_record: usize,
    /// Own states that teleport (no compare: the client takes them as they are, `FUN_14486fbb0`).
    pub teleports: usize,
    /// Layers compared with no mismatch.
    pub same: usize,
    /// Absorbed by the upper-body reaction fix-up.
    pub absorbed: usize,
    /// Take-overs by weapon and layer.
    pub take_overs: BTreeMap<(String, usize), usize>,
    /// Runs of take-overs on consecutive own states.
    pub episodes: usize,
    /// Pull-ins by kind (none included).
    pub pulls: BTreeMap<PullIn, usize>,
    /// The first mismatches, as text.
    pub first: Vec<String>,
}

impl OwnStateReport {
    /// Every take-over.
    pub fn take_over_count(&self) -> usize {
        self.take_overs.values().sum()
    }

    /// Every pull-in.
    pub fn pull_count(&self) -> usize {
        self.pulls
            .iter()
            .filter(|(kind, _)| **kind != PullIn::None)
            .map(|(_, count)| count)
            .sum()
    }

    /// The check ran, compared at least one own state, the layers of the retail records when the
    /// bot sent some, and the client took over none and pulled its body in at none.
    pub fn passed(&self) -> bool {
        let retail_compared =
            self.retail_records == 0 || self.same + self.absorbed + self.take_over_count() > 0;
        self.not_run.is_none()
            && self.compared > 0
            && retail_compared
            && self.take_over_count() == 0
            && self.pull_count() == 0
    }

    /// The report as a Markdown section.
    pub fn markdown(&self) -> String {
        let mut text = String::from("## Own states against the client's check\n\n");
        if let Some(why) = &self.not_run {
            let _ = writeln!(text, "Not run: {why}. The run fails.\n");
            return text;
        }
        let _ = writeln!(
            text,
            "The bot checked each own state of the server against its record of that counter \
             (`nw_sim_core::take_over`): the body place of every record, and the layers a retail \
             client played after each record of its play that the bot sent again. Verdict: \
             **{}**.\n",
            if self.passed() { "passed" } else { "failed" }
        );
        let _ = writeln!(
            text,
            "| Count | Value |\n|---|---|\n| Records sent | {} |\n| Retail client records | {} |\n| Records before the first own state | {} |\n| Own states compared | {} |\n| Own states of the bot's own records (place only) | {} |\n| Own states of retail records with no layer of the client's own rule | {} |\n| No record of the counter | {} |\n| Teleports (not compared) | {} |\n| Same | {} |\n| Absorbed | {} |\n| Take-overs | {} |\n| Take-over runs | {} |\n| Pull-ins | {} |\n",
            self.records,
            self.retail_records,
            self.before_spawn,
            self.compared,
            self.own_records,
            self.no_own_layer,
            self.no_record,
            self.teleports,
            self.same,
            self.absorbed,
            self.take_over_count(),
            self.episodes,
            self.pull_count()
        );
        if !self.take_overs.is_empty() {
            let _ = writeln!(text, "| Weapon | Layer | Take-overs |\n|---|---|---|");
            for ((weapon, layer), count) in &self.take_overs {
                let _ = writeln!(text, "| {weapon} | L{layer} | {count} |");
            }
            text.push('\n');
        }
        let pulls: Vec<String> = self
            .pulls
            .iter()
            .map(|(kind, count)| format!("{kind:?} {count}"))
            .collect();
        let _ = writeln!(text, "Pull-in kinds: {}.\n", pulls.join(", "));
        for line in &self.first {
            let _ = writeln!(text, "- {line}");
        }
        text
    }
}

/// The text of `layers`.
fn layers_text(layers: &Layers) -> String {
    layers
        .iter()
        .enumerate()
        .map(
            |(
                layer,
                LayerRecord {
                    state,
                    started,
                    sequence,
                },
            )| { format!("L{layer} {state}/{started:#x}/{sequence}") },
        )
        .collect::<Vec<_>>()
        .join(" ")
}

/// One layer of a take-over as one side has it: the state, the counter it started in, the
/// sequence and the sequence's fragment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LayerSide {
    /// The layer record.
    pub layer: LayerRecord,
    /// The name of the sequence's fragment; `None` when the slayer table does not know it.
    pub fragment: Option<String>,
}

impl LayerSide {
    /// The side as report text: the sequence, its fragment, the state and the start counter.
    pub fn text(&self) -> String {
        format!(
            "seq {} ({}) state {} from {:#x}",
            self.layer.sequence,
            self.fragment.as_deref().unwrap_or("no fragment known"),
            self.layer.state,
            self.layer.started
        )
    }
}

/// One finding of the check at one compared own state, kept while a caller asks for them
/// ([`OwnStateCheck::keep_events`]).
#[derive(Debug, Clone, PartialEq)]
pub enum CheckEvent {
    /// The client would throw its own play of a layer away and take the server's.
    TakeOver {
        /// The record counter the own state names.
        counter: u16,
        /// The weapon in the client's hand at the record.
        weapon: String,
        /// The layer, 0 to 3.
        layer: usize,
        /// What did not match ([`take_over::Part::name`]).
        part: &'static str,
        /// The client's own layer at the counter.
        client: LayerSide,
        /// The server's state of the layer.
        server: LayerSide,
    },
    /// The client would pull its body toward the server's place ([`take_over::pull_in`]).
    PullIn {
        /// The record counter the own state names.
        counter: u16,
        /// How it pulled the body in.
        kind: PullIn,
        /// The distance from the bot's own place at the record to the server's place, m.
        distance_m: f32,
    },
}

/// Keeps `event` in `events` while a caller asks for them.
fn note(events: &mut Option<Vec<CheckEvent>>, event: CheckEvent) {
    if let Some(events) = events {
        events.push(event);
    }
}

/// The length of a place gap, m.
fn gap_m([x, y, z]: [f32; 3]) -> f32 {
    x.hypot(y).hypot(z)
}

/// The bot's own state check ([`OwnStateReport`]).
pub struct OwnStateCheck {
    content: Option<Arc<OwnStateContent>>,
    /// The layers of the server's own states so far.
    server: Layers,
    /// The high byte of the state number, as the newest state that sent it said.
    number_high: Option<u8>,
    /// The teleport number, as the newest state that sent it said.
    teleport_number: Option<u8>,
    /// The first own state came (the spawn state: the layers the client starts from).
    spawned: bool,
    /// The newest record counter sent.
    newest: Option<u16>,
    steps: HashMap<u16, OwnStep>,
    order: VecDeque<u16>,
    gear: OwnGear,
    /// The mapped abilities, as the newest own update that carried them said.
    mapping: PersistentAbilities,
    last_place: Option<Position>,
    previous_take_over: Option<u16>,
    report: OwnStateReport,
    /// The take-overs and pull-ins since the last take, while a caller asks for them.
    events: Option<Vec<CheckEvent>>,
    /// The place gap of the newest pull-in that the bot's body did not take yet
    /// ([`Self::take_pull`]).
    pull: Option<[f32; 3]>,
}

impl OwnStateCheck {
    /// A check over `content`, or one that did not run and says why.
    pub fn new(content: Result<Arc<OwnStateContent>, String>) -> Self {
        let (content, not_run) = match content {
            Ok(content) => (Some(content), None),
            Err(why) => (None, Some(why)),
        };
        Self {
            content,
            server: take_over::EMPTY_LAYERS,
            number_high: None,
            teleport_number: None,
            spawned: false,
            newest: None,
            steps: HashMap::new(),
            order: VecDeque::new(),
            gear: OwnGear::default(),
            mapping: PersistentAbilities::default(),
            last_place: None,
            previous_take_over: None,
            report: OwnStateReport {
                not_run,
                ..OwnStateReport::default()
            },
            events: None,
            pull: None,
        }
    }

    /// From now on the check keeps each take-over and pull-in for [`Self::take_events`].
    pub fn keep_events(&mut self) {
        self.events.get_or_insert_with(Vec::new);
    }

    /// The take-overs and pull-ins kept since the last take, oldest first.
    pub fn take_events(&mut self) -> Vec<CheckEvent> {
        self.events.as_mut().map(std::mem::take).unwrap_or_default()
    }

    /// The place gap (x, y, height, m) of the newest pull-in since the last take: the client pulls
    /// its body in by it (`FUN_144870090`), so the bot's body takes it too. The kept records'
    /// places move with the body, so a later state of an older record does not pull it in again
    /// (Inferred: the client's own record history after a correction is Unknown).
    pub fn take_pull(&mut self) -> Option<[f32; 3]> {
        let gap = self.pull.take()?;
        for place in self
            .steps
            .values_mut()
            .filter_map(|step| step.place.as_mut())
        {
            place.x += gap[0];
            place.y += gap[1];
            place.z += gap[2];
        }
        Some(gap)
    }

    /// Whether the bot holds its weapon drawn, by its own paper doll state; `None` before the
    /// state gave the sheathe map.
    pub fn weapon_drawn(&self) -> Option<bool> {
        self.gear.sheathed.map(|_| self.gear.drawn().is_some())
    }

    /// The client item index worn in paper doll slot `slot_id`, by the bot's own paper doll
    /// state.
    pub fn worn(&self, slot_id: u32) -> Option<u32> {
        self.gear.worn(slot_id)
    }

    /// The abilities mapped to ability key `key` (0 to 2), by the newest own update that carried
    /// the mapping.
    pub fn mapped(&self, key: usize) -> Vec<u32> {
        self.mapping.mapped_to(key).collect()
    }

    /// The bot sent `input`; its body stands at `place` after it. `played` is what a retail
    /// client played after the newest record of `input` when the bot sends that client's
    /// record again ([`crate::retail_play`]); `None` for a record the bot made itself. Each
    /// record not sent before is kept, oldest first.
    pub fn sent(
        &mut self,
        input: &ClientInputMsg,
        place: Option<Position>,
        played: Option<ClientPlayed>,
    ) {
        if self.content.is_none() {
            return;
        }
        let mut records = input.filled_records();
        records.reverse();
        let newest = records.last().map(|record| record.u16_after_mask);
        let mut played = played;
        for record in records {
            let counter = record.u16_after_mask;
            if self.newest.is_some_and(|newest| !is_newer(counter, newest)) {
                continue;
            }
            self.newest = Some(counter);
            let step_played = if Some(counter) == newest {
                played.take()
            } else {
                None
            };
            self.keep_sent(counter, place, step_played);
        }
    }

    /// Keeps record `counter`, its body at `place`, with what a retail client played after it.
    fn keep_sent(&mut self, counter: u16, place: Option<Position>, played: Option<ClientPlayed>) {
        self.report.records += 1;
        if played.is_some() {
            self.report.retail_records += 1;
        }
        let still = place.is_some() && place == self.last_place;
        self.last_place = place;
        if !self.spawned {
            self.report.before_spawn += 1;
            return;
        }
        if self
            .steps
            .insert(
                counter,
                OwnStep {
                    played,
                    place,
                    still,
                },
            )
            .is_none()
        {
            self.order.push_back(counter);
        }
        while self.order.len() > KEPT_RECORDS {
            if let Some(old) = self.order.pop_front() {
                self.steps.remove(&old);
            }
        }
    }

    /// The bot received `update` of its own player.
    pub fn received(&mut self, update: &OwnUpdate) {
        if let Some(mapping) = &update.abilities {
            self.mapping.clone_from(mapping);
        }
        if self.content.is_none() {
            return;
        }
        if let Some(paperdoll) = &update.paperdoll {
            self.gear.apply(paperdoll);
        }
        let Some(state) = update.alc.as_ref().and_then(OwnState::read) else {
            return;
        };
        for (layer, change) in self.server.iter_mut().zip(state.changes) {
            if let Some(change) = change {
                *layer = layer.with_change(change);
            }
        }
        self.number_high = state.number_high.or(self.number_high);
        let teleports = matches!(
            (state.teleport, self.teleport_number),
            (Some(now), Some(before)) if now != before
        );
        self.teleport_number = state.teleport.or(self.teleport_number);
        if !self.spawned {
            // The first own state gives the layers the client starts from (the spawn state).
            self.spawned = true;
            return;
        }
        let Some(number) = state
            .number_low
            .map(|low| u16::from_be_bytes([self.number_high.unwrap_or_default(), low]))
        else {
            return;
        };
        if teleports {
            self.report.teleports += 1;
            return;
        }
        self.check(number, update.position);
    }

    /// Checks the place gap of the record of `number` and, for a retail record, the server's
    /// layers against what the client played after it.
    fn check(&mut self, number: u16, position: Option<WorldPosition>) {
        let server = self.server;
        let Some(step) = self.steps.get(&number) else {
            self.report.no_record += 1;
            return;
        };
        self.report.compared += 1;
        if let (Some(own), Some(at)) = (step.place, position) {
            let gap = [at.x - own.x, at.y - own.y, at.z() - own.z];
            // On the ground: Unknown to the bot, the stricter limit (not grounded).
            let rest = BodyRest {
                still: step.still,
                grounded: false,
            };
            // Missed server states: Unknown, none (the stricter full distance).
            let kind = take_over::pull_in(gap, rest, 0, &CorrectionLimits::RETAIL);
            *self.report.pulls.entry(kind).or_default() += 1;
            if kind != PullIn::None {
                self.pull = Some(gap);
                note(
                    &mut self.events,
                    CheckEvent::PullIn {
                        counter: number,
                        kind,
                        distance_m: gap_m(gap),
                    },
                );
            }
        }
        let Some(played) = step.played.clone() else {
            self.report.own_records += 1;
            return;
        };
        if played.layers.iter().all(Option::is_none) {
            self.report.no_own_layer += 1;
            return;
        }
        let record = with_server(&played.layers, &server);
        let (mismatch, take_over) = match take_over::compare(&record, &server) {
            Verdict::Same => {
                self.report.same += 1;
                return;
            }
            Verdict::Absorbed(mismatch) => {
                self.report.absorbed += 1;
                (mismatch, false)
            }
            Verdict::TakeOver(mismatch) => (mismatch, true),
        };
        let weapon = played.weapon;
        if take_over {
            *self
                .report
                .take_overs
                .entry((weapon.clone(), mismatch.layer))
                .or_default() += 1;
            if self.previous_take_over != Some(number.wrapping_sub(1)) {
                self.report.episodes += 1;
            }
            self.previous_take_over = Some(number);
            let content = self.content.as_deref();
            let side = |layer: LayerRecord| LayerSide {
                layer,
                fragment: content
                    .and_then(|content| content.fragment_of(layer.sequence))
                    .map(str::to_owned),
            };
            let event = CheckEvent::TakeOver {
                counter: number,
                weapon: weapon.clone(),
                layer: mismatch.layer,
                part: mismatch.part.name(),
                client: side(mismatch.record),
                server: side(mismatch.server),
            };
            note(&mut self.events, event);
        }
        if self.report.first.len() < LISTED_MISMATCHES {
            self.report.first.push(format!(
                "{} at {number:#x} ({weapon}): L{} {}; client {}; server {}",
                if take_over { "take-over" } else { "absorbed" },
                mismatch.layer,
                mismatch.part.name(),
                layers_text(&record),
                layers_text(&server)
            ));
        }
    }

    /// The report so far.
    pub fn report(&self) -> OwnStateReport {
        self.report.clone()
    }
}

/// Whether counter `counter` comes after `newest` (the counters wrap at `u16`).
const fn is_newer(counter: u16, newest: u16) -> bool {
    let ahead = counter.wrapping_sub(newest);
    ahead != 0 && ahead < u16::MAX / 2
}

#[cfg(test)]
mod tests {
    use nw_messages::{AlcStamp, CardPlace, InputPosition};
    use nw_sim_core::take_over::NO_ID;

    use super::*;

    fn place(x: f32) -> Position {
        Position { x, y: 0.0, z: 0.0 }
    }

    #[test]
    fn a_counter_after_a_wrap_is_newer() {
        assert!(is_newer(5, 4));
        assert!(is_newer(0, u16::MAX));
        assert!(!is_newer(4, 4));
        assert!(!is_newer(3, 4));
    }

    #[test]
    fn the_spawn_state_gives_its_number_and_the_layers_of_its_slayer_children() {
        let at = InputPosition::from_metres(10.0, 20.0, 30.0).expect("finite");
        let stamp = AlcStamp {
            id: 0x0102,
            anchor_us: 0,
            offset_ms: 9,
        };
        let alc = AlcState::spawn(CardPlace { anchor: None, at }, stamp).expect("spawn");
        let state = OwnState::read(&alc).expect("walks");
        assert_eq!(state.number_low, Some(0x02));
        assert_eq!(state.number_high, Some(0x01));
        assert_eq!(
            state.teleport,
            Some(1),
            "the first own state sends teleport number 1"
        );
        let layers = state
            .changes
            .map(|change| change.map(|change| LayerRecord::EMPTY.with_change(change)));
        // The retail spawn state: the body layer and the second layer at rest
        // (`L0:state=30,started=0x1,seq=1080 L1:state=44,started=0x1,seq=-1`, Observed).
        let body = layers[0].expect("body layer");
        assert_eq!((body.state, body.sequence), (30, 1080));
        let upper = layers[1].expect("second layer");
        assert_eq!((upper.state, upper.sequence), (44, NO_ID));
    }

    #[test]
    fn a_slot_map_holds_the_bits_of_its_slots() {
        let bits = SlotBits::of([slot::MAIN_HAND_OPTION_2, slot::OFF_HAND_OPTION_1]);
        assert!(holds(bits, slot::MAIN_HAND_OPTION_2));
        assert!(holds(bits, slot::OFF_HAND_OPTION_1));
        assert!(!holds(bits, slot::MAIN_HAND_OPTION_1));
    }

    /// A check that runs, with the server's layers `layers` and its spawn state come.
    fn checked(layers: Layers) -> OwnStateCheck {
        let mut check = OwnStateCheck::new(Err("no tables in this test".to_owned()));
        check.report.not_run = None;
        check.server = layers;
        check.spawned = true;
        check
    }

    const STAND: Layers = [
        LayerRecord {
            state: 30,
            started: 1,
            sequence: 1080,
        },
        LayerRecord {
            state: 44,
            started: 1,
            sequence: NO_ID,
        },
        LayerRecord::EMPTY,
        LayerRecord::EMPTY,
    ];

    /// What a retail client played: the body layer of `STAND` with sequence `sequence`, the
    /// other layers not its own.
    fn played(sequence: i32) -> ClientPlayed {
        ClientPlayed {
            layers: [
                Some(LayerRecord {
                    sequence,
                    ..STAND[0]
                }),
                None,
                None,
                None,
            ],
            weapon: "2hGreatSwordT3".to_owned(),
        }
    }

    fn step(place_m: f32, played: Option<ClientPlayed>) -> OwnStep {
        OwnStep {
            played,
            place: Some(place(place_m)),
            still: false,
        }
    }

    #[test]
    fn a_state_that_matches_the_clients_layer_passes_and_one_that_does_not_fails_the_report() {
        let mut check = checked(STAND);
        check.steps.insert(5, step(0.0, Some(played(1080))));
        let at = WorldPosition::from_metres(0.0, 0.0, 0.0);
        check.check(5, at);
        assert!(check.report().passed(), "{:?}", check.report());
        // The client's body layer played another sequence than the server's at counter 6.
        check.steps.insert(6, step(0.0, Some(played(1100))));
        check.check(6, at);
        let report = check.report();
        assert_eq!(report.take_over_count(), 1);
        assert_eq!(report.episodes, 1);
        assert_eq!(
            report
                .take_overs
                .keys()
                .next()
                .map(|(weapon, _)| weapon.as_str()),
            Some("2hGreatSwordT3")
        );
        assert!(!report.passed());
        assert!(report.markdown().contains("take-over at 0x6"));
    }

    #[test]
    fn a_layer_the_client_did_not_play_by_its_own_rule_is_not_compared() {
        let mut check = checked(STAND);
        let mut other = STAND;
        other[1].sequence = 2350;
        check.server = other;
        check.steps.insert(5, step(0.0, Some(played(1080))));
        check.check(5, WorldPosition::from_metres(0.0, 0.0, 0.0));
        let report = check.report();
        assert_eq!((report.same, report.take_over_count()), (1, 0));
    }

    #[test]
    fn a_record_the_bot_made_itself_is_checked_for_its_place_only() {
        let mut check = checked(STAND);
        let mut other = STAND;
        other[0].sequence = 1100;
        check.server = other;
        check.steps.insert(5, step(0.0, None));
        check.check(5, WorldPosition::from_metres(0.0, 0.0, 0.0));
        let report = check.report();
        assert_eq!((report.own_records, report.take_over_count()), (1, 0));
        assert!(report.passed(), "{report:?}");
    }

    #[test]
    fn a_body_far_from_the_record_is_a_pull_in_that_fails_the_report() {
        let mut check = checked(STAND);
        check.steps.insert(5, step(0.0, None));
        check.check(5, WorldPosition::from_metres(2.0, 0.0, 0.0));
        let report = check.report();
        assert_eq!(report.pulls.get(&PullIn::Snap), Some(&1));
        assert!(!report.passed());
    }

    /// The body takes a pull-in once, and the kept records move with it: a later state of a
    /// record from before the pull-in at the server's place pulls nothing in.
    #[test]
    fn the_body_takes_a_pull_in_once_and_the_records_move_with_it() {
        let mut check = checked(STAND);
        check.steps.insert(5, step(0.0, None));
        check.steps.insert(6, step(0.0, None));
        check.check(5, WorldPosition::from_metres(0.0, 0.0, 0.6));
        let gap = check.take_pull().expect("a pull-in");
        // The wire's height is rounded to its own step.
        assert!(gap[0] == 0.0 && (gap[2] - 0.6).abs() < 0.02, "{gap:?}");
        assert_eq!(check.take_pull(), None, "taken once");
        check.check(6, WorldPosition::from_metres(0.0, 0.0, 0.6));
        assert_eq!(check.take_pull(), None, "the record moved with the body");
        assert_eq!(check.report().pull_count(), 1);
    }

    /// While a caller asks for them, the check keeps each take-over with both sides of its
    /// layer and each pull-in with its distance; a take gives them once.
    #[test]
    fn the_check_keeps_its_take_overs_and_pull_ins_for_a_caller_that_asks() {
        let mut check = checked(STAND);
        check.steps.insert(5, step(0.0, None));
        check.check(5, WorldPosition::from_metres(2.0, 0.0, 0.0));
        assert!(check.take_events().is_empty(), "kept only once asked");
        check.keep_events();
        check.steps.insert(6, step(0.0, None));
        check.check(6, WorldPosition::from_metres(2.0, 0.0, 0.0));
        check.steps.insert(7, step(2.0, Some(played(1100))));
        check.check(7, WorldPosition::from_metres(2.0, 0.0, 0.0));
        let events = check.take_events();
        assert_eq!(events.len(), 2, "{events:?}");
        let CheckEvent::PullIn {
            counter,
            kind,
            distance_m,
        } = events[0]
        else {
            panic!("a pull-in first: {events:?}");
        };
        assert_eq!((counter, kind), (6, PullIn::Snap));
        assert!((distance_m - 2.0).abs() < 1e-3, "{distance_m}");
        let CheckEvent::TakeOver {
            counter,
            layer,
            client,
            server,
            ..
        } = &events[1]
        else {
            panic!("a take-over second: {events:?}");
        };
        assert_eq!((*counter, *layer), (7, 0));
        assert_eq!((client.layer.sequence, server.layer.sequence), (1100, 1080));
        assert!(client.text().contains("seq 1100 (no fragment known)"));
        assert!(check.take_events().is_empty(), "taken once");
    }

    /// The bot's input of records 10 and 11 (newest first, as the client sends them); the newest
    /// one carries what the retail client played.
    #[test]
    fn a_sent_input_keeps_each_new_record_once_and_the_clients_play_on_its_newest() {
        use nw_messages::{ClientControls, InputDevice, InputRecord};
        const FRAME_S: f32 = 1.0 / 30.0;
        let camera = InputPosition::from_metres(0.0, 0.0, 0.0).expect("finite");
        let idle = ClientControls::new(InputDevice::Keys);
        let record = |counter| InputRecord::frame(counter, FRAME_S, [0.0; 2], camera, &idle, &idle);
        let mut check = checked(STAND);
        check.content = Some(Arc::new(
            OwnStateContent::load(
                &nw_content::layout::repo_layout(),
                &nw_content::ContentBundle::load(&nw_content::layout::repo_layout())
                    .expect("bundle")
                    .tables,
            )
            .expect("tables"),
        ));
        check.sent(
            &ClientInputMsg::history(vec![record(10)]),
            Some(place(0.0)),
            None,
        );
        check.sent(
            &ClientInputMsg::history(vec![record(11), record(10)]),
            Some(place(0.0)),
            Some(played(1080)),
        );
        assert_eq!(check.report().records, 2, "record 10 once");
        assert_eq!(check.report().retail_records, 1);
        assert_eq!(check.steps[&10].played, None);
        assert_eq!(check.steps[&11].played, Some(played(1080)));
        assert!(check.steps[&11].still, "its place did not change");
    }

    /// The drawn weapon and the worn items come from the bot's own paper doll state.
    #[test]
    fn the_hands_and_the_worn_items_come_from_the_own_paper_doll() {
        let mut check = checked(STAND);
        assert_eq!(check.weapon_drawn(), None, "no sheathe map yet");
        check.gear.visible_slots = vec![slot::MAIN_HAND_OPTION_1];
        check.gear.visible_items = vec![ItemRecord {
            item_index: 77,
            ..ItemRecord::default()
        }];
        check.gear.sheathed = Some(SlotBits::of([]));
        assert_eq!(check.weapon_drawn(), Some(true));
        assert_eq!(check.worn(slot::MAIN_HAND_OPTION_1), Some(77));
        check.gear.sheathed = Some(SlotBits::of(MAIN_HAND_OPTIONS));
        assert_eq!(check.weapon_drawn(), Some(false));
    }

    #[test]
    fn the_abilities_the_server_mapped_to_each_key_come_from_the_own_ability_state() {
        let mut check = checked(STAND);
        assert!(check.mapped(2).is_empty());
        let combo = 0x0352_4f2e;
        let mapping = PersistentAbilities {
            tables: vec![nw_messages::abilities::MappedTable {
                table: 1,
                slots: vec![nw_messages::abilities::MappedSlot {
                    ability: combo,
                    key: nw_messages::ABILITY_KEYS[2],
                }],
            }],
            pool_versions: Vec::new(),
        };
        check.received(&OwnUpdate {
            abilities: Some(mapping),
            ..OwnUpdate::default()
        });
        assert_eq!(check.mapped(2), [combo]);
        // An update without the ability state keeps the mapping.
        check.received(&OwnUpdate::default());
        assert_eq!(check.mapped(2), [combo]);
    }

    #[test]
    fn a_check_with_no_tables_does_not_run_and_fails() {
        let mut check = OwnStateCheck::new(Err("no player slayer table".to_owned()));
        check.received(&OwnUpdate::default());
        let report = check.report();
        assert!(!report.passed());
        assert!(
            report
                .markdown()
                .contains("Not run: no player slayer table")
        );
    }

    #[test]
    fn a_state_that_names_no_kept_record_is_counted_and_not_compared() {
        let mut check = checked(STAND);
        check.check(9, None);
        let report = check.report();
        assert_eq!((report.no_record, report.compared), (1, 0));
        assert!(!report.passed(), "nothing compared proves nothing");
    }

    #[test]
    fn a_retail_record_with_no_layer_of_the_clients_own_is_not_compared() {
        let mut check = checked(STAND);
        check.report.retail_records = 1;
        check.steps.insert(
            5,
            step(
                0.0,
                Some(ClientPlayed {
                    layers: [None; LAYER_COUNT],
                    weapon: String::new(),
                }),
            ),
        );
        check.check(5, WorldPosition::from_metres(0.0, 0.0, 0.0));
        let report = check.report();
        assert_eq!((report.no_own_layer, report.same), (1, 0));
        assert!(!report.passed(), "retail records sent, no layer compared");
    }
}
