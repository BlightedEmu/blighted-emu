// SPDX-License-Identifier: AGPL-3.0-or-later
//! Connect the swept capsule to the current player's terrain and visible solids.

use crate::character::PLAYER_RADIUS_M;
use crate::movement::{Ground, Position};
use crate::reference_controller::solve_triangles;
use crate::reference_controller::support::Support;
use crate::reference_controller::{CONTACT_DISTANCE_M, MAX_SUBSTEPS};
use crate::reference_support::PLAYER_MIN_NORMAL_Z;

// An empty swept box during flight is normal. Distinguish it from a
// Ground adapter without triangle data, including outside map coverage.
// The return value of append_reference_triangles is only a body ID.
fn known_air(ground: &(impl Ground + ?Sized), from: Position, to: [f32; 3]) -> bool {
    let Some(floor) = ground.height_at(from.x, from.y) else {
        return false;
    };
    if !(floor < from.z && ground.height_at(to[0], to[1]).is_some_and(|z| z < to[2])) {
        return false;
    }
    let point = [from.x, from.y, floor];
    ground
        .reference_triangles([
            point.map(|p| p - CONTACT_DISTANCE_M),
            point.map(|p| p + CONTACT_DISTANCE_M),
        ])
        .iter()
        .any(|triangle| triangle.body.is_none())
}

/// Translate the whole capsule from the unmodified 3D request. None delegates
/// the entire step to the caller, including its usual character collision path.
pub(crate) fn move_capsule(
    ground: &(impl Ground + ?Sized),
    from: Position,
    velocity: [f32; 3],
    height: f32,
    dt: f32,
) -> Option<(Position, [f32; 3], Support)> {
    let radius = PLAYER_RADIUS_M;
    if height < 2. * radius || !height.is_finite() || dt <= 0. || !dt.is_finite() {
        return None;
    }
    let delta = velocity.map(|v| v * dt);
    if ![from.x, from.y, from.z, from.z + height]
        .into_iter()
        .chain(delta)
        .all(f32::is_finite)
    {
        return None;
    }
    let mut saw_faces = false;
    let state = solve_triangles(
        [from.x, from.y, from.z],
        velocity,
        dt,
        CONTACT_DISTANCE_M,
        MAX_SUBSTEPS,
        [[0., 0., radius], [0., 0., height - radius]],
        radius,
        0.1,
        |bounds| {
            let faces = ground.reference_triangles(bounds);
            saw_faces |= !faces.is_empty();
            faces
                .into_iter()
                .map(|triangle| triangle.vertices)
                .collect()
        },
    )?;
    // 0x141108a8f commits partial motion when the substep budget runs out.
    // Reapplying the full request here could walk through the last contact.
    // The sum of impact time and remaining time can round just past dt.
    let complete = state.elapsed.is_finite()
        && state.elapsed >= 0.
        && (state.elapsed >= dt || state.steps == MAX_SUBSTEPS);
    if !complete
        || !state
            .position
            .into_iter()
            .chain(state.velocity)
            .all(f32::is_finite)
        || (!saw_faces && !known_air(ground, from, state.position))
    {
        return None;
    }
    let support = state.support([-0., -0., -1.], 0.09, PLAYER_MIN_NORMAL_Z)?;
    if !support
        .normal
        .into_iter()
        .chain(support.velocity)
        .chain([support.distance])
        .all(f32::is_finite)
    {
        return None;
    }
    // AmongCharacters only exposes dynamic bodies through capsule_contacts.
    // Cover both the requested and resulting vertical range, since the
    // character adapter tests vertical overlap at the supplied endpoints.
    let [x, y, z] = state.position;
    let low = from.z.min(from.z + delta[2]).min(z);
    let high = from.z.max(from.z + delta[2]).max(z);
    let axis = [low + radius, high + height - radius].map(|z| Position { z, ..from });
    let reach = delta[0].hypot(delta[1]).max((x - from.x).hypot(y - from.y)) + CONTACT_DISTANCE_M;
    let mut contacts = Vec::new();
    ground.capsule_contacts(axis, radius, reach, &mut contacts);
    if contacts.iter().any(|c| c.of_character) {
        return None;
    }
    Some((Position { x, y, z }, state.velocity, support))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::among::{AmongCharacters, CharacterBody};
    use nw_world::collision_index::ReferenceTriangle;

    #[cfg(feature = "local-data")]
    #[test]
    fn a_rock_overhang_blocks_the_jump_but_leaves_a_way_out() {
        let (level, _) =
            crate::test_support::installed_player_ground(nw_content::layout::OPEN_WORLD_LEVEL);
        let at = Position {
            x: 9614.49,
            y: 2212.7012,
            z: 41.61983,
        };
        let height = crate::CapsuleShape::Default.height_m();
        let step = |request| {
            move_capsule(&level, at, request, height, 1. / 30.)
                .unwrap()
                .0
        };
        assert!(step([0.03822325, -5.476677, 5.1457233]).z <= at.z + 0.001);
        assert!(step([0., 0., 5.]).z <= at.z + 0.001);
        assert!(step([0., 5., 0.]).y > at.y + 0.1);
        assert!(step([-5., 0., 0.]).x < at.x - 0.05);
    }

    struct Floor;
    impl Ground for Floor {
        fn height_at(&self, _: f32, _: f32) -> Option<f32> {
            Some(0.)
        }
        fn append_reference_triangles(
            &self,
            bounds: [[f32; 3]; 2],
            out: &mut Vec<ReferenceTriangle>,
        ) -> u32 {
            if bounds[0][2] <= 0. && bounds[1][2] >= 0. {
                out.push(ReferenceTriangle {
                    vertices: [[-4., -4., 0.], [4., -4., 0.], [0., 4., 0.]],
                    body: None,
                    face: 0,
                });
            }
            0
        }
    }

    const START: Position = Position {
        x: 0.,
        y: 0.,
        z: 0.25,
    };
    const REQUEST: [f32; 3] = [0., 1., -0.5];

    #[test]
    fn sweep_alone_can_find_the_landing_surface() {
        let (end, v, contact) = move_capsule(&Floor, START, REQUEST, 2., 1.).unwrap();
        assert!(end.z.abs() < 0.01 && (end.y - 1.).abs() < 0.01, "{end:?}");
        assert!(v[2].abs() < 0.01 && (v[1] - 1.).abs() < 0.01, "{v:?}");
        assert_eq!(contact.status, 0);
        assert!(contact.normal[2] > 0.99);
    }

    #[test]
    fn free_flight_with_a_known_floor_is_one_capsule_step() {
        let start = Position { z: 3., ..START };
        let (end, v, support) = move_capsule(&Floor, start, REQUEST, 2., 1.).unwrap();
        assert_eq!([end.x, end.y, end.z], [0., 1., 2.5]);
        assert_eq!(v, REQUEST);
        assert_ne!(support.status, 0);
        struct Unmapped;
        impl Ground for Unmapped {
            fn height_at(&self, _: f32, _: f32) -> Option<f32> {
                Some(0.)
            }
        }
        assert!(move_capsule(&Unmapped, start, REQUEST, 2., 1.).is_none());
    }

    #[test]
    fn missing_geometry_and_bad_requests_delegate_the_whole_step() {
        // An empty swept box above known terrain is valid free flight.
        // A ground without triangle data still delegates the entire step.
        assert!(move_capsule(&crate::movement::NoGround, START, [0.; 3], 2., 1.).is_none());
        let (at, _, contact) = move_capsule(&Floor, START, [0.; 3], 2., 1.).unwrap();
        assert_eq!(at, START);
        assert_ne!(contact.status, 0);
        assert!(move_capsule(&Floor, START, REQUEST, 2., 0.).is_none());
        assert!(move_capsule(&Floor, START, REQUEST, 0.1, 1.).is_none());
        assert!(move_capsule(&Floor, START, [f32::NAN; 3], 2., 1.).is_none());
    }

    #[test]
    fn a_character_on_the_way_to_the_floor_requires_dynamic_collision() {
        let ground = AmongCharacters {
            ground: &Floor,
            player_height_m: 2.,
            characters: &[CharacterBody {
                x: 0.,
                y: 1.2,
                feet_m: 0.,
                radius_m: 0.4,
                height_m: 2.,
                half_line_m: [0.; 2],
            }],
        };
        assert!(move_capsule(&ground, START, REQUEST, 2., 1.).is_none());
    }
}
