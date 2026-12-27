// SPDX-License-Identifier: AGPL-3.0-or-later
//! Isolated reconstruction of 25810808, 0x142a2ac20. Inputs are the values
//! at the call boundary. The live controller receives decoded Slayer motion.

type Vector = [f32; 3];

// The proximity test for projecting unsupported motion, independent of landing.
const PROJECTION_DISTANCE_M: f32 = 0.4;
pub(crate) mod vertical;

#[derive(Clone, Copy)]
struct Surface {
    linked: bool,
    supported: bool,
    enabled: bool,
    gap: f32,
    normal: Vector,
}

fn dot(a: Vector, b: Vector) -> f32 {
    a[2] * b[2] + (a[1] * b[1] + a[0] * b[0])
}

fn reject(v: Vector, axis: Vector) -> Vector {
    let along = dot(v, axis);
    std::array::from_fn(|i| v[i] - along * axis[i])
}

#[cfg(target_arch = "x86_64")]
fn rsqrt(x: f32) -> f32 {
    safe_arch::reciprocal_sqrt_m128([x; 4].into()).to_array()[0]
}

#[cfg(not(target_arch = "x86_64"))]
fn rsqrt(x: f32) -> f32 {
    // Only the geometric tests are portable. This is not the SSE approximation.
    x.sqrt().recip()
}

impl Surface {
    #[cfg(test)]
    fn project(self, velocity: Vector) -> Vector {
        self.project_with(velocity, rsqrt)
    }

    fn project_with(self, velocity: Vector, mut inv_len: impl FnMut(f32) -> f32) -> Vector {
        let [x, y, z] = velocity;
        if (!self.supported && self.gap > PROJECTION_DISTANCE_M)
            || !self.enabled
            || !(x.abs() > f32::EPSILON || y.abs() > f32::EPSILON)
        {
            return velocity;
        }
        let h = [x, y, 0.0];
        let [a, b, c] = if self.linked {
            // 0x142a2acc3. Keep the two RSQRTPS operations separate. The
            // first normalization affects the second one's input.
            let len = dot(h, h).sqrt();
            let side = [y / len, -(x / len), 0.0];
            let n = reject(self.normal, side);
            let inv = inv_len(dot(n, n));
            let tangent = reject(h, n.map(|v| inv * v));
            let inv = inv_len(dot(tangent, tangent));
            tangent.map(|v| (inv * v) * len)
        } else {
            reject(h, self.normal)
        };
        [a, b, c + z]
    }
}

/// 0x142a2a65c. Convert the two world-space offsets before adding the
/// action contributions. The caller handles vertical physics and projection.
pub(crate) fn requested_velocity(
    dt: f32,
    displacement: [Vector; 2],
    additive: [Vector; 2],
) -> Vector {
    if dt <= 0. {
        return [0.; 3];
    }
    let inv_dt = 1.0 / dt;
    std::array::from_fn(|i| {
        (displacement[0][i] + displacement[1][i]) * inv_dt + additive[0][i] + additive[1][i]
    })
}

#[cfg(test)]
const SLOPE: Surface = Surface {
    enabled: true,
    supported: false,
    linked: false,
    gap: 0.4,
    normal: [-0.6, 0.0, 0.8],
};

#[test]
fn support_overrides_distance_but_not_the_enable_flag() {
    let v = [5.0, 2.0, -1.0];
    let far = Surface {
        gap: 0.4_f32.next_up(),
        ..SLOPE
    };
    assert_eq!(far.project(v), v);
    let on = Surface {
        supported: true,
        ..far
    };
    assert_eq!(on.project(v), SLOPE.project(v));
    assert_ne!(on.project(v), v);
    assert_eq!(
        Surface {
            enabled: false,
            ..on
        }
        .project(v),
        v
    );
}

#[test]
fn threshold_is_per_axis_and_vertical_input_is_added_last() {
    let tiny = [f32::EPSILON, f32::EPSILON, 1.0];
    assert_eq!(SLOPE.project(tiny), tiny);
    let above = [f32::EPSILON.next_up(), 0.0, 0.0];
    assert!(SLOPE.project(above)[2] > 0.0);
    for linked in [true, false] {
        let surface = Surface { linked, ..SLOPE };
        let [a, b, c] = surface.project([3.0, 4.0, 0.0]);
        assert_eq!(surface.project([3.0, 4.0, -2.0]), [a, b, c - 2.0]);
        if linked {
            assert!((a * 4.0 - b * 3.0).abs() < 0.001);
            assert!((dot([a, b, c], [a, b, c]).sqrt() - 5.0).abs() < 0.002);
        } else {
            assert_eq!(b, 4.0);
            assert!(a < 2.0);
        }
    }
}
