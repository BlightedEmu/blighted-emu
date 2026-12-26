// SPDX-License-Identifier: AGPL-3.0-or-later
//! Translating capsule against a stationary triangle, build 25810808.
use super::triangle::{Pair, Result};
use super::{Capsule, Contact, Surface, Vec3, advance, dot, sub};

fn shifted(axis: [Vec3; 2], radius: f32, p: Vec3) -> Capsule {
    Capsule {
        axis,
        radius,
        transform: [[1., 0., 0., p[0]], [0., 1., 0., p[1]], [0., 0., 1., p[2]]],
    }
}

// 0x14111a418. Padding applies only at the starting transform.
fn bounds(axis: [Vec3; 2], radius: f32, padding: f32, from: Vec3, to: Vec3) -> [Vec3; 2] {
    let [lo, hi] = shifted(axis, radius, from).bounds();
    let [end_lo, end_hi] = shifted(axis, radius, to).bounds();
    let pad = padding.max(0.);
    [
        std::array::from_fn(|i| end_lo[i].min(lo[i] - pad)),
        std::array::from_fn(|i| end_hi[i].max(hi[i] + pad)),
    ]
}

#[derive(Clone, Copy)]
struct Support {
    triangle: Vec3,
    capsule: Vec3,
}
impl Support {
    fn difference(self) -> Vec3 {
        sub(self.triangle, self.capsule)
    }
}

struct Cast {
    axis: [Vec3; 2],
    radius: f32,
    triangle: [Vec3; 3],
}

// 0x1410e8d5f and 0x14111e6e3 use a separate bound inside the mesh.
// Here the mesh is in world space and the world query returns individual
// faces, so this is the box needed by the query (not the body proxy).
fn mesh_bounds(axis: [Vec3; 2], radius: f32, from: Vec3, to: Vec3) -> [Vec3; 2] {
    let [lo, hi] = bounds(axis, radius, 0., from, to);
    let distance = 0.1 + 0.01;
    [lo.map(|x| x - distance), hi.map(|x| x + distance)]
}
fn unit(v: Vec3, threshold: f32) -> Vec3 {
    let len = dot(v, v).sqrt();
    if len <= threshold {
        [1., 0., 0.]
    } else {
        v.map(|x| x / len)
    }
}

// 0x1410d6090. Closest feature to the origin. Mask bits select the
// retained points even when roundoff makes a barycentric weight zero.
fn weights([a, b, c]: [Vec3; 3]) -> ([f32; 3], u8) {
    let ab = sub(b, a);
    let ac = sub(c, a);
    let [d1, d2] = [dot(ab, a), dot(ac, a)].map(|x| -x);
    if d1 <= 0. && d2 <= 0. {
        return ([1., 0., 0.], 1);
    }
    let [d3, d4] = [dot(ab, b), dot(ac, b)].map(|x| -x);
    if d3 >= 0. && d4 <= d3 {
        return ([0., 1., 0.], 2);
    }
    let vc = d1 * d4 - d3 * d2;
    if vc <= 0. && d1 >= 0. && d3 <= 0. {
        let v = d1 / (d1 - d3);
        return ([1. - v, v, 0.], 3);
    }
    let [d5, d6] = [dot(ab, c), dot(ac, c)].map(|x| -x);
    if d6 >= 0. && d5 <= d6 {
        return ([0., 0., 1.], 4);
    }
    let vb = d5 * d2 - d1 * d6;
    if vb <= 0. && d2 >= 0. && d6 <= 0. {
        let w = d2 / (d2 - d6);
        return ([1. - w, 0., w], 5);
    }
    let va = d3 * d6 - d5 * d4;
    if va <= 0. && d4 >= d3 && d5 >= d6 {
        let w = (d4 - d3) / ((d4 - d3) + (d5 - d6));
        return ([0., 1. - w, w], 6);
    }
    let inverse = 1. / (vb + va + vc);
    let v = vb * inverse;
    let w = vc * inverse;
    ([1. - v - w, v, w], 7)
}

// 0x1411288f0 and 0x14110f370. Interpolate both witnesses separately.
fn closest(simplex: &mut Vec<Support>) -> Option<Vec3> {
    let (result, mask) = match simplex.as_slice() {
        [p] => {
            return Some(p.difference());
        }
        [a, b] => {
            let v = a.difference();
            let edge = sub(b.difference(), v);
            let d = -dot(v, edge);
            let len = dot(edge, edge);
            let (t, mask) = if d <= 0. {
                (0., 1)
            } else if d >= len {
                (1., 2)
            } else {
                (d / len, 3)
            };
            let interp = |x, y| advance(x, sub(y, x), t);
            let witness = interp(a.triangle, b.triangle);
            (sub(witness, interp(a.capsule, b.capsule)), mask)
        }
        [a, b, c] => {
            let (w, mask) = weights([*a, *b, *c].map(Support::difference));
            let interp = |x: Vec3, y: Vec3, z: Vec3| {
                std::array::from_fn(|i| (y[i] * w[1] + x[i] * w[0]) + z[i] * w[2])
            };
            let witness = interp(a.triangle, b.triangle, c.triangle);
            (sub(witness, interp(a.capsule, b.capsule, c.capsule)), mask)
        }
        [a, b, c, d] => {
            let v = [*a, *b, *c, *d].map(Support::difference);
            let mut best = f32::MAX;
            let mut coeff = [0.; 4];
            let mut mask = 0;
            for [i, j, k, h] in [[0, 1, 2, 3], [0, 2, 3, 1], [0, 3, 1, 2], [1, 3, 2, 0]] {
                let n = super::triangle::cross(sub(v[j], v[i]), sub(v[k], v[i]));
                let volume = dot(n, sub(v[h], v[i]));
                if volume * volume < 0.0001_f32.powi(2) {
                    return Some([0.; 3]);
                }
                if volume * dot(n, v[i]) <= 0. {
                    continue;
                }
                let (w, m) = weights([v[i], v[j], v[k]]);
                // 0x1410d6090 constructs the point directly on the winning
                // edge. Adjacent faces can otherwise rank differently.
                let q = match m {
                    1 => v[i],
                    2 => v[j],
                    4 => v[k],
                    3 => advance(v[i], sub(v[j], v[i]), w[1]),
                    5 => advance(v[i], sub(v[k], v[i]), w[2]),
                    6 => advance(v[j], sub(v[k], v[j]), w[2]),
                    _ => advance(advance(v[i], sub(v[j], v[i]), w[1]), sub(v[k], v[i]), w[2]),
                };
                if dot(q, q) < best {
                    best = dot(q, q);
                    coeff = [0.; 4];
                    mask = 0;
                    for (bit, idx) in [i, j, k].into_iter().enumerate() {
                        coeff[idx] = w[bit];
                        mask |= ((m >> bit) & 1) << idx;
                    }
                }
            }
            if mask == 0 {
                return Some([0.; 3]);
            }
            let interp = |extract: fn(&Support) -> Vec3| {
                simplex
                    .iter()
                    .zip(coeff)
                    .fold([0.; 3], |v, (s, w)| advance(v, extract(s), w))
            };
            let witness = interp(|s| s.triangle);
            (sub(witness, interp(|s| s.capsule)), mask)
        }
        _ => return None,
    };
    for i in (0..simplex.len()).rev() {
        if mask & (1 << i) == 0 {
            simplex.swap_remove(i);
        }
    }
    Some(result)
}

impl Cast {
    fn support(&self, p: Vec3, v: Vec3) -> Support {
        let mut triangle = self.triangle[0];
        for t in &self.triangle[1..] {
            if dot(*t, v) < dot(triangle, v) {
                triangle = *t;
            }
        }
        let [a, b] = self.axis;
        let center = if dot(a, v) > dot(b, v) { a } else { b };
        let capsule = advance(advance(center, unit(v, 0.01), self.radius), p, 1.);
        Support { triangle, capsule }
    }

    // 0x1410cafa0. The new support is stored at the old transform.
    // Updating the fraction affects only the next support search.
    fn sweep(
        &self,
        from: Vec3,
        to: Vec3,
        initial: Vec3,
    ) -> std::result::Result<Option<(f32, Vec3)>, ()> {
        let delta = sub(to, from);
        let mut v = self.support(from, delta.map(|x| -x)).difference();
        let mut normal = initial;
        let mut t = 0.;
        let mut p = from;
        let mut simplex = Vec::with_capacity(4);
        for _ in 0..32 {
            if dot(v, v) <= 0.0001 {
                break;
            }
            let s = self.support(p, v);
            if t > 1. {
                return Ok(None);
            }
            let gap = dot(s.difference(), v);
            if gap > 0. {
                let velocity = dot(v, delta.map(|x| -x));
                if velocity >= -(f32::EPSILON * f32::EPSILON) {
                    return Ok(None);
                }
                normal = v;
                t -= gap / velocity;
                p = advance(from, delta, t);
            }
            simplex.push(s);
            v = closest(&mut simplex).ok_or(())?;
        }
        Ok(Some((t, unit(normal, 0.001).map(|x| -x))))
    }
}

/// Last standing-space check in Mantle. A side wall or overhead
/// surface can block the full body while all floor rays still succeed.
pub(crate) fn capsule_clear(
    from: Vec3,
    to: Vec3,
    radius: f32,
    axis_length: f32,
    triangles: impl IntoIterator<Item = [Vec3; 3]>,
) -> bool {
    let axis = [[0., 0., radius], [0., 0., radius + axis_length]];
    triangles.into_iter().all(|triangle| {
        let cast = Cast {
            axis,
            radius,
            triangle,
        };
        match cast.sweep(from, to, [0.; 3]) {
            Ok(None) => true,
            Ok(Some((t, _))) => t > 1.,
            Err(()) => false,
        }
    })
}

#[test]
fn the_body_can_hit_a_ceiling_above_the_traversal_sphere() {
    let ceiling = [[-4., -4., 2.], [4., -4., 2.], [0., 4., 2.]];
    let clear = |height: f32| {
        crate::reference_controller::capsule_clear(
            [0.; 3],
            [0., 0., 0.5],
            0.25,
            height - 0.5,
            [ceiling],
        )
    };
    assert!(clear(1.));
    assert!(!clear(1.8));
}

/// Steam 25810808, 0x1410fa230. Orient the normal towards the controller
/// before calling. Delta is the rounded target minus the start, not velocity.
fn sweep_distance(normal: [f32; 3], delta: [f32; 3], fraction: f32) -> f32 {
    let [x, y, z] = std::array::from_fn(|axis| normal[axis] * delta[axis]);
    (z + (y + x)) * (0.0 - fraction)
}

pub(in crate::reference_controller) fn contacts(
    axis: [Vec3; 2],
    radius: f32,
    padding: f32,
    from: Vec3,
    end: Option<Vec3>,
    query: &mut impl FnMut([Vec3; 2]) -> Vec<[Vec3; 3]>,
) -> Option<Vec<Contact>> {
    let to = end.unwrap_or(from);
    let mut contacts = Vec::new();
    let body = bounds(axis, radius, padding, from, to);
    let faces = mesh_bounds(axis, radius, from, to);
    let search = [
        std::array::from_fn(|i| body[0][i].min(faces[0][i])),
        std::array::from_fn(|i| body[1][i].max(faces[1][i])),
    ];
    for triangle in query(search) {
        let [a, b, c] = triangle;
        let n = super::triangle::cross(sub(b, a), sub(c, a));
        if !dot(n, n).is_finite() || dot(n, n) == 0. {
            return None;
        }
        let pair = Pair {
            axis: axis.map(|offset| advance(from, offset, 1.)),
            triangle,
            radius,
            limit: 0.1,
            margin: 0.,
            swap: true,
        };
        let initial = match pair.contact() {
            Result::ConvexSolver => return None,
            Result::Hit(_, contact) => {
                if !contact.distance.is_finite() {
                    return None;
                }
                if end.is_none() {
                    contacts.push(contact);
                }
                if contact.distance < 0. {
                    continue;
                }
                contact.normal.map(|x| -x)
            }
            Result::Outside => [0.; 3],
        };
        if end.is_none() {
            continue;
        }
        let cast = Cast {
            axis,
            radius,
            triangle,
        };
        if let Some((fraction, normal)) = cast.sweep(from, to, initial).ok()? {
            let distance = sweep_distance(normal, sub(to, from), fraction);
            if !distance.is_finite() {
                return None;
            }
            contacts.push(Contact {
                normal,
                distance,
                surface_velocity: [0.; 3],
                surface: Surface::Fixed,
                excluded: false,
            });
        }
    }
    Some(contacts)
}

#[test]
fn sweep_distance_is_signed_normal_motion() {
    let normal = [0., 0., 1.];
    assert_eq!(sweep_distance(normal, [3., 4., -2.], 0.25), 0.5);
    assert_eq!(sweep_distance(normal, [3., 4., 2.], 0.25), -0.5);
    assert_eq!(
        sweep_distance(normal, [3., 4., -2.], 0.).to_bits(),
        (-0f32).to_bits()
    );
}

#[test]
fn path_reaches_a_surface_outside_the_initial_bounds() {
    let mut queries = Vec::new();
    let state = crate::reference_controller::solve_triangles(
        [0., 0., 0.25],
        [0., 1., -0.5],
        1.,
        0.01,
        4,
        [[0., 0., 0.5], [0., 0., 1.5]],
        0.5,
        0.,
        |bounds| {
            queries.push(bounds);
            if bounds[0][2] > 0. {
                vec![]
            } else {
                vec![[[-4., -4., 0.], [4., -4., 0.], [0., 4., 0.]]]
            }
        },
    )
    .unwrap();
    assert_eq!(queries[0][0][2], 0.25 - 0.11);
    assert_eq!(queries[1][0][2], -0.25 - 0.11);
    assert!(state.steps >= 2, "{state:?}");
    assert!(
        (state.position[1] - 1.).abs() < 0.01 && state.position[2].abs() < 0.01,
        "{state:?}"
    );
    assert_eq!(state.elapsed, 1.);
}

#[test]
fn dense_static_contacts_are_supported_but_degenerate_faces_delegate() {
    let solve = |triangles: Vec<[Vec3; 3]>| {
        crate::reference_controller::solve_triangles(
            [0.; 3],
            [1., 0., 0.],
            1.,
            0.01,
            2,
            [[0., 0., 0.5], [0., 0., 1.5]],
            0.5,
            0.,
            |_| triangles.clone(),
        )
    };
    assert!(solve(vec![[[0.; 3]; 3]]).is_none());
    // The reciprocal estimate in triangle contact can produce a small
    // correction even at z=0. Identical constraints must not amplify it.
    let floor = [[-4., -4., 0.], [4., -4., 0.], [0., 4., 0.]];
    let single = solve(vec![floor]).unwrap();
    let dense = solve(vec![floor; 33]).unwrap();
    assert_eq!(single.position[0], 1.);
    assert_eq!(dense.state, single.state);
}
