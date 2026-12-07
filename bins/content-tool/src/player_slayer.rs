// SPDX-License-Identifier: AGPL-3.0-or-later
//! `player-slayer`: builds the player's Slayer sequence table (`combat/player-slayer.json`, read
//! by `nw_content::player_slayer`) from the game paks and the sequence recipes
//! (`combat/slayer-recipes.json`: the client's compiled player script, read out of the game
//! program).
//!
//! The table holds what the rule of [`nw_content::player_slayer::PlayerSlayer::sequence_for`]
//! needs: the fragments with the tags of their entries in the player's databases (an entry's
//! name is its sequence's), the tag priorities and the weapon tags (the player's tag
//! definition), the recipes, and the tags the player's locomotion actions set as they start
//! (the action lists of the idle, nav, sprint and posture change actions).

use std::collections::{BTreeMap, BTreeSet};

use nw_content::player_slayer::{SlayerFragment, SlayerTable, parse_recipes};
use nw_formats::mannequin::{Action, Condition, TagChange};

use crate::player_attacks::AnimationSources;

/// The tag groups that say which weapon and off-hand item the player holds, in the player's tag
/// definition, and the single tag of a tower shield.
const WEAPON_TAG_GROUPS: [&str; 5] = [
    "WeaponStance",
    "WeaponType",
    "WeaponStance_OH",
    "Magic",
    "OffhandGroupNOTFORUSE",
];
const TOWER_SHIELD_TAG: &str = "TowerShield";
/// The action lists of the player's locomotion (`playerdata/cage/`): the actions the server's
/// first slot plays as the body stands, moves, stops and changes posture.
const LOCOMOTION_LIST_FILES: [&str; 5] = [
    "playeractions_idle.actionlist",
    "playeractions_nav.actionlist",
    "playeractions_sprint.actionlist",
    "playeractions_idleposetransition.actionlist",
    "playeractions_sprintposetransition.actionlist",
];

/// What `player-slayer` built.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct PlayerSlayerReport {
    /// The fragments with an entry.
    pub fragments: usize,
    /// The entries of the player's databases.
    pub entries: usize,
    /// The sequences.
    pub sequences: usize,
    /// The sequences with a name.
    pub named: usize,
    /// The sequences with tags of their own.
    pub tagged: usize,
    /// The locomotion fragments that set tags as they start.
    pub move_fragments: usize,
}

/// The tags, lowercase, that `action` sets as it starts in every case: a `SetMannequinTag`
/// activity in no branch, with no `<Conditional>` case, whose `<Default>` sets its tag at once.
fn tags_set_at_start(action: &Action) -> BTreeSet<String> {
    action
        .tag_activities
        .iter()
        .filter(|activity| activity.condition == Condition::True && activity.cases.is_empty())
        .filter_map(|activity| activity.default.as_ref())
        .filter(|case| case.on_enter == TagChange::Set && case.delay_ms == 0)
        .map(|case| case.tag.to_ascii_lowercase())
        .collect()
}

/// Per lowercase fragment of the locomotion actions of `lists` (each with its pak path), the
/// tags every action of that fragment sets as it starts ([`tags_set_at_start`]); fragments
/// whose actions share none are left out.
fn locomotion_tags<'a>(
    lists: impl Iterator<Item = (&'a [Action], &'a str)>,
) -> BTreeMap<String, Vec<String>> {
    let mut by_fragment: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for (actions, path) in lists {
        let path = path.to_ascii_lowercase();
        if !LOCOMOTION_LIST_FILES
            .iter()
            .any(|file| path.ends_with(file))
        {
            continue;
        }
        for action in actions.iter().filter(|action| !action.fragment.is_empty()) {
            let tags = tags_set_at_start(action);
            by_fragment
                .entry(action.fragment.to_ascii_lowercase())
                .and_modify(|held| held.retain(|tag| tags.contains(tag)))
                .or_insert(tags);
        }
    }
    by_fragment
        .into_iter()
        .filter(|(_, tags)| !tags.is_empty())
        .map(|(fragment, tags)| (fragment, tags.into_iter().collect()))
        .collect()
}

/// The table of `sources` and the recipes file text `recipes`, with what it holds.
///
/// # Errors
///
/// Returns the JSON error when `recipes` is not the recipes file.
pub fn build_slayer(
    sources: &AnimationSources,
    recipes: &str,
) -> Result<(SlayerTable, PlayerSlayerReport), serde_json::Error> {
    let sequences = parse_recipes(recipes)?;
    let fragments: Vec<SlayerFragment> = sources
        .controller
        .fragment_scopes
        .iter()
        .map(|fragment| SlayerFragment {
            name: fragment.name.clone(),
            entries: sources
                .player
                .iter()
                .flat_map(|database| &database.fragments)
                .filter(|entry| entry.name.eq_ignore_ascii_case(&fragment.name))
                .map(|entry| entry.tags.clone())
                .collect(),
        })
        .filter(|fragment| !fragment.entries.is_empty())
        .collect();
    let move_tags = locomotion_tags(
        sources
            .actions
            .iter()
            .map(|list| list.actions.as_slice())
            .zip(sources.action_paths.iter().map(String::as_str)),
    );
    let report = PlayerSlayerReport {
        fragments: fragments.len(),
        entries: fragments
            .iter()
            .map(|fragment| fragment.entries.len())
            .sum(),
        sequences: sequences.len(),
        named: sequences
            .iter()
            .filter(|recipe| recipe.name.is_some())
            .count(),
        tagged: sequences
            .iter()
            .filter(|recipe| !recipe.tags.is_empty())
            .count(),
        move_fragments: move_tags.len(),
    };
    let mut tag_priorities: BTreeMap<String, u32> = BTreeMap::new();
    for (tag, priority) in sources.tags.priorities() {
        tag_priorities.insert(tag.to_ascii_lowercase(), *priority);
    }
    let weapon_tags = sources
        .tags
        .groups()
        .iter()
        .filter(|group| WEAPON_TAG_GROUPS.contains(&group.name.as_str()))
        .flat_map(|group| &group.tags)
        .map(|tag| tag.to_ascii_lowercase())
        .chain(std::iter::once(TOWER_SHIELD_TAG.to_ascii_lowercase()))
        .collect();
    Ok((
        SlayerTable {
            tag_priorities,
            fragments,
            sequences,
            weapon_tags,
            move_tags,
        },
        report,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use nw_formats::mannequin::ActionList;

    /// The idle list's `Idle` action and the posture change actions, cut
    /// (`playeractions_idle.actionlist`, `playeractions_idleposetransition.actionlist`): a tag
    /// set in every case at the start counts; a tag in a branch, with a case or a delay does not;
    /// a fragment's tags are those all its actions set.
    #[test]
    fn a_locomotion_fragment_takes_the_tags_its_actions_set_as_they_start() {
        const IDLE: &str = r#"<ActionList><Actions>
            <Action Name="Idle" FragmentName="Idle"><Activities>
                <SetMannequinTag><Default TagName="Idle" OnEnter="Set" OnExit="Unset"/></SetMannequinTag>
                <SetMannequinTag><Default TagName="Variant1" OnEnter="Set" OnExit="NoEffect" DelayTimer="0.50"/></SetMannequinTag>
                <SetMannequinTag><Default TagName="Walk" OnEnter="Set" OnExit="Unset"/>
                    <Conditional Name="Fast" TagName="Sprint" OnEnter="Set" OnExit="Unset"/></SetMannequinTag>
                <SetMannequinTag><Default TagName="Stand" OnEnter="NoEffect" OnExit="Unset"/></SetMannequinTag>
            </Activities></Action>
        </Actions><Conditions><IfMannequinTag Name="Fast" TagName="Sprint"/></Conditions></ActionList>"#;
        const POSTURE: &str = r#"<ActionList><Actions>
            <Action Name="StandToCrouch" FragmentName="Idle_PostureTransition"><Activities>
                <SetMannequinTag><Default TagName="FromStand" OnEnter="Set" OnExit="Unset"/></SetMannequinTag>
                <SetMannequinTag><Default TagName="Idle" OnEnter="Set" OnExit="Unset"/></SetMannequinTag>
            </Activities></Action>
            <Action Name="CrouchToStand" FragmentName="Idle_PostureTransition"><Activities>
                <SetMannequinTag><Default TagName="FromCrouch" OnEnter="Set" OnExit="Unset"/></SetMannequinTag>
                <SetMannequinTag><Default TagName="Idle" OnEnter="Set" OnExit="Unset"/></SetMannequinTag>
            </Activities></Action>
        </Actions></ActionList>"#;
        const OTHER: &str = r#"<ActionList><Actions>
            <Action Name="MusicalPerformance" FragmentName="Idle"><Activities>
                <SetMannequinTag><Default TagName="Mandolin" OnEnter="Set" OnExit="Unset"/></SetMannequinTag>
            </Activities></Action>
        </Actions></ActionList>"#;
        let idle = ActionList::parse(IDLE).expect("idle");
        let posture = ActionList::parse(POSTURE).expect("posture");
        let other = ActionList::parse(OTHER).expect("other");
        let tags = locomotion_tags(
            [
                (idle.actions.as_slice(), "sharedassets/springboardentitites/playerdata/cage/playeractions_idle.actionlist"),
                (posture.actions.as_slice(), "sharedassets/springboardentitites/playerdata/cage/PlayerActions_IdlePoseTransition.actionlist"),
                (other.actions.as_slice(), "sharedassets/springboardentitites/playerdata/cage/playeractions_musicalperformance.actionlist"),
            ]
            .into_iter(),
        );
        assert_eq!(
            tags,
            BTreeMap::from([
                ("idle".to_owned(), vec!["idle".to_owned()]),
                ("idle_posturetransition".to_owned(), vec!["idle".to_owned()]),
            ])
        );
    }
}
