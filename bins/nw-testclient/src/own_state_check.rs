// SPDX-License-Identifier: AGPL-3.0-or-later
//! The bot's own state check: the bot runs the player's action lists on its own side as the real
//! client does (the script runner on [`RunnerSide::Client`]), keeps its own record of the four
//! slayer layers and its body place for each input record it sends, and checks each own state
//! of the server against the record of the counter the state names, by the client's own rule
//! ([`nw_sim_core::take_over`]). A take-over (the client throws its own play away and plays the
//! server's, the rubber banding) or a body pull-in fails the bot's report.
//!
//! What the bot gives its runner (the client's own knowledge of its player):
//! - each record's inputs, frame time, stick and flags, as it sends them;
//! - its hands from its own paper doll state (Observed: the sheathe and active maps, `gear.rs`
//!   `Hands` of `nw-messages`): the weapon in the hand, its item classes and its stance tags;
//! - a server-started action (death, reactions, stun) when an own state's layer plays its
//!   fragment and the runner does not run it ([`RunnerSide::Client`]; Inferred: the client starts
//!   it as the state comes, before its next record);
//! - the interaction request kind of each record (`IsRequestingInteraction`), as it sends it;
//! - the tags of the item in each paper doll slot (`PaperdollSlot`) from its own paper doll
//!   state, and the tool in the gather hand while it gathers (the hand shows slot 9 drawn);
//! - the gatherable it gathers and the crafting station it uses (`InteractingGatherable`,
//!   `InteractingCraftingStation`, [`nw_sim_core::cage_sources`]): from the record that sends
//!   the request (the gatherable of the request; the station entry of the level's station of its
//!   target, or of the slice of the target's card) until the server refuses it (3743), ends it
//!   (3746) or the bot cancels it. Inferred: the client takes them as it sends the request, as
//!   the server does as it reads it.
//!
//! What it cannot give (each test it is asked is listed in the report as Unknown): the entry of
//! a station that is neither a level station nor a settlement station card it saw; the
//! cooldowns, mana, heart rune charge, status effects, passive abilities and client settings of
//! the player; absolute stamina and mana (the shares are taken as full, Inferred for a bot that
//! plays with game master help); the body turn from the camera (taken as 0); swim, mount and
//! air (taken as on foot on the ground); the capsule sizes that fit where it stands (taken as
//! all, open ground: the bot has no level collision); the spell place raycast (taken as none).
//! A heart rune's list names no weapon class, so the runner has it on for every weapon.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::fmt::Write as _;
use std::sync::Arc;

use nw_content::Tables;
use nw_content::combat::{CombatData, CombatDataError, CombatRows};
use nw_content::fragment_states::{FragmentStates, FragmentStatesError};
use nw_content::gathering::Gatherables;
use nw_content::layout::ContentLayout;
use nw_content::player_abilities::{PlayerAbilities, PlayerAbilitiesError};
use nw_content::player_attacks::{PlayerAttacks, PlayerAttacksError};
use nw_content::player_cage::{PlayerCage, PlayerCageError, STATION_SOURCE};
use nw_content::player_slayer::{PlayerSlayer, PlayerSlayerError};
use nw_content::starter::StarterKits;
use nw_content::town_props::ASSET_ID_LEN;
use nw_content::town_stations::{TownStations, TownStationsError};
use nw_formats::mannequin::{
    CageWorld, CooldownTest, EngineTest, ManaCompare, StatusTest, ValueCompare,
};
use nw_messages::abilities::PersistentAbilities;
use nw_messages::client_input::CRAFTING_STATION_KIND;
use nw_messages::paperdoll::{PaperdollState, SlotBits, slot};
use nw_messages::wire::RAW_ID_LEN;
use nw_messages::wire::Reader;
use nw_messages::{
    AlcState, ClientInputMsg, InputRecord, InteractionRequest, ItemRecord, MAX_MAPPED_SLOTS,
    MemberState, ReplicatedList, SlotUpdate, WorldPosition,
};
use nw_sim_core::Position;
use nw_sim_core::cage_body::{BodyFacts, ControllerFits};
use nw_sim_core::cage_runner::{
    CageFrame, CageRunner, RunnerSide, RunnerState, UNCHANGED_CLIENT_SETTINGS, frame_us,
};
use nw_sim_core::cage_sources::{Interacting, SlotTags, source_tags, weapon_tags};
use nw_sim_core::take_over::{
    self, BodyRest, CorrectionLimits, LAYER_COUNT, LayerRecord, Layers, OwnRecord, PullIn, Verdict,
    WireChange,
};
use nw_world::stations::CraftingStation;
use thiserror::Error;

use crate::play::ACCEPTED;
use crate::view::{InteractionAnswer, apply_list};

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
/// Hundredths of a metre in one metre (`MoveSpeed` compares hundredths of a metre a second).
const CENTI_PER_M: f32 = 100.0;
/// A share that is full.
const FULL_SHARE: f64 = 1.0;
/// The capsule sizes that fit where the bot stands: all, as on open ground (Inferred; module
/// text).
const OPEN_GROUND_FITS: ControllerFits = ControllerFits {
    default: true,
    crouch: true,
    prone: true,
    mount: true,
};
/// The name of the weapon in the hand when the bot holds none.
const NO_WEAPON: &str = "unarmed";
/// The bytes of the GDE id at the start of a level entity's raw id.
const GDE_ID_LEN: usize = size_of::<u64>();
/// The main-hand option slots, in option order.
const MAIN_HAND_OPTIONS: [u32; 3] = [
    slot::MAIN_HAND_OPTION_1,
    slot::MAIN_HAND_OPTION_2,
    slot::MAIN_HAND_OPTION_3,
];

/// A table the check needs did not load.
#[derive(Debug, Error)]
pub enum OwnStateCheckError {
    /// The player grid.
    #[error("player grid: {0}")]
    Cage(#[from] PlayerCageError),
    /// The player slayer table.
    #[error("player slayer table: {0}")]
    Slayer(#[from] PlayerSlayerError),
    /// The fragment state table.
    #[error("fragment state table: {0}")]
    States(#[from] FragmentStatesError),
    /// The player ability table.
    #[error("player ability table: {0}")]
    Abilities(#[from] PlayerAbilitiesError),
    /// The player attack table.
    #[error("player attack table: {0}")]
    Attacks(#[from] PlayerAttacksError),
    /// The combat rows.
    #[error("combat rows: {0}")]
    Combat(#[from] CombatDataError),
    /// The settlement station table.
    #[error("settlement station table: {0}")]
    TownStations(#[from] TownStationsError),
}

/// The crafting station entries (`m_craftingStationEntry`) the client reads from the slice of a
/// station it opens: the level's stations by GDE id, the settlement stations by slice asset.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct StationEntries {
    level: HashMap<u64, String>,
    town: HashMap<[u8; ASSET_ID_LEN], String>,
}

impl StationEntries {
    /// The entries of the level's stations `level` and of the settlement station slices of
    /// `town`.
    fn of(level: &[CraftingStation], town: &TownStations) -> Self {
        Self {
            level: level
                .iter()
                .map(|station| (station.id, station.components.station_type.clone()))
                .collect(),
            town: town
                .slots()
                .iter()
                .flat_map(|slot| town.slices_of(slot.upgrade))
                .map(|slice| (slice.asset, slice.station_type.clone()))
                .collect(),
        }
    }

    /// The entry of the station of raw id `target` whose card shows slice asset `asset`.
    fn entry(&self, target: &[u8; RAW_ID_LEN], asset: Option<[u8; ASSET_ID_LEN]>) -> Option<&str> {
        asset
            .and_then(|asset| self.town.get(&asset))
            .or_else(|| self.level.get(&gde_id(target)))
            .map(String::as_str)
    }
}

/// The GDE id a level entity's raw id holds: its first bytes, little-endian (Observed: the
/// sim's level station ids, `crafting.rs` `gde_ref_of`).
fn gde_id(target: &[u8; RAW_ID_LEN]) -> u64 {
    let mut id = [0; GDE_ID_LEN];
    id.copy_from_slice(&target[..GDE_ID_LEN]);
    u64::from_le_bytes(id)
}

/// What an interaction the bot runs gives its runner.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Using {
    /// A gather of the gatherable of this CRC-32 of its lowercase id.
    Gather(u32),
    /// A crafting station of this entry; `None` for one the bot cannot name.
    Station(Option<String>),
}

/// The bot's running gather or station use.
#[derive(Debug, Clone, PartialEq, Eq)]
struct OpenInteraction {
    interaction: u64,
    using: Using,
}

/// The tables of the check, loaded once for every bot of a run.
pub struct OwnStateContent {
    runner: CageRunner,
    slayer: Arc<PlayerSlayer>,
    combat: CombatData,
    kits: StarterKits,
    gatherables: Gatherables,
    stations: StationEntries,
    /// The server-started actions by the fragment they play (lowercase).
    server_started: HashMap<String, String>,
}

impl OwnStateContent {
    /// The tables of `layout`, with the item and gatherable rows of `tables` and the crafting
    /// stations `stations` of the level.
    ///
    /// # Errors
    ///
    /// Returns [`OwnStateCheckError`] when a table does not load.
    pub fn load(
        layout: &ContentLayout,
        tables: &Tables,
        stations: &[CraftingStation],
    ) -> Result<Self, OwnStateCheckError> {
        let cage = PlayerCage::load(layout)?;
        let slayer = Arc::new(PlayerSlayer::load(layout)?);
        let states = FragmentStates::load(layout)?;
        let combat = CombatData::from_tables(tables, &CombatRows::default())?
            .with_player_attacks(PlayerAttacks::load(layout)?)
            .with_player_abilities(PlayerAbilities::load(layout)?);
        Ok(Self::of(
            cage,
            slayer,
            states,
            combat,
            (
                StarterKits::from_tables(tables),
                Gatherables::from_tables(tables),
                StationEntries::of(stations, &TownStations::load(layout)?),
            ),
        ))
    }

    /// The check's tables from loaded ones.
    fn of(
        cage: PlayerCage,
        slayer: Arc<PlayerSlayer>,
        states: FragmentStates,
        combat: CombatData,
        (kits, gatherables, stations): (StarterKits, Gatherables, StationEntries),
    ) -> Self {
        let server_started = cage
            .lists
            .iter()
            .flat_map(|list| list.list.actions.iter().zip(&list.engine))
            .filter(|(_, engine)| engine.server_started)
            .flat_map(|(action, _)| {
                std::iter::once(action.fragment.as_str())
                    .chain(
                        action
                            .fragment_cases
                            .iter()
                            .map(|case| case.fragment.as_str()),
                    )
                    .filter(|fragment| !fragment.is_empty())
                    .map(|fragment| (fragment.to_lowercase(), action.name.clone()))
                    .collect::<Vec<_>>()
            })
            .collect();
        Self {
            runner: CageRunner::new(
                Arc::new(cage),
                Arc::clone(&slayer),
                Arc::new(states),
                RunnerSide::Client,
            ),
            slayer,
            combat,
            kits,
            gatherables,
            stations,
            server_started,
        }
    }

    /// What the bot's open interaction `open` gives its runner.
    fn interacting<'a>(&'a self, open: Option<&'a OpenInteraction>) -> Interacting<'a> {
        let cage = self.runner.cage();
        match open.map(|open| &open.using) {
            Some(Using::Gather(crc)) => {
                let gatherable = self.gatherables.get(*crc);
                Interacting::of(
                    cage,
                    (
                        gatherable.and_then(|gatherable| gatherable.action.as_deref()),
                        gatherable.and_then(|gatherable| gatherable.fragment.as_deref()),
                    ),
                    None,
                )
            }
            Some(Using::Station(entry)) => Interacting::of(cage, (None, None), entry.as_deref()),
            None => Interacting::default(),
        }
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

/// The bot's hands, as its own paper doll states say them.
#[derive(Debug, Clone, Default, PartialEq)]
struct OwnGear {
    visible_slots: Vec<u32>,
    visible_items: Vec<ItemRecord>,
    hidden_slots: Vec<u32>,
    hidden_items: Vec<ItemRecord>,
    sheathed: Option<SlotBits>,
    active: Option<SlotBits>,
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
            self.active = public.active.or(self.active);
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

    /// The main-hand option selected (the active map; the first when none is known).
    fn active(&self) -> u32 {
        self.active
            .and_then(|active| {
                MAIN_HAND_OPTIONS
                    .into_iter()
                    .find(|option| holds(active, *option))
            })
            .unwrap_or(slot::MAIN_HAND_OPTION_1)
    }

    /// The option in the hand: the drawn one, else the selected one.
    fn held(&self) -> u32 {
        self.drawn().unwrap_or_else(|| self.active())
    }

    /// The client item index of the tool in the gather hand: worn in slot
    /// [`slot::GATHERABLE_HAND`], which the sheathe map leaves out (Observed: the sim's
    /// `Gear::hold_tool` after retail's tool gathers and fishing).
    fn gather_hand(&self) -> Option<u32> {
        let sheathed = self.sheathed?;
        if holds(sheathed, slot::GATHERABLE_HAND) {
            return None;
        }
        self.worn(slot::GATHERABLE_HAND)
    }
}

/// The off-hand slot drawn with main-hand option `option` (Observed: `gear.rs` of the sim,
/// `off_hand_of`).
const fn off_hand_of(option: u32) -> Option<u32> {
    match option {
        slot::MAIN_HAND_OPTION_1 | slot::MAIN_HAND_OPTION_2 => Some(slot::OFF_HAND_OPTION_1),
        slot::MAIN_HAND_OPTION_3 => Some(slot::OFF_HAND_OPTION_3),
        _ => None,
    }
}

/// What the bot holds for one record: the weapon item, its item classes and tags, its hands and
/// the tags of its paper doll slots.
#[derive(Debug, Clone, Default, PartialEq)]
struct Hands {
    weapon: Option<String>,
    classes: Vec<String>,
    tags: Vec<String>,
    drawn: bool,
    active_slot: u8,
    slots: SlotTags,
}

impl Hands {
    /// The hands of `gear`; while the bot gathers (`gathering`), the tags are those of the tool
    /// in the gather hand (Inferred, as the sim's `gather_hand_tags`: retail's mining sequence
    /// `2161` is the `Gather` entry `2H_Melee,Pick,Mining`).
    fn of(gear: &OwnGear, content: &OwnStateContent, gathering: bool) -> Self {
        let item_id = |slot_id: u32| {
            let index = gear.worn(slot_id)?;
            content.kits.item_at(index).map(|item| item.item_id.clone())
        };
        let held = gear.held();
        let weapon = item_id(held);
        let classes: Vec<String> = weapon
            .iter()
            .cloned()
            .chain(off_hand_of(held).and_then(item_id))
            .flat_map(|item| content.combat.weapon_item_classes(&item).to_vec())
            .collect();
        let drawn = gear.drawn().is_some();
        let slots = SlotTags::of(&content.combat, weapon.as_deref(), item_id);
        let tool_tags = gathering
            .then(|| gear.gather_hand())
            .flatten()
            .and_then(|index| content.kits.item_at(index))
            .and_then(|tool| weapon_tags(&content.combat, &tool.item_id));
        let tags = match tool_tags {
            Some(tags) => tags,
            None if drawn => slots.active().to_vec(),
            None => Vec::new(),
        };
        Self {
            weapon,
            classes,
            tags,
            drawn,
            active_slot: u8::try_from(held.saturating_sub(slot::MAIN_HAND_OPTION_1))
                .unwrap_or_default(),
            slots,
        }
    }
}

/// The engine of the bot's runner: its body facts, its hands, what its interaction gives, and the
/// tests it cannot answer, noted.
struct BotEngine<'a> {
    body: BodyFacts,
    hands: &'a Hands,
    interacting: Interacting<'a>,
    /// It uses a crafting station whose entry it cannot name.
    station_unknown: bool,
    unknown: &'a RefCell<BTreeSet<String>>,
}

impl BotEngine<'_> {
    /// Notes that the bot cannot answer test `name`; the answer is no.
    fn unknown(&self, name: &str) -> bool {
        self.unknown.borrow_mut().insert(name.to_owned());
        false
    }
}

impl CageWorld for BotEngine<'_> {
    fn tag(&self, _tag: &str) -> bool {
        false
    }

    fn marker(&self, _marker: &str) -> bool {
        false
    }

    fn input(&self, _input: &str) -> bool {
        false
    }

    fn cooldown(&self, _test: &CooldownTest) -> bool {
        self.unknown("cooldown")
    }

    fn move_speed(&self, centi_mps: i32, compare: ValueCompare, _output: bool) -> bool {
        self.body.moves(centi_mps, compare)
    }

    fn mana_cost(&self, _cost: &str, _compare: ManaCompare) -> bool {
        self.unknown("mana cost")
    }

    fn charge_amount(&self, _compare: ManaCompare, _value: u32) -> bool {
        self.unknown("heart rune charge")
    }

    fn status_effect(&self, _test: &StatusTest) -> bool {
        self.unknown("status effect")
    }

    fn ability_active(&self, _ability: &str) -> bool {
        self.unknown("passive ability")
    }

    fn slot_holds_item(&self, _slot: &str) -> bool {
        self.unknown("slot holds item")
    }

    fn tag_in_slot(&self, tag: &str, slot: &str) -> bool {
        self.hands
            .slots
            .in_slot(slot)
            .iter()
            .any(|own| own.eq_ignore_ascii_case(tag))
    }

    fn source_tags(&self, source: &str, slot: &str) -> Vec<String> {
        if self.station_unknown && source.eq_ignore_ascii_case(STATION_SOURCE) {
            self.unknown("crafting station entry");
        }
        source_tags(
            (source, slot),
            |slot| self.hands.slots.in_slot(slot),
            &self.interacting,
        )
    }

    fn source_fragment(&self, source: &str) -> Option<String> {
        self.interacting.fragment_of(source).map(str::to_owned)
    }

    fn config_var(&self, _variable: &str) -> bool {
        self.unknown("client setting")
    }

    fn required_equipment(&self, classes: &[String]) -> bool {
        classes.iter().any(|wanted| {
            self.hands
                .classes
                .iter()
                .any(|own| own.eq_ignore_ascii_case(wanted))
        })
    }

    fn other(&self, test: &EngineTest) -> bool {
        self.body
            .answer(test)
            .unwrap_or_else(|| self.unknown(&test.name))
    }
}

/// The bot's own record of one counter.
#[derive(Debug, Clone, PartialEq)]
struct OwnStep {
    layers: Layers,
    place: Option<Position>,
    /// Its place did not change since the record before.
    still: bool,
    weapon: String,
}

/// What one record gives the runner besides its engine.
#[derive(Debug, Clone, Default, PartialEq)]
struct FrameParts {
    inputs: Vec<String>,
    /// The abilities mapped to each ability key ([`CageFrame::key_abilities`]).
    key_abilities: Vec<Vec<u32>>,
    hands: Hands,
    stick: Option<[f32; 2]>,
    record_flags: u64,
    body: BodyFacts,
}

/// The result of the bot's own state check.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct OwnStateReport {
    /// Why the check did not run; `None` when it ran.
    pub not_run: Option<String>,
    /// Records read by the bot's runner.
    pub records: usize,
    /// Records read before the first own state (kept by no record).
    pub before_spawn: usize,
    /// Own states compared with a record.
    pub compared: usize,
    /// Own states that name no record the bot kept.
    pub no_record: usize,
    /// Own states that teleport (no compare: the client takes them as they are, `FUN_14486fbb0`).
    pub teleports: usize,
    /// Compared with no mismatch.
    pub same: usize,
    /// Absorbed by the upper-body reaction fix-up.
    pub absorbed: usize,
    /// Take-overs by weapon and layer.
    pub take_overs: BTreeMap<(String, usize), usize>,
    /// Runs of take-overs on consecutive own states.
    pub episodes: usize,
    /// Pull-ins by kind (none included).
    pub pulls: BTreeMap<PullIn, usize>,
    /// Server-started actions the runner started from an own state.
    pub server_actions: BTreeMap<String, usize>,
    /// The first mismatches, as text.
    pub first: Vec<String>,
    /// The tests the bot could not answer (each answered no).
    pub unknown_tests: BTreeSet<String>,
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

    /// The check ran, compared at least one own state, and the client took over none and
    /// pulled its body in at none.
    pub fn passed(&self) -> bool {
        self.not_run.is_none()
            && self.compared > 0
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
            "The bot ran the player's action lists on its side as the client does and checked \
             each own state of the server against its record of that counter \
             (`nw_sim_core::take_over`). Verdict: **{}**.\n",
            if self.passed() { "passed" } else { "failed" }
        );
        let _ = writeln!(
            text,
            "| Count | Value |\n|---|---|\n| Records read | {} |\n| Records before the first own state | {} |\n| Own states compared | {} |\n| No record of the counter | {} |\n| Teleports (not compared) | {} |\n| Same | {} |\n| Absorbed | {} |\n| Take-overs | {} |\n| Take-over runs | {} |\n| Pull-ins | {} |\n",
            self.records,
            self.before_spawn,
            self.compared,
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
        let actions: Vec<String> = self
            .server_actions
            .iter()
            .map(|(name, count)| format!("{name} {count}"))
            .collect();
        let _ = writeln!(
            text,
            "Server-started actions taken from own states: {}.\n",
            if actions.is_empty() {
                "none".to_owned()
            } else {
                actions.join(", ")
            }
        );
        let unknown: Vec<&str> = self.unknown_tests.iter().map(String::as_str).collect();
        let _ = writeln!(
            text,
            "Tests the bot could not answer (answered no, Unknown): {}.\n",
            if unknown.is_empty() {
                "none".to_owned()
            } else {
                unknown.join(", ")
            }
        );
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

/// The bot's own state check ([`OwnStateReport`]).
pub struct OwnStateCheck {
    content: Option<Arc<OwnStateContent>>,
    runner_state: RunnerState,
    /// The layers of the server's own states so far.
    server: Layers,
    /// The high byte of the state number, as the newest state that sent it said.
    number_high: Option<u8>,
    /// The teleport number, as the newest state that sent it said.
    teleport_number: Option<u8>,
    /// The own record, from the first own state on.
    own: Option<OwnRecord>,
    /// The newest record counter read.
    newest: Option<u16>,
    steps: HashMap<u16, OwnStep>,
    order: VecDeque<u16>,
    gear: OwnGear,
    /// The mapped abilities, as the newest own update that carried them said.
    mapping: PersistentAbilities,
    last_place: Option<Position>,
    last_frame: FrameParts,
    previous_take_over: Option<u16>,
    /// The gather or station use that runs.
    open: Option<OpenInteraction>,
    /// The newest interaction id that ended: a record that still carries it or an older one
    /// opens nothing.
    last_closed: u64,
    unknown: RefCell<BTreeSet<String>>,
    report: OwnStateReport,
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
            runner_state: RunnerState::standing(),
            server: take_over::EMPTY_LAYERS,
            number_high: None,
            teleport_number: None,
            own: None,
            newest: None,
            steps: HashMap::new(),
            order: VecDeque::new(),
            gear: OwnGear::default(),
            mapping: PersistentAbilities::default(),
            last_place: None,
            last_frame: FrameParts::default(),
            previous_take_over: None,
            open: None,
            last_closed: 0,
            unknown: RefCell::new(BTreeSet::new()),
            report: OwnStateReport {
                not_run,
                ..OwnStateReport::default()
            },
        }
    }

    /// The bot sent `input`; its body stands at `place` after it, and `card_asset` names the
    /// slice asset of the card of an id it saw. Each record not read before goes through the
    /// runner, oldest first.
    pub fn sent(
        &mut self,
        input: &ClientInputMsg,
        place: Option<Position>,
        card_asset: impl Fn(&[u8; RAW_ID_LEN]) -> Option<[u8; ASSET_ID_LEN]>,
    ) {
        let Some(content) = self.content.clone() else {
            return;
        };
        let mut records = input.filled_records();
        records.reverse();
        for record in records {
            let counter = record.u16_after_mask;
            if self.newest.is_some_and(|newest| !is_newer(counter, newest)) {
                continue;
            }
            self.newest = Some(counter);
            let request = interaction_request(&record);
            self.open_from(&content, request, &card_asset);
            self.step(&content, &record, place);
        }
    }

    /// Reads one record of counter `record.u16_after_mask` into the runner and keeps the record.
    fn step(&mut self, content: &OwnStateContent, record: &InputRecord, place: Option<Position>) {
        let frame_s = record.bit_5.unwrap_or_default().max(0.0);
        let body = BodyFacts {
            interaction_request: interaction_request(record).map(|request| request.kind),
            ..body_facts(self.last_place, place, frame_s)
        };
        let gathering = matches!(
            self.open,
            Some(OpenInteraction {
                using: Using::Gather(_),
                ..
            })
        );
        let parts = FrameParts {
            inputs: content
                .combat
                .ability_inputs_on(|number| record.input_on(number)),
            key_abilities: self.key_abilities(),
            hands: Hands::of(&self.gear, content, gathering),
            stick: record.left_stick(),
            record_flags: record.bit_0.unwrap_or_default(),
            body,
        };
        let plays = {
            let engine = BotEngine {
                body: parts.body,
                hands: &parts.hands,
                interacting: content.interacting(self.open.as_ref()),
                station_unknown: station_unknown(self.open.as_ref()),
                unknown: &self.unknown,
            };
            let frame = frame_of(&parts, frame_us(frame_s), &engine);
            content.runner.step(&mut self.runner_state, &frame)
        };
        self.report.records += 1;
        let counter = record.u16_after_mask;
        let still = place.is_some() && place == self.last_place;
        self.last_place = place;
        let weapon = parts
            .hands
            .weapon
            .clone()
            .unwrap_or_else(|| NO_WEAPON.to_owned());
        self.last_frame = parts;
        let Some(own) = &mut self.own else {
            self.report.before_spawn += 1;
            return;
        };
        let layers = own.step(&plays, counter);
        self.keep(
            counter,
            OwnStep {
                layers,
                place,
                still,
                weapon,
            },
        );
    }

    /// The gather or station use that interaction request `request` starts, unless it runs or
    /// ended: a gather of the request's gatherable, or the station of its target
    /// ([`StationEntries::entry`], the card's slice asset by `card_asset`). Another kind starts
    /// none.
    fn open_from(
        &mut self,
        content: &OwnStateContent,
        request: Option<InteractionRequest>,
        card_asset: impl Fn(&[u8; RAW_ID_LEN]) -> Option<[u8; ASSET_ID_LEN]>,
    ) {
        let Some(request) = request else {
            return;
        };
        if request.interaction <= self.last_closed
            || self
                .open
                .as_ref()
                .is_some_and(|open| open.interaction == request.interaction)
        {
            return;
        }
        let using = match request.gatherable {
            Some(gatherable) => Using::Gather(gatherable),
            None if request.kind == CRAFTING_STATION_KIND => Using::Station(
                content
                    .stations
                    .entry(&request.target, card_asset(&request.target))
                    .map(str::to_owned),
            ),
            None => return,
        };
        self.open = Some(OpenInteraction {
            interaction: request.interaction,
            using,
        });
    }

    /// The server answered an interaction of the bot: a refusal (3743, another status than
    /// [`ACCEPTED`]) of the running one or its end (3746) ends it.
    pub fn answered(&mut self, answer: &InteractionAnswer) {
        match *answer {
            InteractionAnswer::Validated {
                interaction,
                status,
            } if status != ACCEPTED => self.close(interaction),
            InteractionAnswer::Validated { .. } => {}
            InteractionAnswer::Ended => {
                if let Some(open) = &self.open {
                    self.close(open.interaction);
                }
            }
        }
    }

    /// The bot cancelled its interaction `interaction` (2473): it ends.
    pub fn ended(&mut self, interaction: u64) {
        self.close(interaction);
    }

    fn close(&mut self, interaction: u64) {
        if self
            .open
            .as_ref()
            .is_some_and(|open| open.interaction == interaction)
        {
            self.open = None;
        }
        self.last_closed = self.last_closed.max(interaction);
    }

    /// The abilities mapped to each ability key, as the client's runner reads them.
    fn key_abilities(&self) -> Vec<Vec<u32>> {
        (0..MAX_MAPPED_SLOTS)
            .map(|key| self.mapping.mapped_to(key).collect())
            .collect()
    }

    fn keep(&mut self, counter: u16, step: OwnStep) {
        if self.steps.insert(counter, step).is_none() {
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
        let Some(content) = self.content.clone() else {
            return;
        };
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
        self.start_server_actions(&content, &state);
        if self.own.is_none() {
            // The first own state gives the layers the client starts from (the spawn state).
            self.own = Some(OwnRecord::new(self.server));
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

    /// Checks the server's layers against the record of `number`, then takes them into it
    /// (`FUN_142a25ba0`), and the place gap of the same record.
    fn check(&mut self, number: u16, position: Option<WorldPosition>) {
        let server = self.server;
        let Some(step) = self.steps.get_mut(&number) else {
            self.report.no_record += 1;
            return;
        };
        let verdict = take_over::compare(&step.layers, &server);
        let record = std::mem::replace(&mut step.layers, server);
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
        }
        let weapon = step.weapon.clone();
        let (mismatch, take_over) = match verdict {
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
        }
        if self.report.first.len() < LISTED_MISMATCHES {
            self.report.first.push(format!(
                "{} at {number:#x} ({weapon}): L{} {}; record {}; server {}",
                if take_over { "take-over" } else { "absorbed" },
                mismatch.layer,
                mismatch.part.name(),
                layers_text(&record),
                layers_text(&server)
            ));
        }
    }

    /// Starts each server-started action whose fragment a layer of `state` starts and that the
    /// runner does not run.
    fn start_server_actions(&mut self, content: &OwnStateContent, state: &OwnState) {
        for (layer, change) in self.server.iter().zip(state.changes) {
            if change.is_none_or(|(_, _, sequence)| sequence.is_none()) {
                continue;
            }
            let Some(name) = u32::try_from(layer.sequence)
                .ok()
                .and_then(|sequence| content.slayer.fragment_name(sequence))
                .and_then(|fragment| content.server_started.get(&fragment.to_lowercase()))
            else {
                continue;
            };
            let running = content.runner.running(&self.runner_state);
            let prefix = format!("{name}:");
            if running.iter().any(|action| action.starts_with(&prefix)) {
                continue;
            }
            let engine = BotEngine {
                body: self.last_frame.body,
                hands: &self.last_frame.hands,
                interacting: content.interacting(self.open.as_ref()),
                station_unknown: station_unknown(self.open.as_ref()),
                unknown: &self.unknown,
            };
            let frame = frame_of(&self.last_frame, 0, &engine);
            if content
                .runner
                .start_server_action(&mut self.runner_state, &frame, name)
            {
                *self.report.server_actions.entry(name.clone()).or_default() += 1;
            }
        }
    }

    /// The report so far.
    pub fn report(&self) -> OwnStateReport {
        OwnStateReport {
            unknown_tests: self.unknown.borrow().clone(),
            ..self.report.clone()
        }
    }
}

/// Whether counter `counter` comes after `newest` (the counters wrap at `u16`).
const fn is_newer(counter: u16, newest: u16) -> bool {
    let ahead = counter.wrapping_sub(newest);
    ahead != 0 && ahead < u16::MAX / 2
}

/// The runner frame of `parts` with frame time `frame_us` (microseconds) and engine `engine`.
fn frame_of<'a>(parts: &FrameParts, frame_us: u64, engine: &'a BotEngine<'a>) -> CageFrame<'a> {
    CageFrame {
        frame_us,
        inputs: parts.inputs.clone(),
        weapon_classes: parts.hands.classes.clone(),
        tags: parts.hands.tags.clone(),
        drawn: parts.hands.drawn,
        active_slot: parts.hands.active_slot,
        stick: parts.stick,
        body_turn_deg: 0.0,
        settings: UNCHANGED_CLIENT_SETTINGS,
        record_flags: parts.record_flags,
        key_abilities: parts.key_abilities.clone(),
        engine,
    }
}

/// The interaction request `record` carries: its kind (`InteractionUIActions`) is what the
/// client's runner reads (`IsRequestingInteraction`).
fn interaction_request(record: &InputRecord) -> Option<InteractionRequest> {
    record.bit_8.as_ref().and_then(|body| body.interaction())
}

/// The open interaction `open` is a station use whose entry the bot cannot name.
fn station_unknown(open: Option<&OpenInteraction>) -> bool {
    matches!(
        open,
        Some(OpenInteraction {
            using: Using::Station(None),
            ..
        })
    )
}

/// The body facts of a bot that moved from `before` to `now` in `frame_s` (Inferred: on foot on
/// the ground with full vitals; module text).
fn body_facts(before: Option<Position>, now: Option<Position>, frame_s: f32) -> BodyFacts {
    let velocity = match (before, now) {
        (Some(before), Some(now)) if frame_s > 0.0 => [
            (now.x - before.x) / frame_s,
            (now.y - before.y) / frame_s,
            (now.z - before.z) / frame_s,
        ],
        _ => [0.0; 3],
    };
    let speed = velocity[0].hypot(velocity[1]);
    BodyFacts {
        // A speed of a few metres a second.
        centi_mps: (speed * CENTI_PER_M).round() as i32,
        health_share: FULL_SHARE,
        stamina_share: FULL_SHARE,
        mana_share: FULL_SHARE,
        velocity: velocity.map(f64::from),
        controller_fits: OPEN_GROUND_FITS,
        ..BodyFacts::default()
    }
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

    #[test]
    fn the_hands_are_the_option_the_sheathe_map_leaves_out_else_the_active_one() {
        let item = |item_index| ItemRecord {
            item_index,
            ..ItemRecord::default()
        };
        let mut gear = OwnGear {
            visible_slots: vec![slot::MAIN_HAND_OPTION_1, slot::MAIN_HAND_OPTION_2],
            visible_items: vec![item(7), item(8)],
            sheathed: Some(SlotBits::of(
                std::iter::once(slot::MAIN_HAND_OPTION_1)
                    .chain(slot::MAIN_HAND_OPTION_3..=slot::OFF_HAND_OPTION_3),
            )),
            active: Some(SlotBits::of([
                slot::MAIN_HAND_OPTION_1,
                slot::OFF_HAND_OPTION_1,
            ])),
            ..OwnGear::default()
        };
        assert_eq!(gear.drawn(), Some(slot::MAIN_HAND_OPTION_2));
        assert_eq!(gear.held(), slot::MAIN_HAND_OPTION_2);
        assert_eq!(gear.worn(slot::MAIN_HAND_OPTION_2), Some(8));
        // Every weapon sheathed: the selected option is the one in the hand.
        gear.sheathed = Some(SlotBits::of(MAIN_HAND_OPTIONS));
        assert_eq!(gear.drawn(), None);
        assert_eq!(gear.held(), slot::MAIN_HAND_OPTION_1);
    }

    #[test]
    fn a_body_that_moved_has_its_speed_and_full_shares() {
        const FRAME_S: f32 = 0.5;
        let facts = body_facts(Some(place(0.0)), Some(place(2.0)), FRAME_S);
        assert_eq!(facts.centi_mps, 400);
        assert!((facts.health_share - FULL_SHARE).abs() < f64::EPSILON);
        assert_eq!(body_facts(None, Some(place(2.0)), FRAME_S).centi_mps, 0);
        assert_eq!(facts.controller_fits, OPEN_GROUND_FITS);
    }

    #[test]
    fn a_record_with_a_gather_request_names_the_gather_kind() {
        use nw_messages::Bit8;
        use nw_messages::client_input::GATHER_KIND;
        const GATHERABLE: u32 = 0x1234_5678;
        let mut record = InputRecord::default();
        assert_eq!(interaction_request(&record), None);
        record.bit_8 = Some(Bit8::gather([0; 16], 1, 2, GATHERABLE).expect("gather"));
        assert_eq!(
            interaction_request(&record).map(|request| request.kind),
            Some(GATHER_KIND)
        );
    }

    /// A check with no tables, the first own state taken: it compares the records it is given.
    fn checked(layers: Layers) -> OwnStateCheck {
        let mut check = OwnStateCheck::new(Err("no tables in this test".to_owned()));
        check.report.not_run = None;
        check.server = layers;
        check.own = Some(OwnRecord::new(layers));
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

    #[test]
    fn a_state_that_matches_the_record_passes_and_one_that_does_not_fails_the_report() {
        let mut check = checked(STAND);
        let step = |layers| OwnStep {
            layers,
            place: Some(place(0.0)),
            still: true,
            weapon: NO_WEAPON.to_owned(),
        };
        check.keep(5, step(STAND));
        let at = WorldPosition::from_metres(0.0, 0.0, 0.0);
        check.check(5, at);
        assert!(check.report().passed(), "{:?}", check.report());
        // The server's body layer plays another sequence than the record of counter 6.
        let mut other = STAND;
        other[0].sequence = 1100;
        check.keep(6, step(STAND));
        check.server = other;
        check.check(6, at);
        let report = check.report();
        assert_eq!(report.take_over_count(), 1);
        assert_eq!(report.episodes, 1);
        assert!(!report.passed());
        assert!(report.markdown().contains("take-over at 0x6"));
        // The client took the server's layers into the record.
        assert_eq!(check.steps[&6].layers, other);
    }

    #[test]
    fn a_body_far_from_the_record_is_a_pull_in_that_fails_the_report() {
        let mut check = checked(STAND);
        check.keep(
            5,
            OwnStep {
                layers: STAND,
                place: Some(place(0.0)),
                still: false,
                weapon: NO_WEAPON.to_owned(),
            },
        );
        check.check(5, WorldPosition::from_metres(2.0, 0.0, 0.0));
        let report = check.report();
        assert_eq!(report.pulls.get(&PullIn::Snap), Some(&1));
        assert!(!report.passed());
    }

    #[test]
    fn the_runner_gets_the_abilities_the_server_mapped_to_each_key() {
        let mut check = checked(STAND);
        assert_eq!(
            check.key_abilities(),
            vec![Vec::<u32>::new(); MAX_MAPPED_SLOTS]
        );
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
        assert_eq!(check.key_abilities(), vec![vec![], vec![], vec![combo]]);
        // An update without the ability state keeps the mapping.
        check.received(&OwnUpdate::default());
        assert_eq!(check.key_abilities()[2], [combo]);
    }

    #[test]
    fn a_check_with_no_tables_does_not_run_and_fails() {
        let mut check = OwnStateCheck::new(Err("no player grid".to_owned()));
        check.received(&OwnUpdate::default());
        let report = check.report();
        assert!(!report.passed());
        assert!(report.markdown().contains("Not run: no player grid"));
    }

    /// The check's tables from the repository's content, with the level's stations `stations`.
    fn repo_content(stations: &[CraftingStation]) -> Arc<OwnStateContent> {
        let layout = nw_content::layout::repo_layout();
        let tables = nw_content::ContentBundle::load(&layout)
            .expect("bundle")
            .tables;
        Arc::new(OwnStateContent::load(&layout, &tables, stations).expect("tables"))
    }

    /// The pick of the retail mining gather (`2H_Melee,Pick` stance).
    const PICK: &str = "2hPickT1";
    /// The level station of the smelter cases.
    const STATION_ID: u64 = 0x0102_0304;
    const SMELTER: &str = "Smelting3";

    /// The level's smelter.
    fn smelter() -> CraftingStation {
        CraftingStation {
            id: STATION_ID,
            components: nw_world::stations::StationSlice {
                station_type: SMELTER.to_owned(),
                ..nw_world::stations::StationSlice::default()
            },
            ..CraftingStation::default()
        }
    }

    /// The raw id of the level entity of GDE id `id`.
    fn raw_id_of(id: u64) -> [u8; RAW_ID_LEN] {
        let mut raw = [0; RAW_ID_LEN];
        raw[..GDE_ID_LEN].copy_from_slice(&id.to_le_bytes());
        raw
    }

    /// Gear that shows item `index` in `slot_id` and every weapon option sheathed.
    fn gear_with(content: &OwnStateContent, item: &str, slot_id: u32) -> OwnGear {
        let index = content.kits.item(item).expect("item").item_index;
        OwnGear {
            visible_slots: vec![slot_id],
            visible_items: vec![ItemRecord {
                item_index: index,
                ..ItemRecord::default()
            }],
            sheathed: Some(SlotBits::of(MAIN_HAND_OPTIONS)),
            ..OwnGear::default()
        }
    }

    /// The body layer's sequences the bot's runner plays for records that carry `request`, with
    /// `gear`, each record's inputs those of the activity `activity` gives for its place from the
    /// first (as the sim's gather and station sequence test sends them).
    fn sequences(
        content: &Arc<OwnStateContent>,
        gear: OwnGear,
        request: InteractionRequest,
        activity: impl Fn(u16) -> nw_messages::ClientActivity,
    ) -> Vec<i32> {
        use nw_messages::{Bit8, ClientControls, InputDevice, InputPosition};
        const FIRST: u16 = 40;
        const RECORDS: u16 = 30;
        const FRAME_S: f32 = 0.033;
        let mut check = OwnStateCheck::new(Ok(Arc::clone(content)));
        check.own = Some(OwnRecord::new(STAND));
        check.gear = gear;
        let camera = InputPosition::from_metres(0.0, 0.0, 0.0).expect("finite");
        let body = Bit8::of_interaction(request, &[]).expect("request");
        let mut before = ClientControls::new(InputDevice::Keys);
        let mut played = Vec::new();
        for counter in FIRST..FIRST + RECORDS {
            let controls =
                ClientControls::new(InputDevice::Keys).with_activity(activity(counter - FIRST));
            let mut record =
                InputRecord::frame(counter, FRAME_S, [0.0; 2], camera, &controls, &before);
            record.bit_8 = Some(body.clone());
            before = controls;
            check.open_from(content, interaction_request(&record), |_| None);
            check.step(content, &record, Some(place(0.0)));
            played.push(check.steps[&counter].layers[0].sequence);
        }
        played
    }

    /// The runner's number of the wire sequence `wire` (the own states send it one up).
    fn client_sequence(wire: u64) -> i32 {
        LayerRecord::EMPTY
            .with_change((None, None, Some(wire)))
            .sequence
    }

    /// The gather request of gatherable `id`.
    fn gather_request(id: &str) -> InteractionRequest {
        InteractionRequest {
            target: [0x5b; RAW_ID_LEN],
            target_entity: 0x5b,
            interaction: 1,
            kind: nw_messages::client_input::GATHER_KIND,
            gatherable: Some(nw_formats::objectstream::lowercase_crc32(id)),
        }
    }

    /// The first gatherable of the content that `wanted` takes.
    fn first_gatherable(
        content: &OwnStateContent,
        wanted: impl Fn(&nw_content::gathering::Gatherable) -> bool,
    ) -> String {
        content
            .gatherables
            .iter()
            .filter(|gatherable| wanted(gatherable))
            .map(|gatherable| gatherable.id.clone())
            .min()
            .expect("a gatherable")
    }

    /// The first record asks, the rest gather.
    fn gathering(place: u16) -> nw_messages::ClientActivity {
        if place == 0 {
            nw_messages::ClientActivity::Interaction
        } else {
            nw_messages::ClientActivity::Gathering
        }
    }

    #[test]
    fn a_mining_gather_with_the_pick_gives_the_mining_tag_and_plays_the_tagged_gather_row() {
        /// Retail's `Gather` entry `2H_Melee,Pick,Mining` (`player-sequences.json`).
        const MINING_SEQUENCE: u64 = 2161;
        const MINING: &str = "Mining";
        let content = repo_content(&[]);
        let vein = first_gatherable(&content, |gatherable| {
            !gatherable.by_hand
                && gatherable.action.as_deref() == Some(MINING)
                && gatherable.fragment.is_none()
                && !gatherable.loot_container
                && gatherable.game_event.is_none()
        });
        let request = gather_request(&vein);
        let open = OpenInteraction {
            interaction: request.interaction,
            using: Using::Gather(request.gatherable.expect("gatherable")),
        };
        let interacting = content.interacting(Some(&open));
        assert_eq!(
            source_tags(
                (nw_content::player_cage::GATHERABLE_SOURCE, ""),
                |_| Vec::new(),
                &interacting
            ),
            [MINING]
        );
        let gear = gear_with(&content, PICK, slot::GATHERABLE_HAND);
        let hands = Hands::of(&gear, &content, true);
        assert!(hands.tags.iter().any(|tag| tag == "Pick"), "{hands:?}");
        let mined = sequences(&content, gear, request, gathering);
        assert!(
            mined.contains(&client_sequence(MINING_SEQUENCE)),
            "{vein}: {mined:?}"
        );
    }

    #[test]
    fn a_hand_picked_gather_and_a_pondered_one_play_their_retail_rows() {
        /// Retail's hand-pick `Gather` row and `Emote_Pondering` (`player-sequences.json`).
        const HANDPICKING_SEQUENCE: u64 = 3832;
        const PONDERING_SEQUENCE: u64 = 2739;
        const NO_ACTION: &str = "None";
        const PONDERING: &str = "Emote_Pondering";
        let content = repo_content(&[]);
        let handpicked = first_gatherable(&content, |gatherable| {
            gatherable.by_hand
                && gatherable.action.as_deref() == Some(NO_ACTION)
                && gatherable.fragment.is_none()
                && !gatherable.loot_container
                && gatherable.game_event.is_none()
        });
        let picked = sequences(
            &content,
            OwnGear::default(),
            gather_request(&handpicked),
            gathering,
        );
        assert!(
            picked.contains(&client_sequence(HANDPICKING_SEQUENCE)),
            "{handpicked}: {picked:?}"
        );
        let pondered = first_gatherable(&content, |gatherable| {
            gatherable.by_hand && gatherable.fragment.as_deref() == Some(PONDERING)
        });
        let request = gather_request(&pondered);
        let open = OpenInteraction {
            interaction: request.interaction,
            using: Using::Gather(request.gatherable.expect("gatherable")),
        };
        assert_eq!(
            content
                .interacting(Some(&open))
                .fragment_of(nw_content::player_cage::GATHERABLE_SOURCE),
            Some(PONDERING)
        );
        let played = sequences(&content, OwnGear::default(), request, gathering);
        assert!(
            played.contains(&client_sequence(PONDERING_SEQUENCE)),
            "{pondered}: {played:?}"
        );
    }

    #[test]
    fn the_level_smelter_gives_the_smelting_tag_and_plays_the_retail_station_row() {
        /// Retail's smelting row (`player-sequences.json`).
        const SMELTING_SEQUENCE: u64 = 3490;
        const SMELTING_TAG: &str = "Smelting_Craft";
        /// The records at the station before its craft starts.
        const STATION_RECORDS: u16 = 5;
        let content = repo_content(&[smelter()]);
        let target = raw_id_of(STATION_ID);
        assert_eq!(content.stations.entry(&target, None), Some(SMELTER));
        let open = OpenInteraction {
            interaction: 1,
            using: Using::Station(Some(SMELTER.to_owned())),
        };
        assert_eq!(
            source_tags(
                (STATION_SOURCE, ""),
                |_| Vec::new(),
                &content.interacting(Some(&open))
            ),
            [SMELTING_TAG]
        );
        let request = InteractionRequest {
            target,
            target_entity: STATION_ID,
            interaction: 1,
            kind: CRAFTING_STATION_KIND,
            gatherable: None,
        };
        let played = sequences(&content, OwnGear::default(), request, |place| {
            if place < STATION_RECORDS {
                nw_messages::ClientActivity::Interaction
            } else {
                nw_messages::ClientActivity::Crafting
            }
        });
        assert!(
            played.contains(&client_sequence(SMELTING_SEQUENCE)),
            "{played:?}"
        );
    }

    #[test]
    fn a_weapon_in_a_paper_doll_slot_gives_its_stance_tags() {
        let content = repo_content(&[]);
        let gear = gear_with(&content, PICK, slot::MAIN_HAND_OPTION_1);
        let hands = Hands::of(&gear, &content, false);
        let wanted = weapon_tags(&content.combat, PICK).expect("stance");
        let unknown = RefCell::new(BTreeSet::new());
        let engine = BotEngine {
            body: BodyFacts::default(),
            hands: &hands,
            interacting: Interacting::default(),
            station_unknown: false,
            unknown: &unknown,
        };
        assert_eq!(
            engine.source_tags(
                nw_sim_core::cage_sources::PAPERDOLL_SOURCE,
                "MAIN_HAND_OPTION_1"
            ),
            wanted
        );
        assert!(
            engine
                .source_tags(
                    nw_sim_core::cage_sources::PAPERDOLL_SOURCE,
                    "MAIN_HAND_OPTION_2"
                )
                .is_empty()
        );
        assert!(engine.tag_in_slot(&wanted[0], "MAIN_HAND_OPTION_1"));
        assert!(unknown.borrow().is_empty());
    }

    #[test]
    fn a_gather_holds_from_its_request_until_a_refusal_an_end_or_a_cancel() {
        let content = repo_content(&[]);
        let mut check = OwnStateCheck::new(Ok(Arc::clone(&content)));
        let request = |interaction| InteractionRequest {
            interaction,
            ..gather_request(PICK)
        };
        check.open_from(&content, Some(request(1)), |_| None);
        assert!(matches!(
            check.open,
            Some(OpenInteraction { interaction: 1, .. })
        ));
        check.answered(&InteractionAnswer::Validated {
            interaction: 1,
            status: ACCEPTED,
        });
        assert!(check.open.is_some(), "accepted");
        check.answered(&InteractionAnswer::Ended);
        assert!(check.open.is_none(), "3746 ends it");
        check.open_from(&content, Some(request(1)), |_| None);
        assert!(
            check.open.is_none(),
            "a record sent before the end opens nothing"
        );
        check.open_from(&content, Some(request(2)), |_| None);
        check.answered(&InteractionAnswer::Validated {
            interaction: 2,
            status: ACCEPTED + 1,
        });
        assert!(check.open.is_none(), "refused");
        check.open_from(&content, Some(request(3)), |_| None);
        check.ended(3);
        assert!(check.open.is_none(), "cancelled");
    }

    #[test]
    fn a_station_the_bot_cannot_name_is_reported_unknown() {
        let content = repo_content(&[]);
        let mut check = OwnStateCheck::new(Ok(Arc::clone(&content)));
        let request = InteractionRequest {
            target: raw_id_of(STATION_ID),
            target_entity: STATION_ID,
            interaction: 1,
            kind: CRAFTING_STATION_KIND,
            gatherable: None,
        };
        check.open_from(&content, Some(request), |_| None);
        assert_eq!(
            check.open.as_ref().map(|open| &open.using),
            Some(&Using::Station(None))
        );
        let hands = Hands::default();
        let engine = BotEngine {
            body: BodyFacts::default(),
            hands: &hands,
            interacting: content.interacting(check.open.as_ref()),
            station_unknown: station_unknown(check.open.as_ref()),
            unknown: &check.unknown,
        };
        assert!(engine.source_tags(STATION_SOURCE, "").is_empty());
        assert!(check.unknown.borrow().contains("crafting station entry"));
    }

    #[test]
    fn a_state_that_names_no_kept_record_is_counted_and_not_compared() {
        let mut check = checked(STAND);
        check.check(9, None);
        let report = check.report();
        assert_eq!((report.no_record, report.compared), (1, 0));
        assert!(!report.passed(), "nothing compared proves nothing");
    }
}
