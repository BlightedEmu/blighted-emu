// SPDX-License-Identifier: AGPL-3.0-or-later
//! The client's camera and keys of each input record, for the server's own movement of the
//! player ([`nw_sim_core::TrackedBody`], movement study 2026-09-20).
//!
//! The client sends its newest record first and writes each record against the record before it
//! in the message, the newer one (`FUN_142a28f30` passes the previous record to the record writer
//! `FUN_142a26320`, which sets a mask bit only for a field that differs): a record without its
//! frame time (bit 5), view angles (bit 6) or camera point (bit 7) has the newer record's. The
//! newest record of every retail input after the spawn carries all three (41,669 records of the
//! newchar capture; the 828 without were sent before the spawn).

use nw_messages::client_input::INPUT_FRAME_S;
use nw_messages::{InputRecord, LookDir};
use nw_sim_core::{CameraView, CharacterInput, Intent, Position, TrackInput};

/// The camera, view and frame time of one record, after the fields it left out.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct RecordView {
    /// The frame time, s.
    pub frame_s: Option<f32>,
    /// The camera yaw and pitch.
    pub view: Option<LookDir>,
    /// The camera point.
    pub camera: Option<Position>,
}

impl RecordView {
    /// The frame time, s: the record's, else the client's 30 Hz input's ([`INPUT_FRAME_S`]).
    pub fn frame_s(&self) -> f32 {
        self.frame_s.unwrap_or(INPUT_FRAME_S)
    }
}

/// The view of each record of `records` (newest first, as the client sends them), each record
/// taking the fields it leaves out from the newer one.
pub fn record_views(records: &[InputRecord]) -> Vec<RecordView> {
    let mut newer = RecordView::default();
    records
        .iter()
        .map(|record| {
            newer = RecordView {
                frame_s: record.bit_5.or(newer.frame_s),
                view: record
                    .bit_6
                    .map(|[yaw, pitch]| LookDir { yaw, pitch })
                    .or(newer.view),
                camera: record
                    .bit_7
                    .map(|camera| Position {
                        x: camera.x,
                        y: camera.y,
                        z: camera.z(),
                    })
                    .or(newer.camera),
            };
            newer
        })
        .collect()
}

/// The movement input of `record` with its view `seen`; `None` without view angles (a client
/// that sends only a point: the test client, the load-test bots). A game pad's stick runs the
/// body where it points ([`Intent::toward_stick`]) unless `stick_strafes`: then the stick
/// strafes as the direction keys do, facing the camera.
pub fn track_input(
    record: &InputRecord,
    seen: RecordView,
    stick_strafes: bool,
) -> Option<TrackInput> {
    let look = seen.view?;
    let keys = record.move_keys();
    let intent = Intent {
        jump: keys.jump,
        walk_toggle: record.walk_toggle_pressed(),
        block: record.blocking(),
        dodge: record.dodging(),
        crouch_toggle: record.crouch_toggle_pressed(),
        prone_toggle: record.prone_toggle_pressed(),
        walk: record.walk_held(),
        ..Intent::of_keys(keys.forward, keys.back, keys.left, keys.right)
    }
    .with_stick(record.left_stick());
    let (intent, yaw) = if stick_strafes {
        (intent, look.yaw)
    } else {
        intent.toward_stick(look.yaw)
    };
    Some(TrackInput {
        character: CharacterInput {
            intent,
            yaw,
            dt_s: seen.frame_s(),
        },
        view: seen
            .camera
            .map(|camera| CameraView::new(camera, look.yaw, look.pitch)),
        boom_key: record.boom_key_pressed(),
        // A press or hold of the attack key acts too: the server starts the press start and the
        // charge from it, and the camera rises with the pose (live 2026-11-18: a held heavy
        // charge lifted the camera's body 1.8 m and the body stood up there for the others).
        // So does a held ability key: its ability's camera leaves the boom (live 2026-11-19,
        // log live-2026-11-19e, a spear ability held from counter 8469: the camera came in from
        // a 7.0 m boom to 1.13 m at the same height, its body stood 2.6 m above the floor, and
        // from the first movement key at 8472 the body took that height for minutes, as a floor
        // the level lacks; the slayer input came only at 8479).
        action_started: record.slayer_input().is_some() || record.ability_key().is_some() || {
            let attack = record.attack_key();
            attack.pressed || attack.held
        },
    })
}

#[cfg(test)]
mod tests {
    use nw_messages::{ClientControls, ClientKey, InputDevice, InputPosition};

    use super::*;

    const CLOSE: f32 = 1e-3;

    /// A record of a keyboard player whose keys `keys` are down in it after the keys `before`.
    fn keys_record(keys: &[ClientKey], before: &[ClientKey]) -> InputRecord {
        let rest = ClientControls::new(InputDevice::Keys);
        InputRecord::of_controls(0, &rest.clone().with_keys(keys), &rest.with_keys(before))
    }

    /// A record of a pad player whose left stick stays at `axes` (right, forward).
    fn stick_record(axes: [f32; 2]) -> InputRecord {
        let stick = ClientControls::new(InputDevice::Pad).with_stick(axes);
        InputRecord::of_controls(0, &stick, &stick)
    }

    fn camera(x: f32) -> InputPosition {
        InputPosition::from_metres(x, 850.0, 92.0).expect("finite")
    }

    #[test]
    fn an_older_record_takes_what_it_leaves_out_from_the_newer_one() {
        // Newest first: the newest record carries everything, the older one only a new camera.
        let newest = InputRecord {
            u16_after_mask: 11,
            bit_5: Some(0.05),
            bit_6: Some([2.6, 0.2]),
            bit_7: Some(camera(478.0)),
            ..InputRecord::default()
        };
        let older = InputRecord {
            u16_after_mask: 10,
            bit_7: Some(camera(477.5)),
            ..InputRecord::default()
        };
        let views = record_views(&[newest, older]);
        assert_eq!(views.len(), 2);
        assert_eq!(views[1].frame_s, Some(0.05));
        assert_eq!(
            views[1].view,
            Some(LookDir {
                yaw: 2.6,
                pitch: 0.2
            })
        );
        assert!((views[1].camera.expect("camera").x - 477.5).abs() < CLOSE);
        assert!((views[0].camera.expect("camera").x - 478.0).abs() < CLOSE);
    }

    #[test]
    fn a_record_gives_the_keys_the_view_and_the_camera() {
        // Retail running forward (clean running capture): the forward key's hold set.
        let record = keys_record(&[ClientKey::Forward], &[ClientKey::Forward]);
        let seen = RecordView {
            frame_s: None,
            view: Some(LookDir {
                yaw: 2.5,
                pitch: 0.1,
            }),
            camera: Some(Position {
                x: 1.0,
                y: 2.0,
                z: 3.0,
            }),
        };
        let input = track_input(&record, seen, false).expect("a view");
        assert_eq!(
            input.character.intent,
            Intent::of_keys(true, false, false, false)
        );
        assert!((input.character.dt_s - INPUT_FRAME_S).abs() < f32::EPSILON);
        assert!((input.character.yaw - 2.5).abs() < f32::EPSILON);
        assert!(input.view.is_some());
        assert!(!input.boom_key && !input.action_started);
        let no_camera = RecordView {
            camera: None,
            ..seen
        };
        assert_eq!(
            track_input(&record, no_camera, false).expect("a view").view,
            None
        );
        let point_only = RecordView { view: None, ..seen };
        assert_eq!(track_input(&record, point_only, false), None);
    }

    #[test]
    fn the_block_and_dodge_keys_go_to_the_character() {
        let held = [ClientKey::Block, ClientKey::Dodge];
        let record = keys_record(&held, &held);
        let seen = RecordView {
            frame_s: None,
            view: Some(LookDir {
                yaw: 0.0,
                pitch: 0.0,
            }),
            camera: None,
        };
        let intent = track_input(&record, seen, false)
            .expect("a view")
            .character
            .intent;
        assert!(intent.block && intent.dodge, "{intent:?}");
    }

    #[test]
    fn a_held_attack_key_acts_for_the_camera() {
        // Live 2026-11-18: a held heavy charge lifted the camera's body 1.8 m, and with no action
        // the body took that height.
        const ATTACK: &[ClientKey] = &[ClientKey::Attack];
        let seen = RecordView {
            frame_s: None,
            view: Some(LookDir {
                yaw: 0.0,
                pitch: 0.0,
            }),
            camera: None,
        };
        let acts = |keys: &[ClientKey], before: &[ClientKey]| {
            track_input(&keys_record(keys, before), seen, false)
                .expect("a view")
                .action_started
        };
        assert!(acts(ATTACK, ATTACK), "a held key");
        assert!(acts(ATTACK, &[]), "a press");
        assert!(!acts(&[], &[]), "no key");
    }

    #[test]
    fn a_held_ability_key_acts_for_the_camera() {
        // Live 2026-11-19 (live-2026-11-19e, counters 8469 to 8479): a held ability key brought
        // the camera in to 1.13 m with no action, and the body took the camera's height.
        let seen = RecordView {
            frame_s: None,
            view: Some(LookDir {
                yaw: 0.0,
                pitch: 0.0,
            }),
            camera: None,
        };
        for key in [
            ClientKey::Ability1,
            ClientKey::Ability2,
            ClientKey::Ability3,
        ] {
            let record = keys_record(&[key], &[]);
            assert!(record.ability_key().is_some(), "{key:?}");
            assert!(
                track_input(&record, seen, false)
                    .expect("a view")
                    .action_started,
                "{key:?}"
            );
        }
    }

    #[test]
    fn the_posture_toggles_and_the_walk_key_go_to_the_character() {
        // The walk key and the crouch and prone presses (`crouch_toggle_virtual`,
        // `prone_toggle_virtual`, which each device's press sets).
        let record = keys_record(&[ClientKey::Walk, ClientKey::Crouch, ClientKey::Prone], &[]);
        let seen = RecordView {
            frame_s: None,
            view: Some(LookDir {
                yaw: 0.0,
                pitch: 0.0,
            }),
            camera: None,
        };
        let intent = track_input(&record, seen, false)
            .expect("a view")
            .character
            .intent;
        assert!(
            intent.crouch_toggle && intent.prone_toggle && intent.walk,
            "{intent:?}"
        );
    }

    #[test]
    fn the_left_stick_moves_the_character_without_a_key() {
        // A game pad sends no direction key input: scaled byte 1 is the left stick forward.
        const STICK_FORWARD: [f32; 2] = [0.0, 1.0];
        let record = stick_record(STICK_FORWARD);
        let seen = RecordView {
            frame_s: None,
            view: Some(LookDir {
                yaw: 0.0,
                pitch: 0.0,
            }),
            camera: None,
        };
        let intent = track_input(&record, seen, false)
            .expect("a view")
            .character
            .intent;
        let [right, forward] = intent.stick.expect("a tilted stick");
        assert!(right.abs() < CLOSE && forward > 0.99, "{intent:?}");
        assert_eq!((intent.forward, intent.right), (1, 0));
    }

    #[test]
    fn a_stick_pulled_back_runs_forward_facing_the_camera_s_back() {
        // Live 2026-11-17: a controller player turned round on its own screen; the others saw
        // it walk backwards.
        const STICK_BACK: [f32; 2] = [0.0, -1.0];
        let record = stick_record(STICK_BACK);
        let seen = RecordView {
            frame_s: None,
            view: Some(LookDir {
                yaw: 0.0,
                pitch: 0.0,
            }),
            camera: None,
        };
        let character = track_input(&record, seen, false).expect("a view").character;
        assert_eq!((character.intent.forward, character.intent.right), (1, 0));
        assert!(
            (character.yaw.abs() - std::f32::consts::PI).abs() < CLOSE,
            "faces the camera's back: {}",
            character.yaw
        );
    }

    #[test]
    fn a_strafing_stick_moves_sideways_facing_the_camera() {
        const STICK_RIGHT: [f32; 2] = [1.0, 0.0];
        const CAMERA_YAW: f32 = 0.5;
        let record = stick_record(STICK_RIGHT);
        let seen = RecordView {
            frame_s: None,
            view: Some(LookDir {
                yaw: CAMERA_YAW,
                pitch: 0.0,
            }),
            camera: None,
        };
        let character = track_input(&record, seen, true).expect("a view").character;
        assert_eq!((character.intent.forward, character.intent.right), (0, 1));
        assert!(
            (character.yaw - CAMERA_YAW).abs() < CLOSE,
            "faces the camera: {}",
            character.yaw
        );
    }
}
