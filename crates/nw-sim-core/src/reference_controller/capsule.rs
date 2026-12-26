// SPDX-License-Identifier: AGPL-3.0-or-later
//! Capsule bounds and capsule pair contact, build 25810808.
use super::{Contact, Surface, Vec3, advance, dot};

pub(super) mod path;
mod triangle;

type Transform = [[f32; 4]; 3];

#[derive(Clone, Copy)]
struct Capsule {
    // Kind 6 uses (0, ±half_length, 0). Kind 7 supplies both ends.
    axis: [Vec3; 2],
    radius: f32,
    transform: Transform,
}

fn sub(a: Vec3, b: Vec3) -> Vec3 {
    std::array::from_fn(|i| a[i] - b[i])
}

#[cfg(test)]
fn transform(rows: Transform, point: Vec3) -> Vec3 {
    rows.map(|[x, y, z, w]| dot([x, y, z], point) + w)
}

impl Capsule {
    // 0x1410cb9e0, 0x1410cba20 and 0x141382020. Transform the local
    // bounding box, not just the two endpoints of its axis.
    fn bounds(self) -> [Vec3; 2] {
        let [a, b] = self.axis;
        let low: Vec3 = std::array::from_fn(|i| a[i].min(b[i]) - self.radius);
        let high: Vec3 = std::array::from_fn(|i| a[i].max(b[i]) + self.radius);
        let corner = |choose: fn(f32, f32) -> f32| {
            self.transform.map(|row| {
                let v = std::array::from_fn(|i| choose(low[i] * row[i], high[i] * row[i]));
                dot(v, [1.0; 3]) + row[3]
            })
        };
        [corner(f32::min), corner(f32::max)]
    }

    // 0x1410e8070. The pair collector gets the point on the other body
    // and a normal pointing towards the queried one. Swap only at dispatch.
    #[cfg(test)]
    fn fixed_contact(self, other: Self, range: f32, swap: bool) -> Option<(Vec3, Contact)> {
        let [a, b] = closest(
            self.axis.map(|p| transform(self.transform, p)),
            other.axis.map(|p| transform(other.transform, p)),
        );
        let delta = sub(a, b);
        let length = dot(delta, delta).sqrt();
        let mut normal = if length <= 0.01 {
            [1.0, 0.0, 0.0]
        } else {
            delta.map(|c| c / length)
        };
        let distance = length - (other.radius + self.radius);
        if distance > range {
            return None;
        }
        let mut point = advance(b, normal, other.radius);
        if swap {
            point = advance(point, normal, distance);
            normal = normal.map(|x| -x);
        }
        Some((
            point,
            Contact {
                normal,
                distance,
                surface_velocity: [0.0; 3],
                surface: Surface::Fixed,
                excluded: false,
            },
        ))
    }
}

// 0x1413d2470. The tolerance applies to squared axis lengths only.
fn closest([a, b]: [Vec3; 2], [c, d]: [Vec3; 2]) -> [Vec3; 2] {
    const SHORT: f32 = 0.0001;
    let u = sub(b, a);
    let v = sub(d, c);
    let w = sub(a, c);
    let uu = dot(u, u);
    let vv = dot(v, v);
    let uw = dot(w, u);
    let vw = dot(w, v);
    let (s, t) = if uu <= SHORT && vv <= SHORT {
        return [a, c];
    } else if uu <= SHORT {
        (0.0, (vw / vv).clamp(0.0, 1.0))
    } else if vv <= SHORT {
        (((0.0 - uw) / uu).clamp(0.0, 1.0), 0.0)
    } else {
        let uv = dot(v, u);
        let determinant = vv * uu - uv * uv;
        let s = if determinant == 0.0 {
            0.0
        } else {
            ((vw * uv - uw * vv) / determinant).clamp(0.0, 1.0)
        };
        let t = (s * uv + vw) / vv;
        if t < 0.0 {
            (((0.0 - uw) / uu).clamp(0.0, 1.0), 0.0)
        } else if t > 1.0 {
            (((uv - uw) / uu).clamp(0.0, 1.0), 1.0)
        } else {
            (s, t)
        }
    };
    [advance(a, u, s), advance(c, v, t)]
}

#[test]
fn capsule_contact_limits_the_step_of_the_controller() {
    let moving = Capsule {
        axis: [[0.0, 0.0, 0.5], [0.0, 0.0, -0.5]],
        radius: 0.5,
        transform: [[1., 0., 0., 0.], [0., 1., 0., 0.], [0., 0., 1., 0.]],
    };
    let mut obstacle = moving;
    obstacle.transform[0][3] = 1.25;
    let tick = super::Tick {
        position: [0.; 3],
        requested: [1., 0., 0.],
        dt: 1.0,
        contact_distance: 0.01,
        max_steps: 2,
    };
    let query = |p: Vec3, range| {
        let mut shape = moving;
        shape.transform[0][3] = p[0];
        shape
            .fixed_contact(obstacle, range, false)
            .map(|(_, contact)| contact)
            .into_iter()
            .collect()
    };
    let state = tick.solve(|p| query(p, 0.1), |p, _, _| query(p, 1.0));
    assert_eq!(state.position, [0.25, 0., 0.]);
    assert_eq!(state.velocity, [0.; 3]);
    assert_eq!(state.steps, 2);
}
