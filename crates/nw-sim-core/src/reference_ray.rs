// SPDX-License-Identifier: AGPL-3.0-or-later
//! Two-sided segment vs triangle intersection and closest-hit reduction.
type Vec3 = [f32; 3];
fn sub(a: Vec3, b: Vec3) -> Vec3 {
    std::array::from_fn(|i| a[i] - b[i])
}
fn dot(a: Vec3, b: Vec3) -> f32 {
    a[2] * b[2] + (a[1] * b[1] + a[0] * b[0])
}

pub(crate) fn cross(a: Vec3, b: Vec3) -> Vec3 {
    std::array::from_fn(|i| {
        let j = (i + 1) % 3;
        let k = (i + 2) % 3;
        a[j] * b[k] - a[k] * b[j]
    })
}

// 0x141419480. A miss returns the oriented, unnormalized plane normal
// used by the capsule path. A hit also supplies both operands of t / det.
pub(crate) fn segment(axis: [Vec3; 2], triangle: [Vec3; 3]) -> Result<(Vec3, f32, f32), Vec3> {
    let [p, q] = axis;
    let [a, b, c] = triangle;
    let u = sub(b, a);
    let v = sub(c, a);
    let direction = sub(p, q);
    let w = sub(p, a);
    let mut n = cross(u, v);
    let det = dot(n, direction);
    if det <= f32::EPSILON {
        n = n.map(|x| -x);
        if det >= -f32::EPSILON {
            return Err(n);
        }
    }
    let d = det.abs();
    let t = dot(w, n);
    if t < 0.0 || t > d {
        return Err(n);
    }
    let e = if det > 0.0 {
        cross(direction, w)
    } else {
        cross(w, direction)
    };
    let s = dot(v, e);
    let r = 0.0 - dot(u, e);
    if s < 0.0 || s > d || r < 0.0 || s + r > d {
        Err(n)
    } else {
        Ok((n, t, d))
    }
}

// 0x141419664 and 0x141419692 use estimates without Newton refinement.
fn intersect(
    axis: [Vec3; 2],
    face: [Vec3; 3],
    estimates: impl FnOnce(f32, f32) -> (f32, f32),
) -> Option<(f32, Vec3)> {
    let (n, t, d) = segment(axis, face).ok()?;
    let (inverse, scale) = estimates(d, dot(n, n));
    Some((inverse * t, n.map(|x| x * scale)))
}

#[cfg(feature = "capsule-controller")]
fn vertical(
    ground: &(impl crate::movement::Ground + ?Sized),
    at: crate::movement::Position,
    length: f32,
) -> Option<(f32, Vec3)> {
    let start = [at.x, at.y, at.z + 1.7];
    let end = [start[0], start[1], start[2] - length];
    let mut result = None;
    let mut best = 1.;
    for face in ground.reference_triangles([end, start]) {
        let hit = intersect([start, end], face.vertices, |d, squared| {
            #[cfg(target_arch = "x86_64")]
            {
                (
                    safe_arch::reciprocal_m128([d; 4].into()).to_array()[0],
                    safe_arch::reciprocal_sqrt_m128([squared; 4].into()).to_array()[0],
                )
            }
            #[cfg(not(target_arch = "x86_64"))]
            {
                (d.recip(), squared.sqrt().recip())
            }
        });
        // Only replace a strictly farther hit (0x14110e68f).
        if let Some((fraction, _)) = hit
            && fraction < best
        {
            best = fraction;
            result = hit;
        }
    }
    result
}

/// 0x141714b40. Only a miss retries with the longer segment. A steep
/// first hit occludes the floor below it.
#[cfg(feature = "capsule-controller")]
pub(crate) fn surface(
    ground: &(impl crate::movement::Ground + ?Sized),
    at: crate::movement::Position,
) -> Option<(f32, Vec3)> {
    let min_z = crate::reference_support::PLAYER_MIN_NORMAL_Z;
    let (length, hit) = vertical(ground, at, 2.)
        .map(|hit| (2., hit))
        .or_else(|| vertical(ground, at, 10.).map(|hit| (10., hit)))?;
    (hit.1[2] > min_z).then(|| {
        (
            crate::reference_support::probe_height(Some(hit), length, min_z),
            hit.1,
        )
    })
}

#[test]
fn intersection_accepts_edge_and_reverses_normal_but_rejects_parallel_segments() {
    let face = [[0., 0., 0.], [1., 0., 0.], [0., 1., 0.]];
    let cast = |a, b| intersect([a, b], face, |d, n| (d.recip(), n.sqrt().recip()));
    let top = [0.5, 0.5, 1.];
    let bottom = [0.5, 0.5, -1.];
    assert_eq!(cast(top, bottom), Some((0.5, [0., 0., 1.])));
    assert_eq!(cast(bottom, top), Some((0.5, [0., 0., -1.])));
    assert_eq!(cast(top, [0., 0., 1.]), None);
    assert_eq!(cast(top, [0.5, 0.501, -1.]), None);
}
