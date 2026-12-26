// SPDX-License-Identifier: AGPL-3.0-or-later
//! Replay one input per tick through the sim's Slayer and movement code.
//!
//! With NW_CONTENT_DIR set to the content root, run the two built-in routes with
//! cargo test -p sim --lib --features local-data movement_replay:: -- --ignored --skip replay_ --test-threads=1
//! The file-driven cases below take whitespace-delimited records from a local file.
//! NW_MOVEMENT_TRACE=1 prints input, support and Slayer details with --nocapture.

use nw_sim_core::slayer_script::layers::Layer;

use super::*;

fn fragment<'a>(world: &'a SimWorld, play: &Layer) -> &'a str {
    play.sequence
        .and_then(|sequence| world.combat.data.player_slayer().fragment_name(sequence))
        .unwrap_or_default()
}

fn installed_tutorial() -> SimWorld {
    installed_movement_world("ftue_v2")
}

fn installed_movement_world(level_name: &str) -> SimWorld {
    movement_world_factory(level_name)()
}

// Keep the level data across routes, but give each one fresh players,
// action state and simulation clocks.
fn movement_world_factory(level_name: &str) -> impl Fn() -> SimWorld {
    // Loading the full combat and script tables dominates replay time.
    // Only the read-only installation is shared. world_ground below creates
    // fresh entity states so a door opened on one route stays local to it.
    static TUTORIAL: std::sync::OnceLock<crate::run::LoadedLevel> = std::sync::OnceLock::new();
    static OPEN_WORLD: std::sync::OnceLock<crate::run::LoadedLevel> = std::sync::OnceLock::new();
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut cfg = crate::config::load_sim_config(&root.join("config/sim.toml")).unwrap();
    cfg.client_build_config = root.join(&cfg.client_build_config);
    cfg.level = level_name.into();
    let cache = match level_name {
        "ftue_v2" => &TUTORIAL,
        "newworld_vitaeeterna" => &OPEN_WORLD,
        _ => panic!("no replay installation for {level_name}"),
    };
    let level = cache.get_or_init(|| {
        // Cargo starts tests in the crate directory. Resolve the remote
        // config sets from the repository without changing the process cwd.
        let folder = std::env::temp_dir().join(format!("sim-replay-{}", Uuid::new_v4()));
        std::fs::create_dir(&folder).unwrap();
        cfg.edge_config = crate::gameplay::tests::committed_edge_config(
            &folder,
            &crate::gameplay::tests::AS_COMMITTED,
        );
        let result = crate::run::load_level(&cfg, &nw_content::layout::content_dir());
        std::fs::remove_file(&cfg.edge_config).unwrap();
        std::fs::remove_dir(folder).unwrap();
        result.expect("load replay level")
    });
    let mut settings = settings(MANY, MAX_PLAYERS);
    settings.own_state_lead = 0;
    if level_name == "ftue_v2" {
        settings.level = TUTORIAL_LEVEL;
    } else {
        settings.limits = cfg.move_limits().unwrap();
    }
    settings.ocean_level_m = 20.0;
    let combat = cfg.combat_settings(
        level.combat.clone(),
        Arc::from([]),
        level.mob_ai.clone(),
        level.scripts.clone(),
    );
    move || {
        let ground = level.world_ground(false);
        let mut world = SimWorld::new(
            settings,
            WorldIds::random(0).unwrap(),
            ground.ground,
            slot("tut-1"),
            combat.clone(),
            level.content.clone(),
        );
        world.set_mob_ground(ground.mob_ground);
        world.set_entity_states(ground.entity_states, ground.stated_ground);
        world.set_table(&table(&["tut-1"])).unwrap();
        world
    }
}

#[test]
#[ignore = "requires NW_CONTENT_DIR with the FTUE level"]
fn running_jump_tracks_air_speed_with_held_and_released_keys() {
    let mut world = installed_tutorial();
    world.ground = Arc::new(FlatGround(50.0));
    let mut admit = admit_at(1, 711.86, true);
    admit.position = Point {
        x: 711.86,
        y: 373.76,
        z: 50.0,
    };
    world.admit(&admit, NOW, SERVER_TIME).unwrap();
    let entity = world.player_by_number(1).unwrap();
    let mut gear = gear::tests::starter_gear().unwrap();
    gear.wear_new(
        world.content.kits.item("2hBowCastT5").unwrap(),
        nw_messages::paperdoll::slot::MAIN_HAND_OPTION_1,
    )
    .unwrap();
    gear.draw(0, NOW, 0);
    world.world.get_mut::<Player>(entity).unwrap().gear = Some(gear);
    let mut before = standing();
    let mut air = false;
    let mut landings = Vec::new();
    let mut sprint_land_start = None;
    let mut resumed = false;
    let mut saw_stop = false;
    for counter in 1..=180u16 {
        let mut keys = if counter < 131 { running() } else { standing() };
        if matches!(counter, 45 | 125) {
            keys.keys.push(ClientKey::Jump);
        }
        let velocity = world
            .world
            .get::<Player>(entity)
            .unwrap()
            .tracked
            .velocity();
        let mut record = camera_record(
            counter,
            body_of_first(&world),
            TUTORIAL_VIEW,
            velocity,
            &keys,
            &before,
        );
        // Use the full frame duration. Four rounded 33 ms records
        // would miss the 133 ms CanTransition marker by 1 ms.
        record.bit_5 = Some(CLIENT_FRAME_S);
        let ms = u64::from(counter) * 1000 / 30;
        world
            .move_from_input(&connection(1), &[record], NOW + ms)
            .unwrap()
            .0
            .unwrap();
        world.tick(NOW + ms, SERVER_TIME + ms).unwrap();
        let player = world.world.get::<Player>(entity).unwrap();
        let lifted = player.tracked.is_lifted();
        let [x, y] = player.tracked.velocity();
        let speed = x.hypot(y);
        if (131..=139).contains(&counter) {
            let expected = 5.5 - 5.0 * f32::from(counter - 130) / 30.0;
            assert!(
                (speed - expected).abs() < 0.05,
                "released at {counter}: {speed}"
            );
        }
        if air && !lifted {
            landings.push(counter);
        }
        for play in player.slayer.layers().iter().filter(|p| p.layer == 0) {
            if counter < 125 {
                if fragment(&world, play) == "Land_SprintV2" {
                    let start = sprint_land_start.get_or_insert((counter, play.run));
                    assert_eq!(play.run, start.1, "landing restarted at {counter}");
                    assert!((speed - 5.5).abs() < 0.05, "landing at {counter}: {speed}");
                }
                if !resumed
                    && let Some((start, _)) = sprint_land_start
                    && fragment(&world, play) == "Sprint"
                {
                    assert_eq!(counter - start, 4);
                    assert!(!lifted, "sprint resumed in the air at {counter}");
                    resumed = true;
                }
            } else {
                saw_stop |= fragment(&world, play) == "Land";
            }
        }
        if let Some(&touch) = landings.get(1)
            && counter == touch + 2
        {
            assert!(speed < 0.01, "still sliding at {counter}: {speed}");
        }
        air = lifted;
        before = keys;
    }
    assert_eq!(landings.len(), 2, "{landings:?}");
    assert!(
        sprint_land_start.is_some() && resumed && saw_stop,
        "{sprint_land_start:?} {resumed} {saw_stop}"
    );
}

#[test]
#[ignore = "requires NW_CONTENT_DIR with the FTUE level"]
fn shore_idle_states() {
    let mut world = installed_tutorial();
    let at = Position {
        x: 763.127_9,
        y: 341.634_8,
        z: 18.59,
    };
    let mut admit = admit_at(1, at.x, true);
    admit.position = Point::from(at);
    world.admit(&admit, NOW, SERVER_TIME).unwrap();
    let entity = world.player_by_number(1).unwrap();
    let mut idle_layers = None;
    let idle = standing();
    for counter in 1..=660u16 {
        let ms = u64::from(counter) * 1000 / 30;
        let pos = InputPosition::from_metres(766., 339., 20.).unwrap();
        let record = InputRecord::frame(counter, CLIENT_FRAME_S, [1.79816, 0.3], pos, &idle, &idle);
        let moved = world.move_from_input(&connection(1), &[record], NOW + ms);
        world.tick(NOW + ms, SERVER_TIME + ms).unwrap();
        let player = world.world.get::<Player>(entity).unwrap();
        assert!(matches!(moved, Some((Ok(_), _))));
        if counter > 60 {
            assert!(player.tracked.is_swimming());
            assert_eq!(player.tracked.position(), at);
            let plays = player.slayer.layers();
            assert!(
                plays
                    .iter()
                    .any(|play| play.layer == 0 && fragment(&world, play) == "Swim_Idle")
            );
            let layers: Vec<_> = plays
                .iter()
                .map(|play| {
                    (
                        play.layer,
                        play.state,
                        play.started,
                        play.sequence,
                        play.run,
                    )
                })
                .collect();
            assert_eq!(
                idle_layers.get_or_insert_with(|| layers.clone()),
                &layers,
                "unexpected layer changes at {counter}"
            );
        }
    }
    // Replay a fall into deep water and the approach to the open
    // beach. Check actual plays selected from this build's Slayer table.
    let mut seen = Vec::new();
    let forward = running();
    for counter in 661..=940u16 {
        let ms = u64::from(counter) * 1000 / 30;
        if counter == 661 || counter == 780 {
            let at = if counter == 661 {
                let [x, y, z] = tutorial_flow::tests::WATER_AT;
                Position { x, y, z }
            } else {
                Position {
                    x: 735.0549,
                    y: 350.64117,
                    z: 18.59,
                }
            };
            world.carry_out(1, vec![Order::MoveTo(at, 1.12)], NOW + ms);
        }
        let controls = if counter >= 780 { &forward } else { &idle };
        let before = if counter > 780 { &forward } else { &idle };
        let record = camera_record(
            counter,
            body_of_first(&world),
            LookDir {
                yaw: 1.12,
                pitch: 0.0,
            },
            [0.0; 2],
            controls,
            before,
        );
        world
            .move_from_input(&connection(1), &[record], NOW + ms)
            .unwrap()
            .0
            .unwrap();
        world.tick(NOW + ms, SERVER_TIME + ms).unwrap();
        let player = world.world.get::<Player>(entity).unwrap();
        if let Some(play) = player.slayer.layers().iter().find(|p| p.layer == 0)
            && seen.last().map(String::as_str) != Some(fragment(&world, play))
        {
            seen.push(fragment(&world, play).to_owned());
        }
    }
    for clip in ["Swim_DropIn", "Swim_Idle", "Swim_Nav", "Swim_Exit"] {
        assert!(
            seen.iter().any(|name| name == clip),
            "{clip} missing in {seen:?}"
        );
    }
}

/// The first observed position seeds the sim. Later positions only measure drift.
struct Frame {
    counter: u16,
    dt: f32,
    at: Position,
    view: LookDir,
    camera: Option<InputPosition>,
    support: Option<(bool, u16)>,
    controls: ClientControls,
}

impl Frame {
    fn parse(line: &str) -> Self {
        let fields: Vec<_> = line.split_whitespace().collect();
        let value = |s: &str| s.parse::<f32>().expect("numeric field");
        let (counter, xyz, dt, view, keys, camera, support) = match fields.as_slice() {
            [n, x, y, z, yaw, forward, right] => (
                n,
                [x, y, z],
                CLIENT_FRAME_S,
                [value(yaw), 0.],
                [value(forward), value(right), 0.],
                None,
                None,
            ),
            [
                n,
                dt,
                x,
                y,
                z,
                cx,
                cy,
                cz,
                yaw,
                pitch,
                forward,
                right,
                jump,
                rest @ ..,
            ] => {
                let support = match rest {
                    [] => None,
                    [on @ ("0" | "1"), gap] => {
                        Some((*on == "1", gap.parse().expect("ground distance")))
                    }
                    _ => panic!("expected an optional support bit and distance at {n}"),
                };
                (
                    n,
                    [x, y, z],
                    value(dt),
                    [value(yaw), value(pitch)],
                    [value(forward), value(right), value(jump)],
                    Some(
                        InputPosition::from_metres(value(cx), value(cy), value(cz))
                            .expect("camera"),
                    ),
                    support,
                )
            }
            _ => panic!("expected 7, 13 or 15 fields in replay row"),
        };
        assert!(dt.is_finite() && dt > 0.);
        let [forward, right, jump] = keys;
        let mut controls = standing();
        for (down, key) in [
            (forward > 0., ClientKey::Forward),
            (forward < 0., ClientKey::Back),
            (right > 0., ClientKey::Right),
            (right < 0., ClientKey::Left),
            (jump > 0., ClientKey::Jump),
        ] {
            if down {
                controls.keys.push(key);
            }
        }
        let [x, y, z] = xyz.map(|s| value(s));
        let [yaw, pitch] = view;
        Self {
            counter: counter.parse().expect("input number"),
            dt,
            at: Position { x, y, z },
            view: LookDir { yaw, pitch },
            camera,
            support,
            controls,
        }
    }

    fn input(&self, prior: Position, before: &ClientControls) -> InputRecord {
        let mut record = match self.camera {
            Some(camera) => InputRecord::frame(
                self.counter,
                self.dt,
                [self.view.yaw, self.view.pitch],
                camera,
                &self.controls,
                before,
            ),
            None => camera_record(
                self.counter,
                prior,
                self.view,
                [0.; 2],
                &self.controls,
                before,
            ),
        };
        record.bit_5 = Some(self.dt);
        if let Some((supported, gap)) = self.support {
            let flags = record.bit_0.as_mut().expect("input flags");
            *flags = (*flags & !(1 << 25)) | (u64::from(supported) << 25);
            record.bit_4 = Some(gap);
        }
        record
    }
}

#[test]
fn old_rows_leave_the_ground_sample_absent() {
    let frame = Frame::parse("1 10 20 30 0 1 0");
    let record = frame.input(frame.at, &standing());
    assert_eq!(record.bit_5, Some(CLIENT_FRAME_S));
    assert_eq!(record.bit_4, None);
    let supported = Frame::parse("2 0.05 10 20 30 11 21 31 0 0 1 0 1 1 0");
    let record = supported.input(frame.at, &frame.controls);
    assert_eq!(record.bit_5, Some(0.05));
    assert_eq!(record.bit_4, Some(0));
    assert_ne!(record.bit_0.unwrap() & (1 << 25), 0);
    assert!(record.move_keys().jump);
}

fn replay(mut world: SimWorld, frames: &[Frame], ends_swimming: Option<bool>) {
    let first = frames.first().expect("empty route");
    let mut admit = admit_at(1, first.at.x, true);
    admit.position = Point::from(first.at);
    world.admit(&admit, NOW, SERVER_TIME).unwrap();
    let entity = world.player_by_number(1).unwrap();
    let mut before = standing();
    let mut elapsed = std::time::Duration::ZERO;
    let mut expected = first.counter;
    let mut first_drift = None;
    let trace = std::env::var("NW_MOVEMENT_TRACE").as_deref() == Ok("1");
    for frame in frames {
        let counter = frame.counter;
        assert_eq!(counter, expected, "gap in route");
        expected = counter.wrapping_add(1);
        elapsed += std::time::Duration::from_secs_f32(frame.dt);
        let ms = u64::try_from(elapsed.as_millis()).unwrap();
        let prior = body_of_first(&world);
        let record = frame.input(prior, &before);
        let (result, _) = world
            .move_from_input(&connection(1), &[record], NOW + ms)
            .expect("new input");
        assert!(result.is_ok(), "rejected record {counter} {result:?}");
        world.tick(NOW + ms, SERVER_TIME + ms).unwrap();
        before = frame.controls.clone();
        let player = world.world.get::<Player>(entity).unwrap();
        let at = player.tracked.position();
        if trace {
            eprintln!(
                "input {counter} {at:?} {:?} {:?} {:?}",
                player.footing,
                player.slayer.script_tags().trace_tags(),
                player.slayer.layers()
            );
        }
        if first_drift.is_none() && at != frame.at {
            first_drift = Some(counter);
            eprintln!(
                "first drift at {counter}, expected {:?}, got {at:?}",
                frame.at
            );
        }
        if ends_swimming.is_some() {
            assert!(
                !world.ground.inside_solid(Position {
                    z: at.z + 0.91,
                    ..at
                }),
                "inside a blocker at {counter} {at:?}"
            );
            if player.tracked.is_swimming() {
                assert!(
                    (prior.x - at.x).hypot(prior.y - at.y) < 0.11,
                    "swim jump at {counter}, {prior:?} to {at:?}"
                );
            }
        }
    }
    let player = world.world.get::<Player>(entity).unwrap();
    if let Some(swimming) = ends_swimming {
        let at = player.tracked.position();
        assert!(
            (at.x - first.at.x).hypot(at.y - first.at.y) > 5.0,
            "no progress on shore route"
        );
        assert_eq!(
            player.tracked.is_swimming(),
            swimming,
            "unexpected final swim state"
        );
    } else if std::env::var("NW_JUMP_EXACT").as_deref() == Ok("1") {
        assert_eq!(first_drift, None, "first divergence from server trace");
    }
    assert!(!player.slayer.layers().is_empty(), "missing Slayer output");
}

fn read_frames(var: &str) -> Vec<Frame> {
    let source =
        std::fs::read_to_string(std::env::var_os(var).expect("missing input file path")).unwrap();
    source
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(Frame::parse)
        .collect()
}

/// Full routes begin with a stationary sample. Set NW_JUMP_EXACT=1 to require an
/// exact replay of a route from this same build. Each line contains
/// counter dt x y z camera_x camera_y camera_z yaw pitch forward right jump
/// and optionally a 0/1 support flag and a raw u16 ground distance.
#[test]
#[ignore = "requires open world content and NW_JUMP_INPUT"]
fn replay_open_world_inputs() {
    let frames = read_frames("NW_JUMP_INPUT");
    replay(
        installed_movement_world("newworld_vitaeeterna"),
        &frames,
        None,
    );
}

/// Each line contains counter x y z yaw forward right, sampled at 30 Hz.
/// NW_FTUE_RANGES selects uninterrupted swims, e.g. 1:90:swim,120:240:shore.
/// Each range includes both endpoints and starts a fresh world.
#[test]
#[ignore = "requires FTUE content, NW_FTUE_INPUT and NW_FTUE_RANGES"]
fn replay_ftue_shore_inputs() {
    let frames = read_frames("NW_FTUE_INPUT");
    let new_world = movement_world_factory("ftue_v2");
    for range in std::env::var("NW_FTUE_RANGES").unwrap().split(',') {
        let fields: Vec<_> = range.split(':').collect();
        let [start, end, arrival] = fields.as_slice() else {
            panic!("invalid range {range}")
        };
        let start = start.parse::<u16>().unwrap();
        let end = end.parse::<u16>().unwrap();
        assert!(matches!(*arrival, "swim" | "shore"));
        let index = frames
            .iter()
            .position(|row| row.counter == start)
            .expect("missing first frame");
        let count = usize::from(end.wrapping_sub(start)) + 1;
        replay(
            new_world(),
            &frames[index..index + count],
            Some(*arrival == "swim"),
        );
    }
}
