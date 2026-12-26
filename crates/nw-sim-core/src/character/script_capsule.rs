// SPDX-License-Identifier: AGPL-3.0-or-later
//! Apply the Slayer root once. Gravity is accumulated separately from root velocity
//! so a clip change in the air cannot start a second jump or cancel the fall.

use super::{Character, Ground, ScriptedStep, Vertical, swim_height_at};
use crate::reference_projection::{requested_velocity, vertical::Flight};

impl Character {
    /// Return None before changing the body if this ground requires the ordinary
    /// dynamic/character collision path or has no triangles for the sweep.
    pub(super) fn capsule_step(
        &mut self,
        ground: &(impl Ground + ?Sized),
        step: ScriptedStep,
        jump: bool,
        dt: f32,
        sea_level: f32,
    ) -> Option<[f32; 2]> {
        // A geometry provider may supply only structured obstacles over a
        // procedural heightfield. Resolving its triangles alone loses the floor.
        if !ground.has_terrain_mesh() {
            return None;
        }
        let at = self.position;
        let [dx, dy] = step.move_m;
        // Level contacts include curved primitives, standing slice walls and
        // characters. The triangle set alone cannot represent all of them.
        // On a support or during lift, let the scripted capsule resolve the
        // sides and the low-step slide together. A descent onto the top of a
        // mesh still uses the full 3D sweep and its support probe.
        {
            let mut contacts = Vec::new();
            let reach = dx.hypot(dy) + crate::reference_controller::CONTACT_DISTANCE_M;
            ground.capsule_contacts(
                super::capsule_line(at, self.capsule_shape()),
                super::PLAYER_RADIUS_M,
                reach,
                &mut contacts,
            );
            let descending = self.is_lifted() && step.lift_m <= 0. && step.gravity > 0.;
            if contacts.iter().any(|c| {
                !descending
                    || c.of_character
                    || c.normal[2] < crate::reference_support::PLAYER_MIN_NORMAL_Z
            }) {
                return None;
            }
        }
        let root = requested_velocity(dt, [[dx, dy, step.lift_m], [0.; 3]], [[0.; 3]; 2]);
        let input = self.input_surface.filter(|sample| sample.at == at);
        let (gap, normal) = input
            .map(|sample| (sample.gap, sample.normal))
            .or_else(|| crate::reference_ray::surface(ground, at))
            .unwrap_or((10., [0., 0., 1.]));
        let supported = input.map_or_else(
            || self.capsule_contact.unwrap_or(self.is_grounded()),
            |sample| sample.supported,
        );
        let flight = Flight {
            enabled: !self.swimming && step.gravity > 0.,
            linked: true,
            supported,
            gap,
            normal,
            gravity_scale: step.gravity,
            speed_scale: 1.,
        };
        let (gravity, request) = flight.advance(root, -self.script_fall_mps, dt);
        let (mut next, velocity, support) = crate::reference_world::move_capsule(
            ground,
            at,
            request,
            self.capsule_shape().height_m(),
            dt,
        )?;

        // Re-sample at the resolved endpoint. This record can cross a water leaf
        // or hit the water before the land clip has finished.
        let swim = swim_height_at(ground, next, sea_level);
        self.swimming = swim.is_some();
        if let Some(rest) = swim {
            next.z = rest;
        }
        // Contacts within the skin can still include the floor on takeoff.
        let lifting = (jump || step.gravity <= 0.) && step.lift_m > 0. && request[2] > 0.;
        let supported = support.status == 0 && !lifting;
        self.scripted_output = Some(request);
        self.capsule_contact = Some(supported);
        self.script_fall_mps = if self.swimming { 0. } else { -gravity };
        self.script_hovered = 0;
        let [vx, vy, vz] = velocity;
        self.speed_mps = vx.hypot(vy);
        if self.speed_mps > f32::EPSILON {
            self.heading = [vx / self.speed_mps, vy / self.speed_mps];
        }
        self.vertical = if self.swimming || supported {
            Vertical::Grounded
        } else if jump {
            Vertical::Jumping(vz)
        } else {
            Vertical::Falling(vz)
        };
        self.position = next;
        Some([next.x - at.x, next.y - at.y])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::character::swim_floor;
    use crate::{CharacterInput, Intent, Position, TrackedBody};
    use nw_world::collision_index::ReferenceTriangle;

    struct Shore;
    impl Ground for Shore {
        fn height_at(&self, _: f32, _: f32) -> Option<f32> {
            Some(0.)
        }
        fn water_at_feet(&self, at: Position, _: f32) -> Option<f32> {
            // The lake has a raised bed at the far edge.
            (at.x > 0. && (at.x < 2. || at.z >= 0.6)).then_some(2.)
        }
        fn has_terrain_mesh(&self) -> bool {
            true
        }
        fn append_reference_triangles(
            &self,
            bounds: [[f32; 3]; 2],
            out: &mut Vec<ReferenceTriangle>,
        ) -> u32 {
            if bounds[0][2] <= 0. && bounds[1][2] >= 0. {
                out.push(ReferenceTriangle {
                    vertices: [[-8., -8., 0.], [8., -8., 0.], [0., 8., 0.]],
                    body: None,
                    face: 0,
                });
            }
            0
        }
    }

    fn tick(body: &mut TrackedBody, dx: f32, lift_m: f32, jump: bool) {
        let step = ScriptedStep {
            move_m: [dx, 0.],
            yaw: 0.,
            lift_m,
            gravity: 1.,
        };
        body.record_scripted(
            CharacterInput {
                intent: Intent {
                    jump,
                    ..Default::default()
                },
                yaw: 0.,
                dt_s: 1. / 30.,
            },
            step,
            &Shore,
            -100.,
        );
    }

    #[test]
    fn one_root_and_one_touchdown_across_the_jump_to_land_transition() {
        let mut body = TrackedBody::new(Position {
            x: -2.,
            y: 0.,
            z: 0.,
        });
        tick(&mut body, 0.1, 0.25, true);
        assert!((body.position().x + 1.9).abs() < 0.001);
        assert!((body.position().z - 0.25).abs() < 0.001);
        assert!(!body.is_grounded());
        assert!(body.scripted_output_mps().unwrap()[2] > 7.);
        let mut contacts = 0;
        for frame in 0..45 {
            let before = body.is_grounded();
            tick(&mut body, 0., 0., frame < 3);
            if !before && body.is_grounded() {
                contacts += 1;
            }
        }
        assert_eq!(contacts, 1);
        assert!(body.is_grounded());
        assert_eq!(body.ground_sample().map(|(_, support)| support), Some(true));
        // The support probe reaches 9 cm. The sixth falling step starts
        // 8.67 cm up and ends at 2.13 cm. A later snap to zero would be a
        // second landing. Gravity advances exactly six times at 30 Hz.
        let expected = 0.25 - 9.8 * (1. + 2. + 3. + 4. + 5. + 6.) / 900.;
        assert!((body.position().z - expected).abs() < 1e-5);
        body.stand_at(Position {
            x: -3.,
            y: 0.,
            z: 0.,
        });
        assert_eq!(body.ground_sample(), None);
        assert_eq!(body.scripted_output_mps(), None);
    }

    #[test]
    fn the_resolved_endpoint_owns_the_swim_floor_and_the_return_to_land() {
        let mut body = TrackedBody::new(Position {
            x: -0.1,
            y: 0.,
            z: 0.,
        });
        tick(&mut body, 0.2, 0., false);
        assert!(body.is_swimming());
        for _ in 0..60 {
            tick(&mut body, 0., 0.00999, false);
            assert!(body.is_swimming());
            assert_eq!(body.position().z, swim_floor(2.));
        }
        for _ in 0..60 {
            tick(&mut body, 0., 0., false);
            assert!(body.is_swimming());
            assert_eq!(body.position().z, swim_floor(2.));
        }
        tick(&mut body, -0.2, 0., false);
        assert!(!body.is_swimming());
        for _ in 0..30 {
            tick(&mut body, 0., 0., false);
        }
        assert!(body.is_grounded());
        assert!(body.position().z.abs() < 0.011);
    }

    #[test]
    fn the_last_centimetre_of_swim_depth_cannot_cross_the_lower_boundary() {
        let at = Position {
            x: 3.,
            y: 0.,
            z: 0.6,
        };
        let mut body = TrackedBody::new(at);
        body.record_scripted(
            CharacterInput {
                intent: Intent::default(),
                yaw: 0.,
                dt_s: 1. / 30.,
            },
            ScriptedStep {
                move_m: [0.; 2],
                yaw: 0.,
                lift_m: 0.,
                gravity: 0.,
            },
            &Shore,
            -100.,
        );
        assert!(body.is_swimming());
        assert_eq!(body.position(), at);
        assert!(body.scripted_output_mps().is_some());
    }

    #[test]
    fn a_traversal_with_static_collision_disabled_follows_the_clip_once() {
        let mut body = TrackedBody::new(Position {
            x: -2.,
            y: 0.,
            z: 0.,
        });
        body.record_through_level(
            ScriptedStep {
                move_m: [0.5, 0.],
                yaw: 0.,
                lift_m: 0.25,
                gravity: 1.,
            },
            1. / 30.,
        );
        assert_eq!(
            body.position(),
            Position {
                x: -1.5,
                y: 0.,
                z: 0.25
            }
        );
        assert_eq!(body.ground_sample(), Some((0., true)));
        tick(&mut body, 0., 0., false);
        assert!(!body.is_grounded());
        assert_eq!(body.flight_support(), Some(false));
        assert!(body.ground_sample().unwrap().0 > 0.2);
    }

    #[test]
    fn an_unmapped_sweep_delegates_the_whole_step_without_applying_the_root_twice() {
        struct Missing;
        impl Ground for Missing {
            fn has_terrain_mesh(&self) -> bool {
                true
            }
            fn height_at(&self, _: f32, _: f32) -> Option<f32> {
                None
            }
        }
        let step = ScriptedStep {
            move_m: [0.5, 0.],
            yaw: 0.,
            lift_m: 0.25,
            gravity: 1.,
        };
        let input = CharacterInput {
            intent: Intent {
                jump: true,
                ..Default::default()
            },
            yaw: 0.,
            dt_s: 1. / 30.,
        };
        let start = Position {
            x: -2.,
            y: 0.,
            z: 1.,
        };
        let mut body = TrackedBody::new(start);
        let mut expected = TrackedBody::new(start);
        body.record_scripted(input, step, &Missing, -100.);
        expected.record_scripted(input, step, &crate::NoGround, -100.);
        assert_eq!(body.scripted_output_mps(), None);
        assert_eq!(body.position(), expected.position());
        assert_ne!(body.position(), start);
    }

    #[test]
    fn an_input_cannot_create_contact_and_a_teleport_discards_the_previous_plane() {
        let mut body = TrackedBody::new(Position {
            x: -1.,
            y: 0.,
            z: 0.,
        });
        body.drop_at(Position {
            x: -1.,
            y: 0.,
            z: 2.,
        });
        tick(&mut body, 0., 0., false);
        assert_eq!(body.flight_support(), Some(false));
        let z = body.position().z;
        body.prepare_input_surface(Some((0., true)));
        tick(&mut body, 0., 0., false);
        assert!(body.position().z < z);
        assert!(!body.is_grounded());
        body.go_on_as(
            body.carried(),
            Position {
                x: -1.,
                y: 0.,
                z: 4.,
            },
        );
        assert_eq!(body.ground_normal(), None);
        assert_eq!(body.flight_support(), None);
    }
}
