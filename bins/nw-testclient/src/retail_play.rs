// SPDX-License-Identifier: AGPL-3.0-or-later
//! The bots' move source: a retail client's own play, replayed. A bot that decides its moves
//! with the server's own rules (the script runner of `nw-sim-core`) agrees with the server by
//! its make and hides the server's faults (2026-12-08: the bot runs of that night proved
//! nothing about the retail client). This source sends what the real client sent, record by
//! record, in its order and with its timing, and holds what the real client did after each
//! record: its own predicted place and its own four slayer layers. The server treats the bot as
//! any player; where its own states differ from the client's, the client would take them over
//! or pull its body in, and the bot reports it ([`crate::own_state_check`]).
//!
//! The play is a folder as `sim live-replay` reads it: the play file of
//! `slayer-replay/extract.py` ([`PLAY_FILE`]: the input records the live sim logged, each with
//! the client's place and layers from the client's body trace, and the client's take-overs) and
//! the character folder ([`CHARACTER_DIR`]: the masteries, points, mapped abilities and worn
//! items the world database held).
//!
//! What the client's records hold that is not the client's own rule, and so is not compared:
//! - a layer that started before the replayed records (its start is the live play's, not one of
//!   the records the bot sends);
//! - a layer the client took over from the live server: until the client starts a new play of
//!   its own on it, the record holds the old server's state (2026-12-08: the client's `Sprint`
//!   at record 1075 of `test-20261208b` was the old server's, three records after its
//!   take-over).
//!
//! Where the bot stands: the replay starts at the bot's place; the records' cameras and the
//! client's places move by the gap between the bot's place and the client's place at the first
//! record (a move on the plane and in height; the view turns nothing). A game master teleport to
//! the client's first place makes that gap nearly nothing, so the ground is the client's.

use std::path::Path;
use std::time::Duration;

use nw_messages::InputRecord;
use nw_sim_core::Position;
use nw_sim_core::take_over::{LAYER_COUNT, LayerRecord, Layers, NO_ID};
use sim::live_replay::{Play, PlayRecord, TakeOver, read_character, read_play, replay_records};
use sim::run::RunError;
use sim::world::{ReplayCharacter, ReplayRecord};

/// The play file in a play folder.
pub const PLAY_FILE: &str = "play.json";
/// The character folder in a play folder.
pub const CHARACTER_DIR: &str = "character";

/// One layer the client played after a record, as the bot expects it of the server: its state,
/// the place of the record it started in among the window's records, and its sequence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OwnLayer {
    /// The slayer state; [`NO_ID`] for none.
    pub state: i32,
    /// The place of the record it started in, counted from the window's first record.
    pub started_at: u16,
    /// The sequence; [`NO_ID`] for none.
    pub sequence: i32,
}

impl OwnLayer {
    /// The layer record of a replay whose first record the bot sent as counter `first_counter`.
    #[must_use]
    pub const fn record(self, first_counter: u16) -> LayerRecord {
        LayerRecord {
            state: self.state,
            started: first_counter.wrapping_add(self.started_at),
            sequence: self.sequence,
        }
    }
}

/// The client's own layers after one record: each layer it played by its own rule, `None` for
/// one it did not ([module text](self)).
pub type OwnLayers = [Option<OwnLayer>; LAYER_COUNT];

/// One record of the retail client, as the bot sends it.
#[derive(Debug, Clone, PartialEq)]
pub struct TraceFrame {
    /// The record as the client sent it (its counter the client's).
    pub record: ReplayRecord,
    /// The client's time from the record before to this one; the record's frame time for the
    /// first.
    pub gap: Duration,
    /// The client's own predicted place after it; `None` when the trace has none.
    pub body: Option<Position>,
    /// The client's own layers after it; `None` when the trace has none.
    pub layers: Option<OwnLayers>,
}

impl TraceFrame {
    /// The record as the bot sends it: counter `counter`, its camera moved by `offset` (x, y,
    /// height, m).
    #[must_use]
    pub fn input(&self, counter: u16, offset: [f32; 3]) -> InputRecord {
        let record = ReplayRecord {
            counter,
            camera: self
                .record
                .camera
                .map(|[x, y, z]| [x + offset[0], y + offset[1], z + offset[2]]),
            ..self.record.clone()
        };
        record.input()
    }

    /// The client's place after the record, moved by `offset`.
    #[must_use]
    pub fn body_at(&self, offset: [f32; 3]) -> Option<Position> {
        self.body.map(|body| Position {
            x: body.x + offset[0],
            y: body.y + offset[1],
            z: body.z + offset[2],
        })
    }

    /// The layers the bot expects of the server's state of this record, sent as counter
    /// `first_counter` plus its place in the window: the client's own, `None` for one that was not.
    #[must_use]
    pub fn expected(&self, first_counter: u16) -> Option<[Option<LayerRecord>; LAYER_COUNT]> {
        self.layers
            .map(|layers| layers.map(|layer| layer.map(|layer| layer.record(first_counter))))
    }
}

/// A run of the client's records with consecutive counters: the bot sends them in one go.
#[derive(Debug, Clone, PartialEq)]
pub struct ReplayWindow {
    /// The records, in order.
    pub frames: Vec<TraceFrame>,
}

impl ReplayWindow {
    /// The window as report text: its first and last counter and the weapons in the hand.
    #[must_use]
    pub fn label(&self) -> String {
        let counter = |frame: Option<&TraceFrame>| frame.map_or(0, |frame| frame.record.counter);
        let mut weapons: Vec<&str> = Vec::new();
        for frame in &self.frames {
            let weapon = frame.record.weapon_item.as_deref().unwrap_or("no weapon");
            if weapons.last() != Some(&weapon) {
                weapons.push(weapon);
            }
        }
        format!(
            "records {}..{} ({})",
            counter(self.frames.first()),
            counter(self.frames.last()),
            weapons.join(", ")
        )
    }

    /// The client's place at its first record that has one.
    #[must_use]
    pub fn start(&self) -> Option<Position> {
        self.frames.iter().find_map(|frame| frame.body)
    }

    /// The time the client took for the whole window.
    #[must_use]
    pub fn length(&self) -> Duration {
        self.frames.iter().map(|frame| frame.gap).sum()
    }
}

/// A retail client's play: the character and the windows of its records.
#[derive(Debug, Clone, PartialEq)]
pub struct RetailPlay {
    /// The character as the world database held it.
    pub character: ReplayCharacter,
    /// The windows, in play order.
    pub windows: Vec<ReplayWindow>,
}

impl RetailPlay {
    /// The play of play folder `dir` ([module text](self)).
    ///
    /// # Errors
    ///
    /// Returns [`RunError::ReplayInput`] when the play file or the character folder does not
    /// read.
    pub fn load(dir: &Path) -> Result<Self, RunError> {
        let play = read_play(&dir.join(PLAY_FILE))?;
        let character = read_character(&dir.join(CHARACTER_DIR))?;
        Ok(Self {
            character,
            windows: windows(&play),
        })
    }
}

/// The windows of `play`: its records cut where a counter does not follow the one before.
fn windows(play: &Play) -> Vec<ReplayWindow> {
    let records = replay_records(play);
    let mut cuts: Vec<std::ops::Range<usize>> = Vec::new();
    let mut from = 0;
    for index in 1..=records.len() {
        let follows = records
            .get(index)
            .is_some_and(|record| record.counter == records[index - 1].counter.wrapping_add(1));
        if !follows {
            cuts.push(from..index);
            from = index;
        }
    }
    cuts.into_iter()
        .filter(|range| !range.is_empty())
        .map(|range| ReplayWindow {
            frames: window_frames(&play.records[range.clone()], &records[range], &play.takes),
        })
        .collect()
}

/// A take-over's layers as (layer, state, started counter); every layer for one that took all
/// with no list.
fn taken_layers(take: &TakeOver) -> Vec<(usize, i64, i64)> {
    if take.layers.is_empty() && take.all {
        return (0..LAYER_COUNT).map(|layer| (layer, -1, -1)).collect();
    }
    take.layers
        .iter()
        .filter(|layer| layer.layer < LAYER_COUNT)
        .map(|layer| (layer.layer, layer.state, layer.started))
        .collect()
}

/// The frames of one window: the play's records `played` and the records `records` the world
/// reads of them (the same records, in order), with the client's take-overs `takes`.
fn window_frames(
    played: &[PlayRecord],
    records: &[ReplayRecord],
    takes: &[TakeOver],
) -> Vec<TraceFrame> {
    let Some(first_counter) = records.first().map(|record| record.counter) else {
        return Vec::new();
    };
    // The layer a take-over put in the client's record: its state and started counter (`None`
    // for one taken whole with no list: the next state the record holds is the server's).
    let mut taken: [Option<Option<(i64, i64)>>; LAYER_COUNT] = [None; LAYER_COUNT];
    let mut before_ms: Option<u64> = None;
    let mut frames = Vec::with_capacity(records.len());
    for (index, (play, record)) in played.iter().zip(records).enumerate() {
        if let Some(now_ms) = play.client_ms {
            for take in takes.iter().filter(|take| {
                take.client_ms <= now_ms && before_ms.is_none_or(|before| take.client_ms > before)
            }) {
                for (layer, state, started) in taken_layers(take) {
                    taken[layer] = Some((state >= 0 || started >= 0).then_some((state, started)));
                }
            }
        }
        let gap = match (before_ms, play.client_ms) {
            (Some(before), Some(now)) => Duration::from_millis(now.saturating_sub(before)),
            _ => Duration::from_secs_f32(record.frame_s.max(0.0)),
        };
        before_ms = play.client_ms.or(before_ms);
        let place = u16::try_from(index).unwrap_or(u16::MAX);
        let layers = play.client_layers.as_ref().map(|client| {
            std::array::from_fn(|layer| {
                let [state, started, sequence] = client.get(layer).copied()?;
                if let Some(held) = taken[layer] {
                    let server_still = held.is_none_or(|server| server == (state, started));
                    if server_still {
                        // The first record after a whole take holds the server's layer.
                        taken[layer] = Some(Some((state, started)));
                        return None;
                    }
                    taken[layer] = None;
                }
                own_layer((state, started, sequence), first_counter, place)
            })
        });
        frames.push(TraceFrame {
            record: record.clone(),
            gap,
            body: play.client_body.map(|[x, y, z]| Position { x, y, z }),
            layers,
        });
    }
    frames
}

/// The client's own layer of `(state, started, sequence)` in the record at `place` of a window
/// whose first record has counter `first_counter`; `None` for a layer that started before the
/// window.
fn own_layer(
    (state, started, sequence): (i64, i64, i64),
    first_counter: u16,
    place: u16,
) -> Option<OwnLayer> {
    let started_at = u16::try_from(started).ok()?.wrapping_sub(first_counter);
    (started_at <= place).then(|| OwnLayer {
        state: i32::try_from(state).unwrap_or(NO_ID),
        started_at,
        sequence: i32::try_from(sequence).unwrap_or(NO_ID),
    })
}

/// The layers of a server's state with the layers `expected` the bot holds of the client put
/// over them: a layer the bot expects nothing of is the server's own, so only the client's own
/// layers are compared.
#[must_use]
pub fn with_server(expected: &[Option<LayerRecord>; LAYER_COUNT], server: &Layers) -> Layers {
    std::array::from_fn(|layer| expected[layer].unwrap_or(server[layer]))
}

/// The gap (x, y, height, m) from the client's place `client` to the bot's place `bot`.
#[must_use]
pub fn offset_of(client: Position, bot: Position) -> [f32; 3] {
    [bot.x - client.x, bot.y - client.y, bot.z - client.z]
}

/// Sample plays of the tests of this crate.
#[cfg(test)]
pub(crate) mod samples {
    use super::{Play, ReplayWindow, windows};

    /// The first record counter of a sample play.
    pub(crate) const FIRST: u16 = 500;
    /// The client's time between two records of a sample play, ms.
    pub(crate) const FRAME_MS: u64 = 33;
    /// The client's time of the first record of a sample play, ms.
    pub(crate) const START_MS: u64 = 1_000_000;

    /// A play file text of records `FIRST..FIRST + layers.len()` (one counter skipped after the
    /// record at `gap_after`) whose client layers are `layers` (layer 0 only; the others empty),
    /// each record with the client at (1, 2, 3), with take-overs `takes` (client ms, layer 0's
    /// state and started).
    pub(crate) fn play_text(
        layers: &[[i64; 3]],
        gap_after: Option<usize>,
        takes: &[(u64, i64, i64)],
    ) -> String {
        let mut records = Vec::new();
        for (index, layer) in layers.iter().enumerate() {
            let skip = u16::from(gap_after.is_some_and(|after| index > after));
            let counter = FIRST + u16::try_from(index).expect("small") + skip;
            let client_ms = START_MS + FRAME_MS * index as u64;
            records.push(format!(
                r#"{{"counter":{counter},"server_ms":{client_ms},"client_ms":{client_ms},"frame_s":0.0333,"words":[0,0,0,0,0,0,0,0,0,0],"mask":0,"stick":[128,128,128,128],"view_yaw":0.5,"view_pitch":0.2,"camera":[10.0,20.0,30.0],"weapon_item":"2hGreatSwordT3","weapon_drawn":true,"client_body":[1.0,2.0,3.0],"client_layers":[[{},{},{}],[44,1,-1],[-1,0,-1],[-1,0,-1]]}}"#,
                layer[0], layer[1], layer[2]
            ));
        }
        let takes: Vec<String> = takes
            .iter()
            .map(|(at, state, started)| {
                format!(
                    r#"{{"client_ms":{at},"all":false,"layers":[{{"layer":0,"state":{state},"started":{started},"sequence":7}}]}}"#
                )
            })
            .collect();
        format!(
            r#"{{"records":[{}],"plays":[],"takes":[{}],"sent":[]}}"#,
            records.join(","),
            takes.join(",")
        )
    }

    /// The play of play file text `text`.
    pub(crate) fn play_of(text: &str) -> Play {
        serde_json::from_str(text).expect("play")
    }

    /// The windows of the sample play of [`play_text`].
    pub(crate) fn sample_windows(
        layers: &[[i64; 3]],
        gap_after: Option<usize>,
        takes: &[(u64, i64, i64)],
    ) -> Vec<ReplayWindow> {
        windows(&play_of(&play_text(layers, gap_after, takes)))
    }
}

#[cfg(test)]
mod tests {
    use super::samples::{FIRST, FRAME_MS, START_MS, sample_windows};
    use super::*;

    #[test]
    fn a_play_is_cut_where_a_counter_does_not_follow() {
        let layers = [[30, 1, 1080]; 6];
        let cut = sample_windows(&layers, Some(2), &[]);
        assert_eq!(
            cut.iter()
                .map(|window| window.frames.len())
                .collect::<Vec<_>>(),
            [3, 3]
        );
        assert_eq!(cut[1].frames[0].record.counter, FIRST + 4);
        assert_eq!(cut[0].label(), "records 500..502 (2hGreatSwordT3)");
    }

    #[test]
    fn a_layer_that_started_before_the_window_is_not_the_clients_own() {
        // Idle from before the window, then a dodge the client started at the third record.
        let first = i64::from(FIRST);
        let layers = [
            [30, first - 9, 1080],
            [30, first - 9, 1080],
            [6, first + 2, 4821],
            [6, first + 2, 4821],
        ];
        let window = &sample_windows(&layers, None, &[])[0];
        let own: Vec<Option<OwnLayer>> = window
            .frames
            .iter()
            .map(|frame| frame.layers.expect("layers")[0])
            .collect();
        assert_eq!(own[0], None);
        assert_eq!(own[1], None);
        let dodge = OwnLayer {
            state: 6,
            started_at: 2,
            sequence: 4821,
        };
        assert_eq!(own[2], Some(dodge));
        assert_eq!(own[3], Some(dodge));
        // The upper layer's rest from the spawn (started 1) is before the window too.
        assert_eq!(window.frames[2].layers.expect("layers")[1], None);
        // Sent from counter 7000, the dodge started at counter 7002.
        let expected = window.frames[3].expected(7000).expect("layers");
        assert_eq!(
            expected[0],
            Some(LayerRecord {
                state: 6,
                started: 7002,
                sequence: 4821
            })
        );
    }

    #[test]
    fn a_layer_taken_from_the_live_server_is_not_compared_until_the_clients_next_own_start() {
        let first = i64::from(FIRST);
        // Record 1: the client's own sprint start; a take-over at record 2 put the live
        // server's sprint (started at record 1's counter + 1) in; record 4: the client's own
        // stop.
        let layers = [
            [30, first, 1080],
            [25, first + 1, 2793],
            [25, first + 2, 3049],
            [25, first + 2, 3049],
            [27, first + 4, 1500],
        ];
        let take_ms = START_MS + 2 * FRAME_MS;
        let window = &sample_windows(&layers, None, &[(take_ms, 25, first + 2)])[0];
        let own: Vec<bool> = window
            .frames
            .iter()
            .map(|frame| frame.layers.expect("layers")[0].is_some())
            .collect();
        assert_eq!(own, [true, true, false, false, true]);
    }

    #[test]
    fn a_frame_sends_its_record_with_the_bots_counter_and_its_camera_moved() {
        let layers = [[30, i64::from(FIRST), 1080]; 2];
        let window = &sample_windows(&layers, None, &[])[0];
        let frame = &window.frames[1];
        assert_eq!(frame.gap, Duration::from_millis(FRAME_MS));
        let offset = [100.0, -50.0, 2.0];
        let record = frame.input(9, offset);
        assert_eq!(record.u16_after_mask, 9);
        let camera = record.bit_7.expect("camera");
        assert!((camera.x - 110.0).abs() < 0.01 && (camera.y + 30.0).abs() < 0.01);
        assert_eq!(record.bit_6, Some([0.5, 0.2]));
        let body = frame.body_at(offset).expect("body");
        assert!((body.x - 101.0).abs() < f32::EPSILON && (body.z - 5.0).abs() < f32::EPSILON);
    }

    #[test]
    fn only_the_clients_own_layers_are_compared() {
        let server = [LayerRecord {
            state: 9,
            started: 3,
            sequence: 4,
        }; LAYER_COUNT];
        let own = LayerRecord {
            state: 30,
            started: 2,
            sequence: 1080,
        };
        let merged = with_server(&[Some(own), None, None, None], &server);
        assert_eq!(merged[0], own);
        assert_eq!(merged[1..], server[1..]);
    }
}
