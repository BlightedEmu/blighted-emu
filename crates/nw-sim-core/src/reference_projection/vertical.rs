// SPDX-License-Identifier: AGPL-3.0-or-later
//! Steam 25810808. Animation velocity and the distinct gravity accumulator.

use super::{Surface, Vector, rsqrt};

#[derive(Clone, Copy, Debug)]
pub(crate) struct Flight {
    /// Permission from the counter and disable byte. A zero scale also disables gravity.
    pub(crate) enabled: bool,
    pub(crate) linked: bool,
    pub(crate) supported: bool,
    pub(crate) gap: f32,
    pub(crate) normal: Vector,
    pub(crate) gravity_scale: f32,
    pub(crate) speed_scale: f32,
}

impl Flight {
    /// Given the combined request before gravity, return (+0x4b8, +0x480).
    pub(crate) fn advance(self, requested: Vector, vertical: f32, dt: f32) -> (f32, Vector) {
        self.advance_with(requested, vertical, dt, rsqrt)
    }

    pub(super) fn advance_with(
        self,
        requested: Vector,
        vertical: f32,
        dt: f32,
        inv_len: impl FnMut(f32) -> f32,
    ) -> (f32, Vector) {
        // 0x1448415d0: UCOMISS with 0 followed by JE also disables unordered values.
        let enabled = self.enabled && self.gravity_scale != 0. && !self.gravity_scale.is_nan();
        let surface = Surface {
            enabled,
            linked: self.linked,
            supported: self.supported,
            gap: self.gap,
            normal: self.normal,
        };
        let gravity = if !enabled
            || (self.supported && (!self.linked || self.gap <= super::PROJECTION_DISTANCE_M))
        {
            0.
        } else {
            (vertical + self.gravity_scale * -9.8 * dt).clamp(-100., 100.)
        };
        let mut v = if dt > 0. { requested } else { [0.; 3] };
        if dt > 0. && enabled {
            v[2] = (v[2] + gravity).clamp(-100., 100.);
        }
        let velocity = surface.project_with(v.map(|x| x * self.speed_scale), inv_len);
        (gravity, velocity)
    }
}

#[test]
fn root_motion_and_tangent_are_not_carried_as_gravity() {
    let flight = Flight {
        enabled: true,
        linked: false,
        supported: false,
        gap: 0.4,
        normal: [-0.6, 0., 0.8],
        gravity_scale: 1.,
        speed_scale: 1.,
    };
    let request = super::requested_velocity(0.05, [[0.1, 0., 0.2], [0.; 3]], [[0.; 3]; 2]);
    assert_eq!(request, [2., 0., 4.]);
    let (vertical, final_velocity) = flight.advance(request, 0., 0.05);
    assert_eq!(vertical, -9.8 * 0.05);
    assert!(final_velocity[2] > 4.);
    let disabled = Flight {
        gravity_scale: 0.,
        ..flight
    };
    assert_eq!(disabled.advance(request, vertical, 0.05), (0., request));
    let grounded = Flight {
        supported: true,
        ..flight
    };
    let (vertical, velocity) = grounded.advance(request, vertical, 0.05);
    assert_eq!(vertical, 0.);
    assert!(velocity[2] > 4.);
}
