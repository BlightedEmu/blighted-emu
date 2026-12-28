// SPDX-License-Identifier: AGPL-3.0-or-later
//! Quest NPCs (beach-quests note, sections 2 and 3). The quest givers of the start beach
//! (Aelstrom, Urda, Grace) are actors of the client's level data: the server never cards them.
//! The client picks what an NPC offers from the player's achievements; the server answers a talk
//! (interaction kind 63) and takes the accept of a quest (3772) and the turn-in of a finished one
//! (794).

use bevy_ecs::entity::Entity;
use nw_formats::objectstream::lowercase_crc32;
use nw_messages::{
    ConversationClientMsg, GameModeSchedulerRefreshedMsg, InteractionRequest, ServerMessage,
};

use super::{Player, SimWorld, gather_answer, send_now};
use crate::player_content::requirement_met;

/// The status of an accepted talk.
const TALK_ACCEPTED: u8 = 1;
/// The mark before an NPC id in a talk request's name (`@12_JeongIseul`).
pub(super) const NPC_NAME_MARK: char = '@';

impl SimWorld {
    /// Player `number` (`entity`) talks to an NPC that the request names `name` (`@` and the
    /// NPC id: `@12_JeongIseul`) at `now_ms`: the talk is accepted at once (3743 kind 63 status
    /// 1), and it is a talk with that NPC for the player's quests (`TaskConversationState`). The
    /// client opens the conversation from its own data and ends it with its cancel (2473);
    /// retail sends no 3746.
    pub(super) fn talk(
        &mut self,
        entity: Entity,
        number: u64,
        request: InteractionRequest,
        name: &[u8],
        now_ms: u64,
    ) {
        let Some(player) = self.world.get::<Player>(entity) else {
            return;
        };
        tracing::debug!(player = number, target = ?request.target, "talk");
        tracing::info!(player=number, target=?request.target, facet=request.target_entity, name=%String::from_utf8_lossy(name), "Azoth RC3 talk request");
        let answer = gather_answer(number, request, TALK_ACCEPTED, name);
        send_now(&mut self.combat_messages, &player.connection, &[answer]);
        let play = self.interaction_play(request.kind);
        self.play_interaction(entity, play);
        let npc = String::from_utf8_lossy(name);
        let npc = npc.trim_start_matches(NPC_NAME_MARK).trim_end_matches('\0');
        if !npc.is_empty() {
            // Snapshot the waiting steps before applying any event. Never chain through
            // multiple dialogue steps or infer a state when more than one is eligible.
            let mut matches = Vec::new();
            for q in self.quests_of_player(number) {
                for (task,kind,_) in q.run.waiting_steps() {
                    if let crate::objectives::TaskKind::ConversationState(state) = kind {
                        tracing::info!(player=number, %npc, %state, %task, "Azoth RC4.2 waiting conversation");
                    }
                }
            }
            if let Some(aliases) = self.content.quest_guide.conversation_aliases.get(&npc.to_lowercase()) {
                for q in self.quests_of_player(number) {
                    for (task, kind, _) in q.run.waiting_steps() {
                        if let crate::objectives::TaskKind::ConversationState(state) = kind {
                            tracing::info!(player=number, %npc, %state, %task, "Azoth RC3 waiting conversation");
                            if !state.eq_ignore_ascii_case(npc) && aliases.iter().any(|(id, objective, required_task, achievement, completed, faction, level, blocked)| {
                                if *blocked || !id.eq_ignore_ascii_case(state) || !objective.as_deref().is_none_or(|o| o.eq_ignore_ascii_case(&q.def.id)) || !required_task.as_deref().is_none_or(|t| t.eq_ignore_ascii_case(task) || q.run.is_active(t)) { return false; }
                                self.world.get::<Player>(entity).is_some_and(|p| {
                                    let allowed = achievement.as_deref().is_none_or(|a| requirement_met(a, |id| p.flow.has_achievement(&self.achievement_rules, id)))
                                        && completed.as_deref().is_none_or(|a| p.done_quests.iter().any(|q| q.eq_ignore_ascii_case(a)))
                                        && faction.as_deref().is_none_or(|f| nw_content::factions::faction_named(f.trim().trim_start_matches('!')).is_some() && nw_content::factions::faction_requirement_met(Some(f), p.faction.faction))
                                        && level.is_none_or(|l| i64::from(self.content.progression.shown_level_of(p.experience)) >= l);
                                    tracing::info!(player=number, %state, %task, allowed, "Azoth RC3 conditional conversation"); allowed
                                })
                            }) {
                                matches.push((q.def.id.clone(), state.clone()));
                            }
                        }
                    }
                }
            }
            // The retail client selects the dialogue using its own data. If the server's
            // conditional index has no row for this state, use a unique, already-waiting
            // state with the exact NPC stem and a numeric suffix. Never override a known
            // conditional row that failed its prerequisites or choose between two states.
            if matches.is_empty() {
                let mut inferred = Vec::new();
                for q in self.quests_of_player(number) {
                    for (_, kind, _) in q.run.waiting_steps() {
                        if let crate::objectives::TaskKind::ConversationState(state) = kind {
                            if npc_state_suffix(npc, state) {
                                let indexed = self.content.quest_guide.conversation_aliases.values().any(|rows| rows.iter().any(|row| row.0.eq_ignore_ascii_case(state)));
                                if !indexed { inferred.push((q.def.id.clone(), state.clone())); }
                            }
                        }
                    }
                }
                inferred.sort(); inferred.dedup();
                // A known conditional candidate for this NPC also prevents inference.
                let known_waiting = self.quests_of_player(number).iter().any(|q| q.run.waiting_steps().iter().any(|(_, kind, _)| match kind {
                    crate::objectives::TaskKind::ConversationState(state) if npc_state_suffix(npc, state) => self.content.quest_guide.conversation_aliases.values().any(|rows| rows.iter().any(|row| row.0.eq_ignore_ascii_case(state))),
                    _ => false,
                }));
                if inferred.len() == 1 && !known_waiting {
                    tracing::info!(player=number, %npc, candidate=?inferred[0], "Azoth RC4.3 inferred active conversation state");
                    matches = inferred;
                } else if !inferred.is_empty() {
                    tracing::info!(player=number, %npc, candidates=inferred.len(), known_waiting, "Azoth RC4.3 ambiguous or conditional conversation refused");
                }
            }
            matches.sort();
            matches.dedup();
            tracing::info!(player=number, %npc, alias_candidates=matches.len(), "Azoth RC4.3 NPC conversation");
            // Preserve the original exact-match semantics. A unique alias is used only if
            // no direct conversation task is waiting for this NPC.
            let direct = self.quests_of_player(number).iter().any(|q| q.run.waiting_steps().iter().any(|(_,kind,_)| matches!(kind, crate::objectives::TaskKind::ConversationState(state) if state.eq_ignore_ascii_case(npc))));
            if !direct && matches.len() == 1 {
                let (objective, state) = &matches[0];
                tracing::info!(player=number, %objective, %state, "Azoth RC4.3 conversation alias resolved");
                self.quest_event_for(number, objective, crate::objectives::Event::Talked(state), now_ms);
            } else {
                self.quest_event(number, crate::objectives::Event::Talked(npc), now_ms);
            }
            self.update_quest_tracker(number);
        }
    }

    /// Player `number` (`entity`) accepts the quest whose lowercase id has the CRC-32
    /// `objective` at `now_ms`: it starts when an NPC would offer it, that is when the player
    /// has the achievements of its `RequiredAchievementID` (the archetype variants of a quest
    /// differ only there).
    pub(super) fn accept_objective(
        &mut self,
        entity: Entity,
        number: u64,
        objective: u32,
        now_ms: u64,
    ) {
        let Some(def) = self.content.quests.quest_by_crc(objective) else {
            tracing::debug!(player = number, objective, "accept of an unknown quest");
            return;
        };
        let rules = &self.achievement_rules;
        let offered = self.world.get::<Player>(entity).is_some_and(|player| {
            def.requirement.as_deref().is_none_or(|requirement| {
                requirement_met(requirement, |id| player.flow.has_achievement(rules, id))
            })
        });
        if !offered {
            tracing::debug!(player = number, quest = %def.id, "accept of a quest not offered");
            return;
        }
        match self.accept_quest(number, &def.id, None, now_ms) {
            Ok(()) => tracing::info!(player = number, quest = %def.id, "quest accepted"),
            Err(refusal) => {
                tracing::debug!(player = number, quest = %def.id, %refusal, "accept refused");
            }
        }
    }

    /// Player `number` (`entity`) turns in the quest whose lowercase id has the CRC-32
    /// `objective`: when it is one of the player's running quests and its tasks are done, the tracker
    /// shows it completed, the player gets its rewards and gives back the items it brought, and
    /// its game mode schedule is refreshed (6426; retail 2026-09-18: 27 ms after each 794). The
    /// client asks only at the quest's NPC (`NpcDestinationId`); the 794 names no NPC, only the
    /// objective. Whether retail checks the NPC or its distance is Unknown: no capture holds a
    /// refused 794, and the NPC's place (world file `npcData`) and the reach of its interact
    /// volume (the master NPC slice's 3 m cylinder, which slice variants may override with
    /// `InteractOverride_Radius`) are not checked against a retail turn-in yet.
    pub(super) fn turn_in(&mut self, entity: Entity, number: u64, objective: u32) {
        let Some(quest) = self
            .quests_of_player(number)
            .iter()
            .find(|quest| lowercase_crc32(&quest.def.id) == objective)
        else {
            tracing::debug!(player = number, objective, "turn-in of a quest not active");
            return;
        };
        if !quest.run.finished() {
            tracing::debug!(player = number, quest = %quest.def.id, "turn-in before its end");
            return;
        }
        let tasks = quest.run.progress();
        let id = quest.def.id.clone();
        if let Some(mut player) = self.world.get_mut::<Player>(entity) {
            if let Some(journal) = player.quest.as_mut() {
                journal.update(&id, tasks, true);
            }
            let refreshed = ServerMessage::GameModeSchedulerRefreshed(
                GameModeSchedulerRefreshedMsg::to(number),
            );
            send_now(&mut self.combat_messages, &player.connection, &[refreshed]);
        }
        self.complete_quest(number, &id);
    }
}

impl SimWorld {
    /// A conversation call of the player of `connection` at `now_ms` (conversation-notify note,
    /// section 1). Retail answers neither: a picked topic (3158) changes nothing, and each
    /// topic the client names as finished (5397) completes a `TaskConversationTopic` of that id
    /// in the player's quests or tutorial.
    pub fn conversation_call(
        &mut self,
        connection: &nw_bus::ConnectionRef,
        call: ConversationClientMsg,
        now_ms: u64,
    ) {
        tracing::info!(?call, "Azoth RC3 conversation message");
        let ConversationClientMsg::FinishedTopics { topics, .. } = call else {
            return;
        };
        let Some(number) = self
            .by_connection
            .get(connection)
            .and_then(|entity| self.world.get::<Player>(*entity))
            .map(|player| player.number)
        else {
            return;
        };
        for topic in topics {
            let event = crate::objectives::Event::TopicFinished(topic);
            match self.tutorials.get_mut(&number) {
                Some(run) => {
                    let orders = run.event(event, &mut self.mobs, now_ms);
                    self.carry_out(number, orders, now_ms);
                }
                None => self.quest_event(number, event, now_ms),
            }
        }
    }
}

/// Strict numeric state suffix: no prefix-only, other NPC or nonnumeric match.
fn npc_state_suffix(npc: &str, state: &str) -> bool {
    let Some((stem, suffix)) = state.rsplit_once('_') else { return false; };
    stem.eq_ignore_ascii_case(npc) && !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_digit())
}
#[cfg(test)]
mod azoth_rc43_tests {
    use super::npc_state_suffix;
    #[test]
    fn npc_state_matches_only_the_exact_stem_and_numeric_suffix() {
        assert!(npc_state_suffix("9806_StrouDahia", "9806_Stroudahia_00"));
        assert!(npc_state_suffix("9805_Tibbs", "9805_Tibbs_02"));
        assert!(!npc_state_suffix("9805_Tibbs", "9805_TibbsExtra_02"));
        assert!(!npc_state_suffix("9805_Tibbs", "9805_Tibbs_topic"));
        assert!(!npc_state_suffix("9805_Tibbs", "9806_Stroudahia_00"));
    }
}
