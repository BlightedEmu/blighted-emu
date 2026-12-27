// SPDX-License-Identifier: AGPL-3.0-or-later
//! Triangle vs capsule, 0x1410eb0d0. Inputs share the same space.
use super::{Contact, Surface, Vec3, advance, closest, dot, sub};

mod penetration;

pub(super) struct Pair {
    pub(super) axis: [Vec3; 2],
    pub(super) triangle: [Vec3; 3],
    pub(super) radius: f32,
    pub(super) margin: f32,
    pub(super) limit: f32,
    pub(super) swap: bool,
}

pub(super) enum Result {
    ConvexSolver,
    Outside,
    // The point is checked against the client only in the geometry tests.
    Hit(#[cfg_attr(not(test), allow(dead_code))] Vec3, Contact),
}

pub(super) use crate::reference_ray::cross;

impl Pair {
    pub(super) fn contact(&self) -> Result {
        #[cfg(target_arch = "x86_64")]
        let result = {
            self.fixed_contact(
                |x| safe_arch::reciprocal_sqrt_m128([x; 4].into()).to_array()[0],
                |x| safe_arch::reciprocal_m128([x; 4].into()).to_array()[0],
            )
        };
        #[cfg(not(target_arch = "x86_64"))]
        let result = self.fixed_contact(|x| x.sqrt().recip(), f32::recip);
        match result {
            Result::ConvexSolver => self.penetration().unwrap_or(Result::ConvexSolver),
            other => other,
        }
    }
    /// Return the oriented plane normal unless the axis intersects the
    /// triangle, which dispatches to 0x141120a90 for penetration handling.
    fn separating_normal(&self) -> Option<Vec3> {
        crate::reference_ray::segment(self.axis, self.triangle).err()
    }

    /// The two reciprocal estimates are observable SIMD instructions.
    /// Provide the estimate functions separately to test geometric boundaries.
    fn fixed_contact(
        &self,
        rsqrt: impl FnOnce(f32) -> f32,
        rcp: impl FnOnce(f32) -> f32,
    ) -> Result {
        let Some(n) = self.separating_normal() else {
            return Result::ConvexSolver;
        };
        let scale = rsqrt(dot(n, n));
        let n = n.map(|x| x * scale);
        let [a, b, c] = self.triangle;
        let u = sub(b, a);
        let v = sub(c, a);
        let uu = dot(u, u);
        let vv = dot(v, v);
        let uv = dot(v, u);
        let inverse = rcp(vv * uu - uv * uv);
        let offset = 0.0 - dot(a, n);
        let mut best = f32::MAX;
        let mut points = [[0.0; 3]; 2];
        let mut inside = 0;
        for p in self.axis {
            let signed = dot(p, n) + offset;
            let projected = sub(p, n.map(|x| x * signed));
            let w = sub(projected, a);
            let wu = dot(w, u);
            let wv = dot(w, v);
            let s = (wu * vv - wv * uv) * inverse;
            let t = (wv * uu - wu * uv) * inverse;
            if s < 0.0 || t < 0.0 || 1.0 - s - t < 0.0 {
                continue;
            }
            inside += 1;
            if signed.abs() < best {
                points = [p, projected];
                best = signed.abs();
            }
        }
        if inside < 2 {
            for edge in [[a, b], [b, c], [c, a]] {
                let [axis, face] = closest(self.axis, edge);
                let delta = sub(axis, face);
                let distance = dot(delta, delta).sqrt();
                if distance < best {
                    best = distance;
                    points = [axis, face];
                }
            }
        }
        let [axis, face] = points;
        let diff = sub(face, axis);
        let length = dot(diff, diff).sqrt();
        let distance = length - (self.radius + self.margin);
        if distance > self.limit {
            return Result::Outside;
        }
        let mut normal = if length <= 0.01 {
            [1., 0., 0.]
        } else {
            diff.map(|x| x / length)
        };
        let mut point = advance(axis, normal, self.radius);
        if self.swap {
            point = advance(point, normal, distance);
            normal = normal.map(|x| -x);
        }
        Result::Hit(
            point,
            Contact {
                normal,
                distance,
                surface: Surface::Fixed,
                surface_velocity: [0.0; 3],
                excluded: false,
            },
        )
    }
}

#[test]
fn landing_on_a_triangle_preserves_forward_motion_across_the_second_substep() {
    let tick = super::super::Tick {
        position: [0.0, 0.0, 0.25],
        requested: [0.0, 1.0, -0.5],
        dt: 1.0,
        contact_distance: 0.01,
        max_steps: 2,
    };
    let query = |feet: Vec3, limit| {
        let [x, y, z] = feet;
        let pair = Pair {
            axis: [[x, y, z + 0.5], [x, y, z + 1.5]],
            triangle: [[-4., -4., 0.], [4., -4., 0.], [0., 4., 0.]],
            radius: 0.5,
            margin: 0.,
            limit,
            swap: true,
        };
        match pair.contact() {
            Result::Hit(_, contact) => vec![contact],
            Result::Outside => vec![],
            Result::ConvexSolver => panic!("The lower endpoint must remain above the floor"),
        }
    };
    let state = tick.solve(|p| query(p, 0.1), |p, _, _| query(p, 0.5));
    assert_eq!(state.steps, 2);
    assert_eq!(state.elapsed, tick.dt);
    assert_eq!(state.position[1], 1.0);
    assert_eq!(state.velocity[1], 1.0);
    // RSQRTPS may displace the plane projection slightly.
    assert!(state.position[2].abs() < 0.001, "{state:?}");
    assert!(state.velocity[2].abs() < 0.001, "{state:?}");
}

#[test]
fn approach_contacts_the_face_and_crossing_requests_the_penetration_solver() {
    let mut pair = Pair {
        axis: [[0., 0., 0.5], [0., 0., 1.5]],
        triangle: [[-1., -1., 0.], [1., -1., 0.], [0., 1., 0.]],
        radius: 0.5,
        margin: 0.,
        limit: 0.1,
        swap: true,
    };
    let solve = |p: &Pair| p.fixed_contact(|s| s.sqrt().recip(), f32::recip);
    let Result::Hit(point, contact) = solve(&pair) else {
        panic!()
    };
    assert_eq!(point, [0.; 3]);
    assert_eq!(contact.normal, [0., 0., 1.]);
    assert_eq!(contact.distance, 0.);
    pair.axis[0][2] = -0.1;
    assert!(matches!(solve(&pair), Result::ConvexSolver));
}
