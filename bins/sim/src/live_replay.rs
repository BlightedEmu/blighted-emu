// SPDX-License-Identifier: AGPL-3.0-or-later
//! `sim live-replay`: replays one character's input records of a live play through this build's
//! world, and checks each own state the live sim sent and this build sends as the real client
//! checks it ([`client_check`], the main score: take-overs and body pull-ins), and compares, start
//! by start, what the client played on each animation layer with what both servers started.
//!
//! Inputs:
//! - the play file of `blighted-emu-tools/slayer-replay/extract.py` (the records with their input
//!   words, view, camera, named action and weapon; the client's own place and, from
//!   `ownaction.js` version 5 on, its own layers of each record; the client's own plays and
//!   take-overs from its trace; the own slayer states the live sim sent);
//! - a character folder with the play's character as the world database held it, each file the
//!   rows of `psql -At -F'|'`: `masteries.txt` (`category|experience` of `character_mastery`),
//!   `points.txt` (`point_id|level` of `character_weapon_point`, by position) and `slots.txt`
//!   (`mastery|slot|ability` of `character_ability_slot`) and `worn.txt` (`slot|item_id|quantity` of
//!   `character_item` with `place` 0).

mod client_check;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write as _;
use std::path::Path;

use nw_bus::{BusId, ConnectionRef};
use nw_common::logging::init_logging;
use nw_sim_core::Position;
use nw_sim_core::take_over::{LAYER_COUNT, LayerRecord};
use serde::Deserialize;

use client_check::{ClientCheck, KnownLayer, KnownLayers, PlayRow, ServerSide, WireLayer};

use crate::config::load_sim_config;
use crate::quest_walk::offline_world;
use crate::run::{RunError, load_level};
use crate::world::{ANCHOR_FROM_M, ReplayCharacter, ReplayRecord, SentState};

/// The gateway of the replay character's connection.
const REPLAY_GATEWAY: &str = "live-replay";
/// The replay character's player number.
const REPLAY_PLAYER: u64 = 1;
/// The default log filter of the replay: the world's own lines stay quiet.
pub const REPLAY_LOG_FILTER: &str = "warn";
/// The animation layers compared: the body, the upper body and the aim.
const COMPARED_LAYERS: [u8; 3] = [0, 1, 2];
/// A client play this close after a take-over (ms) is the replay of the server's record in the
/// same client frame, not the client's own choice (2,614 of one trace's 3,158 body plays came 0
/// to 3 ms after a take-over).
const REPLAY_WINDOW_MS: u64 = 5;
/// A client play more than this after the client time of a record (ms) belongs to the next one.
const NEXT_RECORD_AFTER_MS: u64 = 15;
/// The most frequent misses listed per server and kind.
const TOP_DISAGREEMENTS: usize = 20;
/// The extension of this build's starts file beside the report.
const STARTS_EXTENSION: &str = "starts.json";
/// A start matches one of the other side's within this many records.
const MATCH_RECORDS: u32 = 1;
/// A wire sequence of 0 is none; others are the client's number plus one.
const WIRE_NONE: u64 = 0;
/// A layer with no sequence.
const NO_SEQUENCE: i64 = -1;
/// The field separator of the character files.
const FIELD_SEPARATOR: char = '|';
/// The share of the sorted distances that is the median.
const MEDIAN: f64 = 0.5;
/// The share of the sorted distances that is the 90th percentile.
const P90: f64 = 0.9;

/// The body of this build's first own state of one number: the number, the place, on the ground.
type StateBodyRow = (u16, Position, bool);

/// One input record of a play file, with what the client did after it.
#[derive(Deserialize)]
pub struct PlayRecord {
    /// The record counter.
    pub counter: u16,
    /// When the live sim read it, ms of the UTC day.
    pub server_ms: u64,
    /// When the client made it, ms of the UTC day (body trace `OWN utc_ms`).
    pub client_ms: Option<u64>,
    /// Its frame time, s.
    pub frame_s: Option<f32>,
    /// Its ten input words.
    pub words: Vec<u64>,
    /// Its mask.
    pub mask: u32,
    /// The record flags (its prefix integer; the `flags` of its `input record` line, logs from
    /// 2026-12-06 on).
    #[serde(default)]
    pub flags: Option<u64>,
    /// Its scaled stick bytes.
    pub stick: Vec<u8>,
    /// The view's yaw.
    pub view_yaw: Option<f32>,
    /// The view's pitch.
    pub view_pitch: Option<f32>,
    /// The camera.
    #[serde(default)]
    pub camera: Option<[f32; 3]>,
    /// The action the client named (row 1).
    #[serde(default)]
    pub action: Option<[u64; 4]>,
    /// The weapon item in the hand, as the live sim had it.
    pub weapon_item: Option<String>,
    /// Whether that weapon was out.
    pub weapon_drawn: Option<bool>,
    /// The live sim's body after the record (its `input record` line).
    pub body: Option<[f32; 3]>,
    /// The client's own predicted place after the record (body trace `OWN pos`).
    #[serde(default)]
    pub client_body: Option<[f32; 3]>,
    /// The client's own layers after the record, each state, started counter and sequence
    /// (body trace `OWN layers=`, `ownaction.js` version 5).
    #[serde(default)]
    pub client_layers: Option<Vec<[i64; 3]>>,
}

#[derive(Deserialize)]
struct ClientPlay {
    client_ms: u64,
    layer: u8,
    sequence: i64,
}

/// One take-over of the client in the live play (`REPL` lines).
#[derive(Deserialize)]
pub struct TakeOver {
    /// When the client took the server's state over, ms of the UTC day.
    pub client_ms: u64,
    /// Every layer was taken.
    #[serde(default)]
    pub all: bool,
    /// The layers taken, as the server's state gave them.
    #[serde(default)]
    pub layers: Vec<TakenLayer>,
}

/// One layer of a take-over: the layer and the server's state, started counter and sequence.
#[derive(Deserialize)]
pub struct TakenLayer {
    /// The layer, 0 to 3.
    pub layer: usize,
    /// The state.
    pub state: i64,
    /// The record counter it started in.
    pub started: i64,
    /// The client sequence.
    pub sequence: i64,
}

#[derive(Deserialize)]
struct LiveSent {
    server_ms: u64,
    layers: BTreeMap<String, [Option<u64>; 3]>,
}

/// A play file of `slayer-replay/extract.py`.
#[derive(Deserialize)]
pub struct Play {
    /// The input records, in counter order.
    pub records: Vec<PlayRecord>,
    plays: Vec<ClientPlay>,
    /// The client's take-overs.
    pub takes: Vec<TakeOver>,
    sent: Vec<LiveSent>,
}

/// The play file at `path`.
///
/// # Errors
///
/// Returns [`RunError::ReplayInput`] when it does not read.
pub fn read_play(path: &Path) -> Result<Play, RunError> {
    read_json(path)
}

/// What one server sent on one layer: the record it applies from and the client sequence.
type LayerEvents = Vec<(u16, i64)>;

/// Replays the play at `play_path` for the character in `character_dir` in a world of the level
/// of the sim configuration at `config_path`, logging by `log_filter` (the world's own `input
/// record` and `own slayer state` lines at `sim::world=debug`), and writes the comparison to
/// `report_path`.
///
/// # Errors
///
/// Returns [`RunError`] when the configuration, the level, an input file or the report fails.
pub fn replay(
    config_path: &Path,
    play_path: &Path,
    character_dir: &Path,
    (report_path, log_filter): (&Path, &str),
) -> Result<(), RunError> {
    let config = load_sim_config(config_path)?;
    let _log_flush = init_logging(log_filter)?;
    let play = read_play(play_path)?;
    let character = read_character(character_dir)?;
    let level = load_level(&config, &nw_content::layout::content_dir())?;
    let mut world = offline_world(&config, &level)?;
    let records = replay_records(&play);
    let start = play
        .records
        .iter()
        .find_map(|record| record.body)
        .map(|[x, y, z]| Position { x, y, z })
        .ok_or_else(|| RunError::ReplayInput(play_path.to_owned(), "no body place".to_owned()))?;
    let connection = ConnectionRef {
        gateway: BusId::try_from(REPLAY_GATEWAY.to_owned()).map_err(RunError::WalkId)?,
        connection: REPLAY_PLAYER,
    };
    let output = world
        .replay_live((REPLAY_PLAYER, &connection), (&character, start), &records)
        .map_err(|reason| RunError::ReplayInput(play_path.to_owned(), reason))?;
    let sent = &output.sent;
    let bodies: Vec<StateBodyRow> = output
        .bodies
        .iter()
        .map(|body| (body.number, body.position, body.grounded))
        .collect();
    let comparison = Comparison::of(&play);
    let live = comparison.score(&live_events(&play));
    let replayed = comparison.score(&replay_events(sent));
    let replay_layers = replay_events(sent);
    let rows = play_rows(&play);
    let (client, traced) = client_records(&play, &comparison);
    let live_check = live_client_check(&play, &rows, &client);
    let now_check = replay_client_check((sent, &bodies), &rows, &client);
    let slayer = level.combat.player_sequences().slayer_shared();
    let mut text = format!("# Live replay of {}\n\n", play_path.display());
    client_check::section(
        &mut text,
        (&rows, traced),
        (&live_check, &now_check),
        slayer.as_deref(),
    );
    report(&mut text, &live, &replayed);
    body_distance_section(&mut text, &play, &bodies, &output.anchors);
    takeovers_section(&mut text, &play, &rows);
    fidelity(&mut text, &live_events(&play), &replay_layers);
    limits_section(&mut text);
    std::fs::write(report_path, text).map_err(RunError::Report)?;
    // This build's starts beside the report, for a closer look (`<report>.starts.json`: per
    // layer, the record each start applies from and its client sequence).
    let starts = serde_json::to_string(&replay_layers)
        .map_err(|error| RunError::Report(std::io::Error::other(error)))?;
    std::fs::write(report_path.with_extension(STARTS_EXTENSION), starts)
        .map_err(RunError::Report)?;
    eprintln!(
        "client take-overs: live sim {} ({} pull-ins), this build {} ({} pull-ins); start misses: \
         live sim {}, this build {} ({} own states replayed); report in {}",
        live_check.take_over_count(),
        live_check.pull_count(),
        now_check.take_over_count(),
        now_check.pull_count(),
        live.total(),
        replayed.total(),
        sent.len(),
        report_path.display()
    );
    Ok(())
}

fn read_json<T: for<'de> Deserialize<'de>>(path: &Path) -> Result<T, RunError> {
    let text = std::fs::read_to_string(path)
        .map_err(|error| RunError::ReplayInput(path.to_owned(), error.to_string()))?;
    serde_json::from_str(&text)
        .map_err(|error| RunError::ReplayInput(path.to_owned(), error.to_string()))
}

/// The rows of character file `name` in `dir`, each split at [`FIELD_SEPARATOR`].
fn rows(dir: &Path, name: &str) -> Result<Vec<Vec<String>>, RunError> {
    let path = dir.join(name);
    let text = std::fs::read_to_string(&path)
        .map_err(|error| RunError::ReplayInput(path.clone(), error.to_string()))?;
    Ok(text
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| line.split(FIELD_SEPARATOR).map(str::to_owned).collect())
        .collect())
}

/// The character of the character folder `dir` ([module text](self)).
///
/// # Errors
///
/// Returns [`RunError::ReplayInput`] when a file does not read or holds a row that is not valid.
pub fn read_character(dir: &Path) -> Result<ReplayCharacter, RunError> {
    let bad =
        |name: &str| RunError::ReplayInput(dir.join(name), "a row that is not valid".to_owned());
    let masteries = rows(dir, "masteries.txt")?
        .into_iter()
        .map(|row| match row.as_slice() {
            [category, experience] => Ok((
                category.clone(),
                experience.parse().map_err(|_| bad("masteries.txt"))?,
            )),
            _ => Err(bad("masteries.txt")),
        })
        .collect::<Result<BTreeMap<String, u32>, RunError>>()?;
    let weapon_points = rows(dir, "points.txt")?
        .into_iter()
        .map(|row| match row.as_slice() {
            [point, level] => Ok((point.clone(), level.parse().map_err(|_| bad("points.txt"))?)),
            _ => Err(bad("points.txt")),
        })
        .collect::<Result<Vec<(String, u16)>, RunError>>()?;
    let ability_slots = rows(dir, "slots.txt")?
        .into_iter()
        .map(|row| match row.as_slice() {
            [mastery, slot, ability] => Ok((
                mastery.clone(),
                slot.parse().map_err(|_| bad("slots.txt"))?,
                ability.clone(),
            )),
            _ => Err(bad("slots.txt")),
        })
        .collect::<Result<Vec<(String, u8, String)>, RunError>>()?;
    let worn = rows(dir, "worn.txt")?
        .into_iter()
        .map(|row| match row.as_slice() {
            [slot, item, _quantity] => {
                Ok((slot.parse().map_err(|_| bad("worn.txt"))?, item.clone()))
            }
            _ => Err(bad("worn.txt")),
        })
        .collect::<Result<Vec<(u32, String)>, RunError>>()?;
    Ok(ReplayCharacter {
        masteries,
        weapon_points,
        ability_slots,
        worn,
    })
}

/// The records of `play` as the world reads them. A live log before 2026-12-04 named no view
/// and no camera for a record whose camera the aim held (906 of one bow play's 14,179); such a
/// record gets the view and the camera of the newest record that named them, as the client
/// held them, since the world reads no record without a view.
pub fn replay_records(play: &Play) -> Vec<ReplayRecord> {
    let mut held: (Option<[f32; 2]>, Option<[f32; 3]>) = (None, None);
    play.records
        .iter()
        .map(|record| {
            let named = record
                .view_yaw
                .zip(record.view_pitch)
                .map(|(yaw, pitch)| [yaw, pitch]);
            if named.is_some() {
                held = (named, record.camera);
            }
            (record, held)
        })
        .map(|(record, (view, camera))| ReplayRecord {
            counter: record.counter,
            server_ms: record.server_ms,
            frame_s: record.frame_s.unwrap_or_default(),
            words: record.words.clone(),
            mask: record.mask,
            flags: record.flags,
            stick: match record.stick.as_slice() {
                [a, b, c, d] => [*a, *b, *c, *d],
                _ => [u8::MAX / 2 + 1; 4],
            },
            view,
            camera,
            action: record.action,
            weapon_item: record.weapon_item.clone(),
            weapon_drawn: record.weapon_drawn.unwrap_or(true),
            body: record.body,
        })
        .collect()
}

/// A wire sequence as the client's number ([`NO_SEQUENCE`] for none).
fn client_sequence(wire: u64) -> i64 {
    if wire == WIRE_NONE {
        NO_SEQUENCE
    } else {
        i64::try_from(wire - 1).unwrap_or(NO_SEQUENCE)
    }
}

/// The events of one sent layer: from its start record (else the newest record read) on, its
/// sequence; a change that sends no sequence keeps the one before.
fn push_layer(
    events: &mut LayerEvents,
    after: u16,
    (_, started, sequence): (Option<u64>, Option<u16>, Option<u64>),
) {
    if let Some(sequence) = sequence {
        let at = started.unwrap_or(after);
        let sequence = client_sequence(sequence);
        // Own states echo a change once with the same start. A repeated sequence with no new
        // start is no new start at all: child 18 alone changes the sequence, it does not rewind
        // one the client already plays. Counting either one as a start makes a correct server
        // look worse in this report.
        let echo = events.last().is_some_and(|(last_at, last_sequence)| {
            *last_sequence == sequence && (started.is_none() || *last_at == at)
        });
        if !echo {
            events.push((at, sequence));
        }
    }
}

fn live_events(play: &Play) -> HashMap<u8, LayerEvents> {
    let mut by_time: Vec<(u64, u16)> = play
        .records
        .iter()
        .map(|record| (record.server_ms, record.counter))
        .collect();
    by_time.sort_unstable();
    let mut events: HashMap<u8, LayerEvents> = HashMap::new();
    for sent in &play.sent {
        let index = by_time.partition_point(|(at, _)| *at <= sent.server_ms);
        let after = index.checked_sub(1).map_or(0, |index| by_time[index].1);
        for (layer, values) in &sent.layers {
            let Ok(layer) = layer.parse::<u8>() else {
                continue;
            };
            let [state, started, sequence] = *values;
            let started = started.and_then(|started| u16::try_from(started).ok());
            push_layer(
                events.entry(layer).or_default(),
                after,
                (state, started, sequence),
            );
        }
    }
    events
}

fn replay_events(sent: &[SentState]) -> HashMap<u8, LayerEvents> {
    let mut events: HashMap<u8, LayerEvents> = HashMap::new();
    for state in sent {
        for layer in COMPARED_LAYERS {
            if let Some(values) = state.layer(layer) {
                push_layer(
                    events.entry(layer).or_default(),
                    state.after_counter,
                    values,
                );
            }
        }
    }
    events
}

/// The client's own plays by record, and the weapon of each record.
struct Comparison {
    /// The record counters in order, with the weapon in the hand.
    records: Vec<(u16, String)>,
    /// The client time of each record, in time order.
    by_client: Vec<(u64, u16)>,
    /// Per layer, the client's own plays: the record it played in and its sequence.
    client: HashMap<u8, LayerEvents>,
}

impl Comparison {
    fn of(play: &Play) -> Self {
        let mut by_client: Vec<(u64, u16)> = play
            .records
            .iter()
            .filter_map(|record| Some((record.client_ms?, record.counter)))
            .collect();
        by_client.sort_unstable();
        let mut takes: Vec<u64> = play.takes.iter().map(|take| take.client_ms).collect();
        takes.sort_unstable();
        let replayed = |at: u64| {
            let index = takes.partition_point(|take| *take + REPLAY_WINDOW_MS < at);
            takes.get(index).is_some_and(|take| *take <= at)
        };
        let records = play
            .records
            .iter()
            .map(|record| {
                (
                    record.counter,
                    record.weapon_item.clone().unwrap_or_default(),
                )
            })
            .collect();
        let mut comparison = Self {
            records,
            by_client,
            client: HashMap::new(),
        };
        for played in play
            .plays
            .iter()
            .filter(|played| !replayed(played.client_ms))
        {
            if let Some(counter) = comparison.counter_at(played.client_ms) {
                comparison
                    .client
                    .entry(played.layer)
                    .or_default()
                    .push((counter, played.sequence));
            }
        }
        comparison
    }

    /// The record of client time `client_ms`: the newest record before it, or the next when it
    /// came more than [`NEXT_RECORD_AFTER_MS`] after that one; `None` before the first record.
    fn counter_at(&self, client_ms: u64) -> Option<u16> {
        let index = self.by_client.partition_point(|(at, _)| *at <= client_ms);
        let (at, counter) = index.checked_sub(1).map(|index| self.by_client[index])?;
        Some(if client_ms - at > NEXT_RECORD_AFTER_MS {
            counter.wrapping_add(1)
        } else {
            counter
        })
    }

    /// The weapon in the hand at record `counter`.
    fn weapon_at(&self, counter: u16) -> String {
        let index = self.records.partition_point(|(at, _)| *at <= counter);
        index
            .checked_sub(1)
            .map(|index| self.records[index].1.clone())
            .unwrap_or_default()
    }

    /// Per layer and weapon, how many of the client's own starts the server started too, within
    /// [`MATCH_RECORDS`] records, and how many of the server's starts the client never played
    /// there; the most frequent misses of each kind. A layer's return to rest (sequence
    /// [`NO_SEQUENCE`]) is not counted: the client trace names plays, not their ends.
    fn score(&self, sent: &HashMap<u8, LayerEvents>) -> Score {
        let mut score = Score::default();
        let empty = Vec::new();
        for layer in COMPARED_LAYERS {
            let own = self.client.get(&layer).unwrap_or(&empty);
            let server = sent.get(&layer).unwrap_or(&empty);
            let started = |events: &LayerEvents, sequence: i64, counter: u16| {
                events.iter().any(|(at, own)| {
                    *own == sequence && i32::from(*at).abs_diff(i32::from(counter)) <= MATCH_RECORDS
                })
            };
            let value_at = |events: &LayerEvents, counter: u16| {
                events
                    .iter()
                    .filter(|(at, _)| *at <= counter)
                    .max_by_key(|(at, _)| *at)
                    .map_or(NO_SEQUENCE, |(_, sequence)| *sequence)
            };
            for (counter, sequence) in own.iter().filter(|(_, sequence)| *sequence != NO_SEQUENCE) {
                let key = (layer, self.weapon_at(*counter));
                *score.client_starts.entry(key.clone()).or_default() += 1;
                if !started(server, *sequence, *counter) {
                    *score.unmatched.entry(key).or_default() += 1;
                    *score
                        .unmatched_pairs
                        .entry((layer, *sequence, value_at(server, *counter)))
                        .or_default() += 1;
                }
            }
            for (counter, sequence) in server
                .iter()
                .filter(|(_, sequence)| *sequence != NO_SEQUENCE)
            {
                let key = (layer, self.weapon_at(*counter));
                *score.server_starts.entry(key.clone()).or_default() += 1;
                let played =
                    started(own, *sequence, *counter) || value_at(own, *counter) == *sequence;
                if !played {
                    *score.unplayed.entry(key).or_default() += 1;
                    *score
                        .unplayed_pairs
                        .entry((layer, *sequence, value_at(own, *counter)))
                        .or_default() += 1;
                }
            }
        }
        score
    }
}

/// One server's starts against the client's.
#[derive(Default)]
struct Score {
    /// The client's own starts, by layer and weapon.
    client_starts: BTreeMap<(u8, String), usize>,
    /// Those the server did not start too.
    unmatched: BTreeMap<(u8, String), usize>,
    /// The server's starts, by layer and weapon.
    server_starts: BTreeMap<(u8, String), usize>,
    /// Those the client did not play there.
    unplayed: BTreeMap<(u8, String), usize>,
    /// Unmatched client starts: layer, client sequence, the server's sequence then.
    unmatched_pairs: HashMap<(u8, i64, i64), usize>,
    /// Unplayed server starts: layer, server sequence, the client's sequence then.
    unplayed_pairs: HashMap<(u8, i64, i64), usize>,
}

impl Score {
    /// Every miss of both kinds.
    fn total(&self) -> usize {
        self.unmatched.values().sum::<usize>() + self.unplayed.values().sum::<usize>()
    }
}

/// The most frequent entries of `pairs` as Markdown table rows.
fn pair_rows(text: &mut String, pairs: &HashMap<(u8, i64, i64), usize>) {
    let mut pairs: Vec<_> = pairs.iter().collect();
    pairs.sort_by_key(|(_, count)| std::cmp::Reverse(**count));
    for ((layer, first, second), count) in pairs.into_iter().take(TOP_DISAGREEMENTS) {
        let _ = writeln!(text, "| {count} | {layer} | {first} | {second} |");
    }
}

/// Appends the start comparison of both servers to `text`.
fn report(text: &mut String, live: &Score, replayed: &Score) {
    let _ = writeln!(text, "## Starts against the client's own plays\n");
    let _ = writeln!(
        text,
        "Per layer and weapon: the client's own starts the server did not start within {MATCH_RECORDS} \
         records (missed), and the server's starts the client never played there (extra). Lower \
         is better; each miss is a take-over or a wrong animation.\n"
    );
    let _ = writeln!(
        text,
        "| Layer | Weapon | Client starts | Missed live | Missed now | Server starts live | Extra live | Server starts now | Extra now |"
    );
    let _ = writeln!(text, "|---|---|---|---|---|---|---|---|---|");
    let keys: std::collections::BTreeSet<&(u8, String)> = live
        .client_starts
        .keys()
        .chain(live.server_starts.keys())
        .chain(replayed.server_starts.keys())
        .collect();
    let get = |map: &BTreeMap<(u8, String), usize>, key: &(u8, String)| {
        map.get(key).copied().unwrap_or_default()
    };
    for key in keys {
        let (layer, weapon) = key;
        let _ = writeln!(
            text,
            "| {layer} | {weapon} | {} | {} | {} | {} | {} | {} | {} |",
            get(&live.client_starts, key),
            get(&live.unmatched, key),
            get(&replayed.unmatched, key),
            get(&live.server_starts, key),
            get(&live.unplayed, key),
            get(&replayed.server_starts, key),
            get(&replayed.unplayed, key),
        );
    }
    let _ = writeln!(
        text,
        "| all | all | | {} | {} | | {} | | {} |\n",
        live.unmatched.values().sum::<usize>(),
        replayed.unmatched.values().sum::<usize>(),
        live.unplayed.values().sum::<usize>(),
        replayed.unplayed.values().sum::<usize>(),
    );
    for (title, score) in [("Live sim", live), ("This build", replayed)] {
        let _ = writeln!(text, "### {title}: client starts the server missed\n");
        let _ = writeln!(text, "| Count | Layer | Client | Server then |");
        let _ = writeln!(text, "|---|---|---|---|");
        pair_rows(text, &score.unmatched_pairs);
        let _ = writeln!(
            text,
            "\n### {title}: server starts the client did not play\n"
        );
        let _ = writeln!(text, "| Count | Layer | Server | Client then |");
        let _ = writeln!(text, "|---|---|---|---|");
        pair_rows(text, &score.unplayed_pairs);
        let _ = writeln!(text);
    }
}

/// The rows of `play` for the client check.
fn play_rows(play: &Play) -> Vec<PlayRow> {
    play.records
        .iter()
        .map(|record| PlayRow {
            counter: record.counter,
            weapon: record.weapon_item.clone().unwrap_or_default(),
            client_ms: record.client_ms,
            client_body: record.client_body,
        })
        .collect()
}

/// The client's own record of each counter, and whether it is traced
/// ([`client_check`]: traced from `client_layers`, else inferred from the plays and take-overs).
fn client_records(play: &Play, comparison: &Comparison) -> (HashMap<u16, KnownLayers>, bool) {
    let traced: HashMap<u16, KnownLayers> = play
        .records
        .iter()
        .filter_map(|record| {
            let layers = record.client_layers.as_ref()?;
            let mut known = [KnownLayer::default(); LAYER_COUNT];
            for (slot, [state, started, sequence]) in known.iter_mut().zip(layers) {
                *slot = KnownLayer::whole(LayerRecord {
                    state: i32::try_from(*state).ok()?,
                    started: u16::try_from(*started).ok()?,
                    sequence: i32::try_from(*sequence).ok()?,
                });
            }
            Some((record.counter, known))
        })
        .collect();
    if !traced.is_empty() {
        return (traced, true);
    }
    // The take-overs: from the record after the one the client took, its record holds the live
    // sim's layers until its own plays change them. They are the live sim's choice, not the
    // client's own: a client of the replayed server would hold that server's state there, and
    // after a take-over the client simulates its newer records from the state it took. So the
    // body layer is not known from the record after a take-over to the client's next own play
    // (an upper layer is known only at the record of its own play). Observed (`play-20261206c`): the client's own `Sprint_Start` (2793) at
    // records 428 and 1864 ran 40 and 41 records to its own `Sprint` (3049); after its own
    // `Sprint_Start` at records 477, 539 and 651 it took the live sim's `Sprint` 12 or 13 records
    // later (records 489, 552 and 663) and held it to its next own play, 33, 32 and 11 records
    // that compared a replayed server with the live sim, not with the client. The same holds
    // for the started counter the live sim gave a layer on a sequence change inside state 30
    // (records 3416 and 11633 of `play-20261206c` and `play-20261204`): the client took it
    // (records 3419 and 11637) and a replayed server is another server whose counter the
    // client never saw.
    let mut taken: BTreeSet<u16> = play
        .takes
        .iter()
        .filter_map(|take| comparison.counter_at(take.client_ms))
        .map(|counter| counter.wrapping_add(1))
        .collect();
    // An own body play after a take-over in a record that repeats the input of the record
    // before comes from the state the client took, not from a new input. Observed (client
    // `FUN_146083e80`, the take-over's layer apply, slot `0x100` of the script instance, called by
    // `FUN_142a2cbc0` with its replay flag set): for each layer it starts the taken sequence at
    // the live sim's sequence time (`+0xc` x 30.0, `FUN_14608d770`) or sets that time on the
    // playing one (`+0x24`), and moves the layer's clock (`+0x228`, microseconds) back by the
    // records from the live sim's started counter times the frame time, and keeps that counter
    // (`+0x220`). So the end of a taken fragment, and what its end starts, comes at the live
    // sim's time. Observed (`play-20261204`): the live sim started `Sprint_Start` (1872) at
    // record 3373 and its `Sprint` (1666) at 3414; the client took the `Sprint_Start` at 3394
    // and played its own `Sprint` at 3414 with no new input. Such a play is not the client's own
    // timing: it is left out as the take-over is, up to the next own play with a new input.
    let input_of = |counter: u16| {
        play.records
            .iter()
            .find(|record| record.counter == counter)
            .map(|record| (&record.words, record.mask, &record.stick, record.action))
    };
    let repeats_input = |counter: u16| {
        input_of(counter).is_some_and(|own| input_of(counter.wrapping_sub(1)) == Some(own))
    };
    let mut own_body_plays = comparison.client.get(&0).cloned().unwrap_or_default();
    own_body_plays.sort_by_key(|(at, _)| *at);
    let mut body_plays: LayerEvents = Vec::new();
    for (at, sequence) in own_body_plays {
        let newest_known = body_plays.last().map(|(known, _)| *known);
        let after_take = taken
            .range(..=at)
            .next_back()
            .is_some_and(|took| newest_known.is_none_or(|known| *took > known));
        if after_take && repeats_input(at) {
            taken.insert(at);
        } else {
            body_plays.push((at, sequence));
        }
    }
    let own = |layer: u8, counter: u16| {
        comparison.client.get(&layer).and_then(|events| {
            events
                .iter()
                .rev()
                .find(|(at, _)| *at == counter)
                .and_then(|(_, sequence)| i32::try_from(*sequence).ok())
        })
    };
    let mut records = HashMap::new();
    for record in &play.records {
        let counter = record.counter;
        let mut known = [KnownLayer::default(); LAYER_COUNT];
        // The body layer always plays: its newest own play, unless a take-over came after it.
        let newest_play = body_plays
            .iter()
            .filter(|(at, _)| *at <= counter)
            .max_by_key(|(at, _)| *at);
        let newest_take = taken.range(..=counter).next_back();
        known[0] = match newest_play {
            Some((played, sequence)) if newest_take.is_none_or(|took| took <= played) => {
                i32::try_from(*sequence).map_or(KnownLayer::default(), KnownLayer::sequence_only)
            }
            _ => KnownLayer::default(),
        };
        for (layer, slot) in (1..).zip(known.iter_mut().skip(1)) {
            if let Some(sequence) = own(layer, counter) {
                *slot = KnownLayer::sequence_only(sequence);
            }
        }
        records.insert(counter, known);
    }
    (records, false)
}

/// The layer changes of one own state, from the `[state, started, sequence]` of each layer.
fn wire_layers(layer: impl Fn(usize) -> Option<WireLayer>) -> [Option<WireLayer>; LAYER_COUNT] {
    std::array::from_fn(layer)
}

/// The live sim's own states checked as the client checks them: one own state for each record
/// (Inferred: the live sim numbered each own state with its newest record, one record a tick;
/// its state numbers are not in its log), the layers it sent from the newest record read before
/// them, and its body of each record (its ground state is not logged).
fn live_client_check(
    play: &Play,
    rows: &[PlayRow],
    client: &HashMap<u16, KnownLayers>,
) -> ClientCheck {
    let mut by_time: Vec<(u64, u16)> = play
        .records
        .iter()
        .map(|record| (record.server_ms, record.counter))
        .collect();
    by_time.sort_unstable();
    let changes: Vec<(u16, [Option<WireLayer>; LAYER_COUNT])> = play
        .sent
        .iter()
        .map(|sent| {
            let index = by_time.partition_point(|(at, _)| *at <= sent.server_ms);
            let after = index.checked_sub(1).map_or(0, |index| by_time[index].1);
            let layers = wire_layers(|layer| {
                let [state, started, sequence] = *sent.layers.get(&layer.to_string())?;
                Some((
                    state,
                    started.and_then(|started| u16::try_from(started).ok()),
                    sequence,
                ))
            });
            (after, layers)
        })
        .collect();
    let numbers: Vec<u16> = play.records.iter().map(|record| record.counter).collect();
    let bodies: HashMap<u16, ([f32; 3], Option<bool>)> = play
        .records
        .iter()
        .filter_map(|record| Some((record.counter, (record.body?, None))))
        .collect();
    client_check::check(
        rows,
        client,
        &ServerSide {
            numbers: &numbers,
            changes: &changes,
            bodies: &bodies,
        },
    )
}

/// This build's own states checked as the client checks them: each own state number it sent,
/// the layers of its slayer states by number, and its body of each number.
fn replay_client_check(
    (sent, state_bodies): (&[SentState], &[StateBodyRow]),
    rows: &[PlayRow],
    client: &HashMap<u16, KnownLayers>,
) -> ClientCheck {
    let changes: Vec<(u16, [Option<WireLayer>; LAYER_COUNT])> = sent
        .iter()
        .map(|state| {
            let layers = wire_layers(|layer| state.layer(u8::try_from(layer).ok()?));
            (state.number, layers)
        })
        .collect();
    let numbers: Vec<u16> = state_bodies.iter().map(|(number, ..)| *number).collect();
    let bodies: HashMap<u16, ([f32; 3], Option<bool>)> = state_bodies
        .iter()
        .map(|(number, Position { x, y, z }, grounded)| (*number, ([*x, *y, *z], Some(*grounded))))
        .collect();
    client_check::check(
        rows,
        client,
        &ServerSide {
            numbers: &numbers,
            changes: &changes,
            bodies: &bodies,
        },
    )
}

/// Appends the distance of this build's own state bodies from the live sim's body of the same
/// record (the `body` of its `input record` line: the server's body, not the client's) and the
/// records after which the replay moved its body to the live sim's (`anchors`). It shows how
/// closely the replay follows the live sim; the client's pull-ins are in the client check.
fn body_distance_section(text: &mut String, play: &Play, bodies: &[StateBodyRow], anchors: &[u16]) {
    let by_number: HashMap<u16, Position> = bodies
        .iter()
        .map(|(number, position, _)| (*number, *position))
        .collect();
    let mut plane: Vec<f32> = play
        .records
        .iter()
        .filter_map(|record| {
            let [x, y, _] = record.body?;
            let now = by_number.get(&record.counter)?;
            Some((now.x - x).hypot(now.y - y))
        })
        .collect();
    let _ = writeln!(text, "## Body distance from the live sim's body\n");
    let _ = writeln!(
        text,
        "The replay moved its body to the live sim's {} times (more than {} m apart as a \
         packet came: mob hits it does not have, or another speed of this build).\n",
        anchors.len(),
        ANCHOR_FROM_M
    );
    if plane.is_empty() {
        let _ = writeln!(text, "No live sim body in this play.\n");
        return;
    }
    plane.sort_by(f32::total_cmp);
    let at_share = |share: f64| -> f32 {
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            clippy::cast_precision_loss
        )]
        let index = (((plane.len() - 1) as f64) * share).round() as usize;
        plane[index.min(plane.len() - 1)]
    };
    let _ = writeln!(
        text,
        "| Records | Median on the plane (m) | P90 (m) | Max (m) |\n|---|---|---|---|\n| {} | {:.3} | {:.3} | {:.3} |\n",
        plane.len(),
        at_share(MEDIAN),
        at_share(P90),
        plane[plane.len() - 1],
    );
}

/// Appends the client's own take-overs of the live play (`REPL` lines in `play.takes`) a minute,
/// by weapon.
fn takeovers_section(text: &mut String, play: &Play, rows: &[PlayRow]) {
    let minutes = client_check::weapon_minutes(rows);
    let mut by_client: Vec<(u64, &str)> = rows
        .iter()
        .filter_map(|row| Some((row.client_ms?, row.weapon.as_str())))
        .collect();
    by_client.sort_unstable_by_key(|(at, _)| *at);
    let mut takes_by_weapon: BTreeMap<String, usize> = BTreeMap::new();
    for take in &play.takes {
        let index = by_client.partition_point(|(at, _)| *at <= take.client_ms);
        let weapon = index.checked_sub(1).map_or("", |index| by_client[index].1);
        *takes_by_weapon.entry(weapon.to_owned()).or_default() += 1;
    }
    let _ = writeln!(
        text,
        "## The live play's own take-overs (client trace `REPL`) a minute by weapon\n"
    );
    let _ = writeln!(text, "| Weapon | Minutes | Take-overs | Take-overs / min |");
    let _ = writeln!(text, "|---|---|---|---|");
    let weapons: std::collections::BTreeSet<&String> =
        minutes.keys().chain(takes_by_weapon.keys()).collect();
    for weapon in weapons {
        let weapon_minutes = minutes.get(weapon).copied().unwrap_or_default();
        let takes = takes_by_weapon.get(weapon).copied().unwrap_or_default();
        #[allow(clippy::cast_precision_loss)]
        let rate = if weapon_minutes > 0.0 {
            takes as f64 / weapon_minutes
        } else {
            0.0
        };
        let _ = writeln!(
            text,
            "| {weapon} | {weapon_minutes:.2} | {takes} | {rate:.1} |"
        );
    }
    let _ = writeln!(text);
}

/// Appends what the replay cannot show.
fn limits_section(text: &mut String) {
    let _ = writeln!(
        text,
        "\n## What the replay cannot show\n\n\
         - The client's answer to a changed server: after a take-over the client simulates its \
         newer records again from the server's state; the replay holds the records as the live \
         client made them. A take-over run counts once for that reason.\n\
         - The Unknown parts of the client's check (`nw_sim_core::take_over`): its predicted \
         components, bit 13 of the state's `+0x450`, the state slots `0x1f8`, `0x200`, `0x210`, \
         the player script's answers to events `0x336fb11c` and `0xedf9a8c5`, and the script \
         constants of the exceptions listed above.\n\
         - Without `OWN layers=` in the trace: the client's states, started counters and the \
         ends of its upper layers.\n\
         - The phase of the live sim's ticks against the records, and the input history the \
         client sent again in each packet (the play holds each record once).\n\
         - The client's speed parts and ground state (the rest test of the pull-in) and its \
         missed server states.\n"
    );
}

/// Appends how closely this build's starts follow the live sim's, per layer: the live starts
/// it made too within [`MATCH_RECORDS`] records, and its own starts the live sim did not make.
/// The replay holds what the live sim knew of the play (its records, the character); where the
/// two builds agree in code, a gap here is one of the replay, not of this build.
fn fidelity(
    text: &mut String,
    live: &HashMap<u8, LayerEvents>,
    replayed: &HashMap<u8, LayerEvents>,
) {
    let empty = Vec::new();
    let starts = |events: &LayerEvents| -> Vec<(u16, i64)> {
        events
            .iter()
            .copied()
            .filter(|(_, sequence)| *sequence != NO_SEQUENCE)
            .collect()
    };
    let found = |events: &[(u16, i64)], (counter, sequence): (u16, i64)| {
        events.iter().any(|(at, own)| {
            *own == sequence && i32::from(*at).abs_diff(i32::from(counter)) <= MATCH_RECORDS
        })
    };
    let _ = writeln!(text, "## The replay against the live sim\n");
    let _ = writeln!(
        text,
        "| Layer | Live starts | Also in the replay | Replay starts | Also live |"
    );
    let _ = writeln!(text, "|---|---|---|---|---|");
    for layer in COMPARED_LAYERS {
        let live_starts = starts(live.get(&layer).unwrap_or(&empty));
        let replay_starts = starts(replayed.get(&layer).unwrap_or(&empty));
        let kept = live_starts
            .iter()
            .filter(|start| found(&replay_starts, **start))
            .count();
        let also = replay_starts
            .iter()
            .filter(|start| found(&live_starts, **start))
            .count();
        let _ = writeln!(
            text,
            "| {layer} | {} | {kept} | {} | {also} |",
            live_starts.len(),
            replay_starts.len()
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A play of four records 33 ms apart (client times 1,000 to 1,099 ms), the second with no
    /// view (an aim-held record of a log before 2026-12-04), with `plays`, `takes` and `sent`.
    fn play(plays: &str, takes: &str, sent: &str) -> Play {
        let record = |counter: u16, view: bool| {
            let view = if view {
                r#""view_yaw": 1.5, "view_pitch": 0.25, "camera": [1.0, 2.0, 3.0],"#
            } else {
                ""
            };
            format!(
                r#"{{"counter": {counter}, "server_ms": {server}, "client_ms": {client}, "frame_s": 0.033,
                "words": [], "mask": 0, "stick": [128, 128, 128, 128], {view}
                "weapon_item": "2hBowLostT2", "weapon_drawn": true}}"#,
                server = 10_000 + u64::from(counter) * 33,
                client = 1_000 + u64::from(counter - 10) * 33,
            )
        };
        let records = [
            record(10, true),
            record(11, false),
            record(12, true),
            record(13, true),
        ];
        serde_json::from_str(&format!(
            r#"{{"records": [{}], "plays": [{plays}], "takes": [{takes}], "sent": [{sent}]}}"#,
            records.join(",")
        ))
        .expect("a play")
    }

    #[test]
    fn a_record_with_no_view_keeps_the_newest_view_and_camera() {
        let records = replay_records(&play("", "", ""));
        assert_eq!(records[1].view, Some([1.5, 0.25]));
        assert_eq!(records[1].camera, Some([1.0, 2.0, 3.0]));
        assert_eq!(records[1].counter, 11);
    }

    #[test]
    fn a_client_play_maps_to_its_record_and_a_replay_after_a_take_is_left_out() {
        // 1,040 ms: 7 ms after record 11's client time, so record 11; 1,090 ms: 24 ms after
        // record 12's, so the next record; 1,068 ms: 2 ms after the take at 1,066 ms.
        let comparison = Comparison::of(&play(
            r#"{"client_ms": 1040, "layer": 0, "sequence": 5},
               {"client_ms": 1090, "layer": 0, "sequence": 6},
               {"client_ms": 1068, "layer": 0, "sequence": 7}"#,
            r#"{"client_ms": 1066}"#,
            "",
        ));
        assert_eq!(comparison.client.get(&0), Some(&vec![(11, 5), (13, 6)]));
        assert_eq!(comparison.weapon_at(12), "2hBowLostT2");
    }

    #[test]
    fn a_server_start_matches_a_client_start_within_one_record() {
        let comparison = Comparison::of(&play(
            r#"{"client_ms": 1040, "layer": 1, "sequence": 5}"#,
            "",
            "",
        ));
        let sent = HashMap::from([(1, vec![(12, 5), (13, 9)])]);
        let score = comparison.score(&sent);
        let key = (1, "2hBowLostT2".to_owned());
        assert_eq!(score.client_starts.get(&key), Some(&1));
        assert_eq!(score.unmatched.get(&key), None, "matched one record later");
        assert_eq!(score.server_starts.get(&key), Some(&2));
        assert_eq!(score.unplayed.get(&key), Some(&1), "9 was never played");
        assert_eq!(score.total(), 1);
    }

    #[test]
    fn a_live_state_applies_from_its_start_or_the_newest_record_read() {
        // Wire sequences: the client's number plus one; 0 is none.
        let events = live_events(&play(
            "",
            "",
            r#"{"server_ms": 10380, "layers": {"0": [27, 11, 3346]}},
               {"server_ms": 10400, "layers": {"1": [null, null, 0]}}"#,
        ));
        assert_eq!(events.get(&0), Some(&vec![(11, 3345)]));
        assert_eq!(events.get(&1), Some(&vec![(12, NO_SEQUENCE)]));
    }

    #[test]
    fn the_client_records_are_inferred_from_own_plays_when_not_traced() {
        // A play of layer 0 at record 11, of layer 1 at record 12; a take-over 17 ms after
        // record 11's time (so record 12's), whose layers the client holds from record 13: the
        // live sim's, not the client's own.
        let play = play(
            r#"{"client_ms": 1040, "layer": 0, "sequence": 5},
               {"client_ms": 1068, "layer": 1, "sequence": 9}"#,
            r#"{"client_ms": 1050, "all": true, "layers": [
                {"layer": 0, "state": 25, "started": 12, "sequence": 3049},
                {"layer": 1, "state": 44, "started": 1, "sequence": -1}]}"#,
            "",
        );
        let comparison = Comparison::of(&play);
        let (records, traced) = client_records(&play, &comparison);
        assert!(!traced);
        assert!(
            records[&10]
                .iter()
                .all(|layer| *layer == KnownLayer::default())
        );
        assert_eq!(records[&11][0], KnownLayer::sequence_only(5));
        assert_eq!(records[&12][0], KnownLayer::sequence_only(5));
        assert_eq!(records[&12][1], KnownLayer::sequence_only(9));
        assert!(
            records[&13]
                .iter()
                .all(|layer| *layer == KnownLayer::default()),
            "the live sim's layers"
        );
    }

    #[test]
    fn the_body_layer_is_known_again_from_the_next_own_play_after_a_take_over() {
        // `play-20261206c` records 477 to 535 in small: the client's own play at record 11, a
        // take-over at record 12, its next own play at record 13 (50 ms after the take-over,
        // not its replay) with a new input (the stop of `Nav_Stop`).
        let mut play = play(
            r#"{"client_ms": 1040, "layer": 0, "sequence": 2793},
               {"client_ms": 1100, "layer": 0, "sequence": 1404}"#,
            r#"{"client_ms": 1050, "all": true, "layers": [
                {"layer": 0, "state": 25, "started": 12, "sequence": 3049}]}"#,
            "",
        );
        play.records[3].mask = 1;
        let comparison = Comparison::of(&play);
        let (records, _) = client_records(&play, &comparison);
        assert_eq!(records[&12][0], KnownLayer::sequence_only(2793));
        assert_eq!(records[&13][0], KnownLayer::sequence_only(1404));
    }

    #[test]
    fn an_own_play_with_no_new_input_after_a_take_over_is_the_live_sims_timing() {
        // `play-20261204` records 3373 to 3414 in small: the client took the live sim's
        // `Sprint_Start` (1872) at record 12 and played its own `Sprint` (1666) at record 13
        // with the input of record 12: the end of the fragment it took.
        let play = play(
            r#"{"client_ms": 1040, "layer": 0, "sequence": 1529},
               {"client_ms": 1100, "layer": 0, "sequence": 1666}"#,
            r#"{"client_ms": 1050, "all": true, "layers": [
                {"layer": 0, "state": 26, "started": 1, "sequence": 1872}]}"#,
            "",
        );
        let comparison = Comparison::of(&play);
        let (records, _) = client_records(&play, &comparison);
        assert_eq!(records[&12][0], KnownLayer::sequence_only(1529));
        assert_eq!(records[&13][0], KnownLayer::default());
    }

    #[test]
    fn traced_client_layers_are_the_records_as_they_are() {
        let mut play = play("", "", "");
        play.records[1].client_layers =
            Some(vec![[30, 1, 1080], [44, 1, -1], [-1, 0, -1], [-1, 0, -1]]);
        let comparison = Comparison::of(&play);
        let (records, traced) = client_records(&play, &comparison);
        assert!(traced);
        assert_eq!(records.len(), 1);
        assert_eq!(records[&11][1].state, Some(44));
        assert_eq!(records[&11][2].sequence, Some(-1));
    }

    #[test]
    fn a_sent_echo_or_repeat_without_a_new_start_is_not_a_second_start() {
        let mut events = Vec::new();
        push_layer(&mut events, 10, (Some(27), Some(10), Some(3346)));
        push_layer(&mut events, 11, (Some(27), Some(10), Some(3346)));
        push_layer(&mut events, 12, (None, None, Some(3346)));
        push_layer(&mut events, 13, (None, None, Some(3346)));
        push_layer(&mut events, 14, (Some(27), Some(14), Some(3346)));
        assert_eq!(events, vec![(10, 3345), (14, 3345)]);
    }
}
