// SPDX-License-Identifier: AGPL-3.0-or-later
//! The moves test of `nw-testclient play --activities moves --retail-play <folder>`: the bot
//! sends a retail client's own records again ([`crate::retail_play`]), record by record with the
//! client's timing, and the own state check ([`crate::own_state_check`]) finds each take-over
//! (the client would throw its own play away and play the server's) and each body pull-in
//! (rubber band) of each window of the play. The bot decides no move and no state by a rule of
//! its own: every record is the retail client's.
//!
//! The setup gives the bot the character of the play, through game master lines and the
//! client's own calls only: `!give` and the equip call (3895) for each worn item, `!mastery` to
//! the rank of each weapon mastery's experience, then for each weapon tree with points a respec
//! (186, its azoth by `!azoth`), the points in the order the character took them (1112, 2857)
//! and the mapped abilities on their own slots (2701); `!take` of every item given at the end.
//! Each step waits for its proof: the bot's own paper doll state for the gear, the `!sheet`
//! points line and the bot's own ability state for the abilities, the respec's answer (2858).
//! Before each window the bot goes to the client's first place of the window (`!tp`), so the
//! ground is the client's.

use std::cmp::Reverse;
use std::fmt::Write as _;
use std::time::Duration;

use nw_content::Tables;
use nw_content::progression::{MasteryKind, Progression};
use nw_messages::abilities::{
    MASTERY_TREE_RESPEC_RESPONSE_TYPE_INDEX, MasteryTreeRespecResponseMsg,
};
use nw_messages::{BodyCodec, ClientFacetMsg, FacetHeader, PointsClientMsg};
use nw_sim_core::take_over::PullIn;
use sim::world::{ReplayCharacter, SHEET_LINE, SHEET_POINTS};

use crate::activity::{
    Act, Activity, ActivityKind, Proof, STEP_WAIT, Step, gm_done, step, teleport,
};
use crate::own_state_check::{CheckEvent, OwnStateContent};
use crate::play::CALL_COMPONENT;
use crate::retail_play::{ReplayWindow, RetailPlay};
use crate::systems::{READ_PAUSE, sheet_part};

/// The `!mastery` rank words count from 1 (the sim's `!mastery` takes rank minus one).
const RANK_WORD_OFFSET: u16 = 1;
/// The byte of the respec call (0 in all 17 retail calls, `points_client.rs`).
const RESPEC_FLAG: u8 = 0;
/// The byte of the equip call (0 in the capture, `facet.rs`).
const EQUIP_FLAG: u8 = 0;
/// One item.
const ONE: u32 = 1;
/// How long a window's step waits beyond the client's own time of the window: the teleport's
/// settle and the server's last own states (our test plan).
const WINDOW_MARGIN: Duration = Duration::from_secs(30);

/// An item the bot wears: its id, its client item index and its paper doll slot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WornItem {
    /// `ItemID`.
    pub item_id: String,
    /// The client item index.
    pub item_index: u32,
    /// The paper doll slot.
    pub slot: u32,
}

/// One point the bot assigns: its id, its CRC and its level.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Assign {
    /// `ProgressionPointId`.
    pub id: String,
    /// Its CRC: its id on the wire.
    pub crc: u32,
    /// The level it takes.
    pub level: u16,
}

/// One ability the bot maps: its ability key and its CRC.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MappedAbility {
    /// The ability key, 0 to 2.
    pub slot: u32,
    /// The ability's CRC: its id on the wire.
    pub crc: u32,
}

/// One weapon tree of the character: its mastery, where its table is, its respec cost, its
/// points and its mapped abilities.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeSetup {
    /// The mastery (`CategoricalProgressionId`).
    pub mastery: String,
    /// The CRC of its id: its weapon pool's id on the wire (1112).
    pub pool: u32,
    /// The position of its ability table in the client's ability state (2701, 186).
    pub table: u16,
    /// The azoth of a respec at the character's rank of it.
    pub respec_azoth: u32,
    /// The points, in the order the character took them.
    pub assigns: Vec<Assign>,
    /// The mapped abilities.
    pub abilities: Vec<MappedAbility>,
}

/// The character of a retail play as the bot sets it up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CharacterSetup {
    /// The worn items.
    pub worn: Vec<WornItem>,
    /// Each weapon mastery with experience and its rank (zero-based).
    pub ranks: Vec<(String, u16)>,
    /// Each weapon tree with points or mapped abilities.
    pub trees: Vec<TreeSetup>,
}

impl CharacterSetup {
    /// The setup of `character` by the content `tables` and the item catalog of `content`.
    ///
    /// # Errors
    ///
    /// Names the first item, point, ability or mastery that the content does not know.
    pub fn of(
        character: &ReplayCharacter,
        tables: &Tables,
        content: &OwnStateContent,
    ) -> Result<Self, String> {
        let progression = Progression::of_tables(tables);
        let worn = character
            .worn
            .iter()
            .map(|(slot_id, item_id)| {
                content
                    .kits()
                    .item(item_id)
                    .map(|item| WornItem {
                        item_id: item.item_id.clone(),
                        item_index: item.item_index,
                        slot: *slot_id,
                    })
                    .ok_or_else(|| format!("the item catalog lacks the worn item {item_id}"))
            })
            .collect::<Result<Vec<_>, _>>()?;
        // The masteries file also holds tradeskills, standings and currencies: only the weapon
        // masteries take a rank here.
        let ranks: Vec<(String, u16)> = character
            .masteries
            .iter()
            .filter_map(|(id, experience)| {
                let mastery = progression.mastery(id)?;
                (mastery.kind == MasteryKind::Weapon)
                    .then(|| (mastery.id.clone(), mastery.rank_of(*experience).0))
            })
            .collect();
        let point_of = |id: &str| {
            progression
                .points
                .points()
                .find(|point| point.id.eq_ignore_ascii_case(id))
                .ok_or_else(|| format!("the point tables lack {id}"))
        };
        let mut trees: Vec<TreeSetup> = Vec::new();
        let mut tree_of = |pool: u32| -> Result<usize, String> {
            if let Some(index) = trees.iter().position(|tree| tree.pool == pool) {
                return Ok(index);
            }
            let mastery = progression
                .mastery_by_crc(pool)
                .ok_or_else(|| format!("no weapon mastery has the pool {pool:#x}"))?;
            let table = progression
                .points
                .ability_tables()
                .iter()
                .position(|table| *table == pool)
                .and_then(|table| u16::try_from(table).ok())
                .ok_or_else(|| format!("no ability table of the client is {}", mastery.id))?;
            let rank = ranks
                .iter()
                .find(|(id, _)| *id == mastery.id)
                .map_or(0, |(_, rank)| *rank);
            trees.push(TreeSetup {
                mastery: mastery.id.clone(),
                pool,
                table,
                respec_azoth: progression.respec_cost(rank),
                assigns: Vec::new(),
                abilities: Vec::new(),
            });
            Ok(trees.len() - 1)
        };
        let mut placed = Vec::new();
        for (id, level) in character
            .weapon_points
            .iter()
            .filter(|(_, level)| *level > 0)
        {
            let point = point_of(id)?;
            placed.push((
                tree_of(point.pool)?,
                Some(Assign {
                    id: point.id.clone(),
                    crc: point.crc,
                    level: *level,
                }),
                None,
            ));
        }
        for (mastery, slot_id, ability) in &character.ability_slots {
            let point = point_of(ability)?;
            let tree = progression
                .mastery(mastery)
                .filter(|known| known.crc == point.pool)
                .ok_or_else(|| format!("{ability} is not of the tree of {mastery}"))?;
            placed.push((
                tree_of(tree.crc)?,
                None,
                Some(MappedAbility {
                    slot: u32::from(*slot_id),
                    crc: point.crc,
                }),
            ));
        }
        for (index, assign, ability) in placed {
            trees[index].assigns.extend(assign);
            trees[index].abilities.extend(ability);
        }
        Ok(Self { worn, ranks, trees })
    }
}

/// One window of the play the bot sends again ([`Act::Moves`]): its label and its records.
#[derive(Debug, Clone, PartialEq)]
pub struct ReplayRun {
    /// The window's label ([`ReplayWindow::label`]).
    pub label: String,
    /// The window.
    pub window: ReplayWindow,
}

/// What the check found in one window.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Found {
    /// Each take-over, in order.
    pub take_overs: Vec<CheckEvent>,
    /// The pull-ins.
    pub pull_ins: usize,
    /// The largest pull-in, m.
    pub largest_pull_m: f32,
    /// The pull-ins that snapped the whole gap.
    pub snaps: usize,
}

impl Found {
    /// The findings of `events`.
    pub fn of(events: Vec<CheckEvent>) -> Self {
        let mut found = Self::default();
        for event in events {
            match event {
                CheckEvent::TakeOver { .. } => found.take_overs.push(event),
                CheckEvent::PullIn {
                    kind, distance_m, ..
                } => {
                    found.pull_ins += 1;
                    found.snaps += usize::from(kind == PullIn::Snap);
                    found.largest_pull_m = found.largest_pull_m.max(distance_m);
                }
            }
        }
        found
    }

    /// The order of the report: the most take-overs, then the most pull-ins, then the largest.
    fn worst_key(&self) -> (Reverse<usize>, Reverse<usize>, Reverse<u32>) {
        (
            Reverse(self.take_overs.len()),
            Reverse(self.pull_ins),
            Reverse(self.largest_pull_m.to_bits()),
        )
    }
}

/// One row of the report: a window and what was found, or why it was not played.
#[derive(Debug, Clone, PartialEq)]
pub struct MoveRow {
    /// The window's label.
    pub label: String,
    /// What the check found, or why not played.
    pub found: Result<Found, String>,
}

/// The rows of the moves test.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MovesReport {
    /// Each row, in play order.
    pub rows: Vec<MoveRow>,
}

impl MovesReport {
    /// The report as a Markdown section: the played windows worst first, each take-over with
    /// the client's and the server's layer at its record, then the windows not played with why.
    pub fn markdown(&self) -> String {
        let mut text = String::from("\n## Retail client records against the server\n\n");
        let _ = writeln!(
            text,
            "Each row is one window of a retail client's play: the bot sent the client's own \
             records again, with the client's timing, and checked each own state of the server \
             against what the client played after that record (its own layers and its own \
             place). A take-over or a pull-in is a place where the server differs from the \
             retail client.\n"
        );
        let mut played: Vec<(&MoveRow, &Found)> = self
            .rows
            .iter()
            .filter_map(|row| row.found.as_ref().ok().map(|found| (row, found)))
            .collect();
        played.sort_by(|(a_row, a), (b_row, b)| {
            a.worst_key()
                .cmp(&b.worst_key())
                .then_with(|| a_row.label.cmp(&b_row.label))
        });
        let _ = writeln!(
            text,
            "| Window | Take-overs | Pull-ins | Snaps | Largest pull-in (m) |\n|---|---|---|---|---|"
        );
        for (row, found) in &played {
            let _ = writeln!(
                text,
                "| {} | {} | {} | {} | {:.2} |",
                row.label,
                found.take_overs.len(),
                found.pull_ins,
                found.snaps,
                found.largest_pull_m
            );
        }
        let with_take_overs: Vec<&(&MoveRow, &Found)> = played
            .iter()
            .filter(|(_, found)| !found.take_overs.is_empty())
            .collect();
        if !with_take_overs.is_empty() {
            let _ = writeln!(text, "\n### Take-overs, client against server\n");
            for (row, found) in with_take_overs {
                let _ = writeln!(text, "{}:\n", row.label);
                for event in &found.take_overs {
                    if let CheckEvent::TakeOver {
                        counter,
                        layer,
                        part,
                        client,
                        server,
                        ..
                    } = event
                    {
                        let _ = writeln!(
                            text,
                            "- record {counter:#x}, L{layer} {part}: client {}; server {}",
                            client.text(),
                            server.text()
                        );
                    }
                }
                text.push('\n');
            }
        }
        let not_played: Vec<&MoveRow> = self.rows.iter().filter(|row| row.found.is_err()).collect();
        if !not_played.is_empty() {
            let _ = writeln!(
                text,
                "\n### Windows not played\n\n| Window | Why |\n|---|---|"
            );
            for row in not_played {
                let why = row.found.as_ref().err().map_or("", String::as_str);
                let _ = writeln!(text, "| {} | {} |", row.label, why.replace('|', "\\|"));
            }
        }
        text
    }
}

/// The step that sends the records of `window` and waits until they were sent and its row
/// noted.
fn window_step(window: &ReplayWindow) -> Step {
    let label = window.label();
    step(
        format!("send the retail client's {label}"),
        vec![Act::Moves(Box::new(ReplayRun {
            label,
            window: window.clone(),
        }))],
        Proof::MovesDone,
        window.length() + WINDOW_MARGIN,
    )
}

/// The steps that give `item` and wear it in its slot, proven by the bot's own paper doll.
fn wear_steps(item: &WornItem) -> [Step; 2] {
    let (index, slot_id) = (item.item_index, item.slot);
    [
        gm_done(format!("!give {} {ONE}", item.item_id)),
        step(
            format!("wear {} in slot {slot_id}", item.item_id),
            vec![Act::Dynamic(Box::new(move |sight| {
                let (bag_slot, instance) = sight.combat.bag_slot_of(index)?;
                let call = ClientFacetMsg::EquipItem {
                    header: FacetHeader::of(CALL_COMPONENT, sight.own),
                    bag_slot,
                    equip_slot: slot_id,
                    quantity: ONE,
                    instance,
                    flag: EQUIP_FLAG,
                };
                Some(call.encode().map(|body| vec![(call.type_index(), body)]))
            }))],
            Proof::Worn(slot_id, index),
            STEP_WAIT,
        ),
    ]
}

/// The steps that set weapon tree `tree`: the respec and its azoth, the points and their apply
/// proven by the `!sheet` points line, then the mapping proven by the bot's own ability state.
fn tree_steps(tree: &TreeSetup) -> Vec<Step> {
    let (table, pool) = (tree.table, tree.pool);
    let mastery = tree.mastery.clone();
    let mut steps = vec![
        gm_done(format!("!azoth {}", tree.respec_azoth)),
        step(
            format!("reset the tree of {mastery}"),
            vec![Act::Call(Box::new(move |own| {
                let call = PointsClientMsg::MasteryTreeRespec {
                    header: FacetHeader::of(CALL_COMPONENT, own),
                    table,
                    flag: RESPEC_FLAG,
                };
                Ok((call.type_index(), call.encode()))
            }))],
            Proof::Check(
                Box::new(|sight| {
                    let answer = sight.messages.iter().find(|received| {
                        received.envelope.type_index()
                            == Some(MASTERY_TREE_RESPEC_RESPONSE_TYPE_INDEX)
                    })?;
                    Some(
                        match MasteryTreeRespecResponseMsg::decode(&answer.envelope.body) {
                            Ok(answer) if answer.done => Ok(()),
                            Ok(_) => Err("the respec was refused".to_owned()),
                            Err(error) => Err(format!("the respec answer does not read: {error}")),
                        },
                    )
                }),
                "a respec answer that says done".to_owned(),
            ),
            STEP_WAIT,
        ),
    ];
    if !tree.assigns.is_empty() {
        let mut acts: Vec<Act> = tree
            .assigns
            .iter()
            .map(|assign| {
                let (point, points) = (assign.crc, u32::from(assign.level));
                Act::Call(Box::new(move |own| {
                    let call = PointsClientMsg::AssignPoolPoints {
                        header: FacetHeader::of(CALL_COMPONENT, own),
                        pool,
                        point,
                        points,
                    };
                    Ok((call.type_index(), call.encode()))
                }))
            })
            .collect();
        acts.push(Act::Call(Box::new(|own| {
            let call = PointsClientMsg::ApplyAbilityPoints {
                header: FacetHeader::of(CALL_COMPONENT, own),
            };
            Ok((call.type_index(), call.encode()))
        })));
        acts.push(Act::Gm(format!("!{SHEET_LINE}")));
        acts.push(Act::Pause(READ_PAUSE));
        let entries: Vec<String> = tree
            .assigns
            .iter()
            .map(|assign| format!("{}:{}", assign.id, assign.level))
            .collect();
        steps.push(step(
            format!("assign the points of {mastery}"),
            acts,
            Proof::Check(
                Box::new(move |sight| {
                    let line = sheet_part(sight.lines, SHEET_POINTS)?;
                    let missing: Vec<&str> = entries
                        .iter()
                        .filter(|entry| !line.contains(entry.as_str()))
                        .map(String::as_str)
                        .collect();
                    Some(if missing.is_empty() {
                        Ok(())
                    } else {
                        Err(format!("the sheet lacks {}: {line}", missing.join(", ")))
                    })
                }),
                "the tree's points on the sheet".to_owned(),
            ),
            STEP_WAIT,
        ));
    }
    if !tree.abilities.is_empty() {
        let calls = tree
            .abilities
            .iter()
            .map(|ability| {
                let MappedAbility { slot, crc } = *ability;
                Act::Call(Box::new(move |own| {
                    let call = PointsClientMsg::ChangeMappedAbility {
                        header: FacetHeader::of(CALL_COMPONENT, own),
                        table,
                        slot,
                        ability: crc,
                    };
                    Ok((call.type_index(), call.encode()))
                }))
            })
            .collect();
        steps.push(step(
            format!("map the abilities of {mastery} to their keys"),
            calls,
            Proof::Mapped(
                tree.abilities
                    .iter()
                    .filter_map(|ability| Some((usize::try_from(ability.slot).ok()?, ability.crc)))
                    .collect(),
            ),
            STEP_WAIT,
        ));
    }
    steps
}

/// The steps of a window: the teleport to the client's first place of it, then its records.
fn window_steps(window: &ReplayWindow) -> Vec<Step> {
    let mut steps = Vec::new();
    if let Some(start) = window.start() {
        steps.push(step(
            format!("go to the retail client's place at {}", window.label()),
            vec![teleport([start.x, start.y, start.z])],
            Proof::Sent,
            STEP_WAIT,
        ));
    }
    steps.push(window_step(window));
    steps
}

/// The moves test of `play`: the character's setup by the content `tables` and the item
/// catalog of `content`, each window of the play, and every item given taken back; or why the
/// character cannot be set up.
pub fn activity(play: &RetailPlay, tables: &Tables, content: &OwnStateContent) -> Activity {
    let steps = CharacterSetup::of(&play.character, tables, content).map(|setup| {
        let mut steps: Vec<Step> = setup.worn.iter().flat_map(wear_steps).collect();
        steps.extend(setup.ranks.iter().map(|(mastery, rank)| {
            gm_done(format!("!mastery {mastery} {}", rank + RANK_WORD_OFFSET))
        }));
        steps.extend(setup.trees.iter().flat_map(tree_steps));
        steps.extend(play.windows.iter().flat_map(window_steps));
        let mut taken: Vec<&str> = setup
            .worn
            .iter()
            .map(|item| item.item_id.as_str())
            .collect();
        taken.sort_unstable();
        taken.dedup();
        steps.extend(
            taken
                .into_iter()
                .map(|item| gm_done(format!("!take {item}"))),
        );
        steps
    });
    Activity {
        kind: ActivityKind::Moves,
        steps,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use nw_content::item_rolls::ItemRolls;
    use nw_content::starter::EquipSlot;
    use nw_messages::paperdoll::slot;
    use nw_sim_core::take_over::LayerRecord;

    use super::*;
    use crate::own_state_check::LayerSide;

    /// The repo content's tables and the own state check's content of them.
    fn repo_content() -> (Tables, OwnStateContent) {
        let layout = nw_content::layout::repo_layout();
        let tables = nw_content::ContentBundle::load(&layout)
            .expect("bundle")
            .tables;
        let content = OwnStateContent::load(&layout, &tables).expect("tables");
        (tables, content)
    }

    /// A made-up character of the repo content: a main-hand item of the catalog, the first
    /// weapon mastery with an active ability at its experience for rank 2, that ability's point
    /// and its mapping on key 1, a tradeskill-like row the setup leaves out, and a point at
    /// level 0 the setup leaves out.
    fn character(tables: &Tables, content: &OwnStateContent) -> (ReplayCharacter, String, u32) {
        let progression = Progression::of_tables(tables);
        let item = ItemRolls::from_tables(tables)
            .rows()
            .find(|row| {
                content
                    .kits()
                    .item(&row.item_id)
                    .is_some_and(|item| item.slot == Some(EquipSlot::MainHand))
            })
            .expect("a main-hand item")
            .item_id
            .clone();
        let (mastery, active) = progression
            .masteries()
            .iter()
            .filter(|mastery| mastery.kind == MasteryKind::Weapon)
            .find_map(|mastery| {
                let active = progression
                    .points
                    .points()
                    .find(|point| point.pool == mastery.crc && point.active)?;
                Some((mastery, active))
            })
            .expect("a weapon mastery with an active ability");
        let passive = progression
            .points
            .points()
            .find(|point| point.pool == mastery.crc && !point.active)
            .expect("a passive point");
        const RANK: u16 = 2;
        let character = ReplayCharacter {
            masteries: BTreeMap::from([
                (mastery.id.clone(), mastery.experience_for_rank(RANK)),
                ("NotAMastery".to_owned(), 5),
            ]),
            weapon_points: vec![(active.id.clone(), 1), (passive.id.clone(), 0)],
            ability_slots: vec![(mastery.id.clone(), 1, active.id.clone())],
            worn: vec![(slot::MAIN_HAND_OPTION_1, item.clone())],
        };
        (character, mastery.id.clone(), active.crc)
    }

    /// The setup takes the character's worn item with its catalog index, the weapon mastery's
    /// rank of its experience (not the row that is no weapon mastery), the tree's point at its
    /// level (not the one at level 0) and the ability on its own key.
    #[test]
    fn the_setup_takes_the_characters_gear_ranks_points_and_mapped_keys() {
        let (tables, content) = repo_content();
        let (character, mastery, active) = character(&tables, &content);
        let setup = CharacterSetup::of(&character, &tables, &content).expect("setup");
        assert_eq!(setup.worn.len(), 1);
        assert_eq!(setup.worn[0].slot, slot::MAIN_HAND_OPTION_1);
        assert_eq!(
            Some(setup.worn[0].item_index),
            content
                .kits()
                .item(&character.worn[0].1)
                .map(|item| item.item_index)
        );
        assert_eq!(setup.ranks, vec![(mastery.clone(), 2)]);
        assert_eq!(setup.trees.len(), 1);
        let tree = &setup.trees[0];
        assert_eq!(tree.mastery, mastery);
        assert_eq!(tree.assigns.len(), 1);
        assert_eq!(tree.assigns[0].crc, active);
        assert_eq!(tree.assigns[0].level, 1);
        assert_eq!(
            tree.abilities,
            vec![MappedAbility {
                slot: 1,
                crc: active
            }]
        );
    }

    /// An item, a point or an ability the content does not know stops the setup with its name.
    #[test]
    fn the_setup_names_what_the_content_does_not_know() {
        let (tables, content) = repo_content();
        let (character, _, _) = character(&tables, &content);
        let unknown_item = ReplayCharacter {
            worn: vec![(slot::HEAD, "NoSuchItem".to_owned())],
            ..character.clone()
        };
        let why = CharacterSetup::of(&unknown_item, &tables, &content).expect_err("no item");
        assert!(why.contains("NoSuchItem"), "{why}");
        let unknown_point = ReplayCharacter {
            weapon_points: vec![("NoSuchPoint".to_owned(), 1)],
            ..character.clone()
        };
        let why = CharacterSetup::of(&unknown_point, &tables, &content).expect_err("no point");
        assert!(why.contains("NoSuchPoint"), "{why}");
        let wrong_tree = ReplayCharacter {
            ability_slots: vec![(
                "NoSuchTable".to_owned(),
                0,
                character.ability_slots[0].2.clone(),
            )],
            ..character
        };
        let why = CharacterSetup::of(&wrong_tree, &tables, &content).expect_err("no tree");
        assert!(why.contains("NoSuchTable"), "{why}");
    }

    /// The activity gives and wears the gear, sets the rank, sets the tree, goes to each
    /// window's first place and sends it, then takes the gear back.
    #[test]
    fn the_activity_sets_the_character_then_sends_each_window_from_its_place() {
        use crate::retail_play::samples::{FIRST, sample_windows};
        let (tables, content) = repo_content();
        let (character, mastery, _) = character(&tables, &content);
        let first = i64::from(FIRST);
        // Records 500 and 502: two windows, each with the client at (1, 2, 3).
        let play = RetailPlay {
            character,
            windows: sample_windows(&[[30, first, 1080]; 2], Some(0), &[]),
        };
        let activity = activity(&play, &tables, &content);
        let steps = activity.steps.expect("steps");
        let what: Vec<&str> = steps.iter().map(|step| step.what.as_str()).collect();
        let at = |part: &str| {
            what.iter()
                .position(|what| what.contains(part))
                .unwrap_or_else(|| panic!("{part}: {what:?}"))
        };
        assert!(what[0].starts_with("!give "));
        assert!(what[1].starts_with("wear "));
        let rank = at(&format!("!mastery {mastery} 3"));
        let reset = at(&format!("reset the tree of {mastery}"));
        let points = at(&format!("assign the points of {mastery}"));
        let mapped = at(&format!("map the abilities of {mastery}"));
        let first_place = at("go to the retail client's place at records 500..500");
        let first = at("send the retail client's records 500..500");
        let second_place = at("go to the retail client's place at records 502..502");
        let second = at("send the retail client's records 502..502");
        let taken = at("!take ");
        assert!(rank < reset && reset < points && points < mapped && mapped < first_place);
        assert!(first_place + 1 == first && first + 1 == second_place);
        assert!(second_place + 1 == second && second < taken);
        assert!(matches!(
            &steps[first_place].acts[..],
            [Act::Teleport(at)] if *at == [1.0, 2.0, 3.0]
        ));
        assert!(matches!(steps[first].proof, Proof::MovesDone));
        assert!(matches!(
            &steps[mapped].proof,
            Proof::Mapped(keys) if keys.len() == 1 && keys[0].0 == 1
        ));
    }

    /// The report lists the windows worst first, each take-over with both sides, and the
    /// windows not played with why.
    #[test]
    fn the_report_lists_windows_worst_first_with_each_take_over() {
        let side = |sequence| LayerSide {
            layer: LayerRecord {
                state: 1,
                started: 0x40,
                sequence,
            },
            fragment: Some("Sword_Light".to_owned()),
        };
        let report = MovesReport {
            rows: vec![
                MoveRow {
                    label: "records 1..9 (sword)".to_owned(),
                    found: Ok(Found::default()),
                },
                MoveRow {
                    label: "records 20..29 (sword)".to_owned(),
                    found: Ok(Found::of(vec![
                        CheckEvent::TakeOver {
                            counter: 0x42,
                            weapon: "sword".to_owned(),
                            layer: 1,
                            part: "sequence",
                            client: side(5),
                            server: side(6),
                        },
                        CheckEvent::PullIn {
                            counter: 0x43,
                            kind: PullIn::Snap,
                            distance_m: 2.5,
                        },
                    ])),
                },
                MoveRow {
                    label: "records 50..59 (bow)".to_owned(),
                    found: Err("no place".to_owned()),
                },
            ],
        };
        let text = report.markdown();
        let worst = text
            .find("| records 20..29 (sword) | 1 | 1 | 1 | 2.50 |")
            .expect("worst row");
        let clean = text
            .find("| records 1..9 (sword) | 0 | 0 | 0 | 0.00 |")
            .expect("clean row");
        assert!(worst < clean);
        assert!(text.contains("record 0x42, L1 sequence: client seq 5 (Sword_Light)"));
        assert!(text.contains("server seq 6"));
        assert!(text.contains("| records 50..59 (bow) | no place |"));
    }
}
