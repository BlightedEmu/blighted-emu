// SPDX-License-Identifier: AGPL-3.0-or-later
//! Intersecting triangle and capsule axis in the same coordinate system.
//! The support polytope has at most six vertices before applying margins.
use super::{Contact, Pair, Result, Surface, Vec3, advance, cross, dot, sub};

type Vertex = (usize, usize);
type Directions = [[Vec3; 2]; 3];

fn length(v: Vec3) -> f32 {
    dot(v, v).sqrt()
}

fn unit(v: Vec3) -> Vec3 {
    let scale = length(v).recip();
    v.map(|x| x * scale)
}

impl Pair {
    // 0x1410f2c30 and 0x1410f2740. The triangle keeps its first tied
    // vertex, the capsule takes its second endpoint on an exact tie.
    fn support(&self, d: Vec3) -> Vertex {
        let mut i = 0;
        for j in 1..3 {
            if dot(d, self.triangle[j]) > dot(d, self.triangle[i]) {
                i = j;
            }
        }
        let j = usize::from(dot(d, self.axis[0]) >= dot(d, self.axis[1]));
        (i, j)
    }
    fn difference(&self, (i, j): Vertex) -> Vec3 {
        sub(self.triangle[i], self.axis[j])
    }

    // 0x1410e41fd. Keep the order of products for the volume check.
    fn volume(&self, vertices: [Vertex; 4]) -> f32 {
        let [a, b, c, d] = vertices.map(|v| self.difference(v));
        let [x, y, z] = sub(a, d);
        let [i, j, k] = sub(b, d);
        let [u, v, w] = sub(c, d);
        i * z * v + k * y * u - x * k * v - i * y * w + j * x * w - j * z * u
    }

    // 0x1410e4311. A repeated support can leave a triangle at EPA entry.
    // Try both directions perpendicular to it until the volume is nonzero.
    fn complete_triangle(
        &self,
        base: [Vertex; 3],
        directions: &mut Directions,
    ) -> Option<[Vertex; 4]> {
        let [a, b, c] = base.map(|v| self.difference(v));
        let n = cross(sub(b, a), sub(c, a));
        if dot(n, n) == 0. {
            return None;
        }
        for d in [unit(n), unit(n.map(|x| -x))] {
            let (i, j) = self.support(d);
            let mut vertices = [base[0], base[1], base[2], (i, j)];
            let volume = self.volume(vertices);
            if volume != 0. {
                directions[i][j] = d;
                if volume < 0. {
                    vertices.swap(0, 1);
                }
                return Some(vertices);
            }
        }
        None
    }

    // Restricted GJK for identity transforms. Search the closest feature of
    // the simplex by enumerating edges and triangular faces. The client
    // dispatches specialized simplex routines (including 0x14113f160).
    fn tetrahedron(&self, directions: &mut Directions) -> Option<[Vertex; 4]> {
        let initial = [1., 0., 0.];
        let (i, j) = self.support(initial);
        directions[i][j] = initial;
        let mut s = vec![(i, j)];
        let mut dir = self.difference(s[0]);
        let mut recent = [dir; 4];
        for index in 0..6 {
            let d = unit(dir.map(|x| -x));
            let next = self.support(d);
            if s.is_empty() {
                return None;
            }
            // 0x1410e5820 compares against the last four support points,
            // including those already removed from the current simplex.
            let point = self.difference(next);
            if recent.iter().any(|&p| {
                let delta = sub(p, point);
                dot(delta, delta) < 0.0001
            }) {
                return self.complete_triangle(s.try_into().ok()?, directions);
            }
            recent[(index + 1) & 3] = point;
            directions[next.0][next.1] = d;
            s.push(next);
            let p: Vec<_> = s.iter().map(|&k| self.difference(k)).collect();
            if p.len() == 4 {
                let mut outside = false;
                for i in 0..4 {
                    let a = p[i];
                    let n = cross(sub(p[(i + 1) % 4], a), sub(p[(i + 2) % 4], a));
                    if dot(n, a) * dot(n, sub(p[(i + 3) % 4], a)) > 0. {
                        outside = true;
                    }
                }
                if !outside {
                    if dot(cross(sub(p[0], p[3]), sub(p[1], p[3])), sub(p[2], p[3])) < 0. {
                        s.swap(0, 1);
                    }
                    return s.try_into().ok();
                }
            }
            let mut kept = vec![];
            let mut best = f32::MAX;
            for i in 0..p.len() {
                for j in i + 1..p.len() {
                    let edge = sub(p[j], p[i]);
                    let t = ((0. - dot(p[i], edge)) / dot(edge, edge)).clamp(0., 1.);
                    let h = length(advance(p[i], edge, t));
                    if h < best {
                        best = h;
                        kept.clear();
                        if t < 1. {
                            kept.push((i, 1. - t));
                        }
                        if t > 0. {
                            kept.push((j, t));
                        }
                    }
                    for k in j + 1..p.len() {
                        let (a, b, c) = (p[i], p[j], p[k]);
                        let n = cross(sub(a, b), sub(b, c));
                        if dot(n, n) == 0.0
                            || [(a, b), (b, c), (c, a)]
                                .iter()
                                .any(|&(a, b)| dot(cross(sub(a, b), n), a) > 0.)
                        {
                            continue;
                        }
                        let proj = n.map(|x| x * (dot(a, n) / dot(n, n)));
                        let h = length(proj);
                        if h < best {
                            best = h;
                            let r = length(n).recip();
                            let t = length(cross(sub(b, c), sub(b, proj))) * r;
                            let u = length(cross(sub(c, a), sub(c, proj))) * r;
                            kept = vec![(i, t), (j, u), (k, 1. - (u + t))];
                        }
                    }
                }
            }
            dir = [0.; 3];
            for &(i, weight) in &kept {
                dir = advance(dir, p[i], weight);
            }
            s = kept.iter().map(|&(i, _)| s[i]).collect();
        }
        None
    }
}

#[derive(Clone, Copy, Debug)]
struct Face {
    vertices: [Vertex; 3],
    normal: Vec3,
    distance: f32,
    quality: f32,
}

impl Pair {
    // 0x14113d8f0. Projection outside an edge by more than the tolerance
    // reduces the priority of the face in the expansion.
    fn face(&self, vertices: [Vertex; 3]) -> Option<Face> {
        let [a, b, c] = vertices.map(|k| self.difference(k));
        let n = cross(sub(b, a), sub(c, a));
        let mag = length(n);
        if !mag.is_finite() || mag <= 0.0001 {
            return None;
        }
        let quality = [(a, b), (b, c), (c, a)]
            .map(|(a, b)| dot(cross(n, sub(a, b)), a))
            .into_iter()
            .fold(f32::MAX, f32::min)
            / mag;
        Some(Face {
            vertices,
            normal: n.map(|x| x / mag),
            distance: dot(n, a) / mag,
            quality: if quality < -0.01 { quality } else { 0. },
        })
    }

    pub(super) fn penetration(&self) -> Option<Result> {
        let mut directions = [[[0.; 3]; 2]; 3];
        let [a, b, c, d] = self.tetrahedron(&mut directions)?;
        let mut faces = vec![
            self.face([a, b, c])?,
            self.face([b, a, d])?,
            self.face([c, b, d])?,
            self.face([a, c, d])?,
        ];
        let mut answer: Option<Face> = None;
        // 0x1410e4bc0. Only two more support vertices can expand the
        // initial four. The third pass chooses the final face.
        for _ in 0..3 {
            let mut best = *faces.last()?;
            for &candidate in faces.iter().rev().skip(1) {
                if candidate.quality >= best.quality
                    && candidate.distance.abs() < best.distance.abs()
                {
                    best = candidate;
                }
            }
            if answer.is_none_or(|f| best.quality >= f.quality) {
                answer = Some(best);
            }
            let d = unit(best.normal);
            let next = self.support(d);
            let point = self.difference(next);
            if dot(point, best.normal) - best.distance <= 0.0001 {
                break;
            }
            directions[next.0][next.1] = d;
            // 0x141131ac0 traverses visible neighbors depth first.
            // Preserve insertion order for ties among coplanar triangles.
            faces.retain(|f| f.vertices != best.vertices);
            let [a, b, c] = best.vertices;
            let mut pending = vec![(c, a), (b, c), (a, b)];
            let mut horizon = Vec::new();
            while let Some((a, b)) = pending.pop() {
                let neighbor = faces.iter().enumerate().find_map(|(i, f)| {
                    let v = f.vertices;
                    (0..3)
                        .find(|&j| v[j] == b && v[(j + 1) % 3] == a)
                        .map(|j| (i, v[(j + 2) % 3]))
                });
                let Some((i, c)) = neighbor else { continue };
                let f = faces[i];
                if dot(point, f.normal) - f.distance < -0.00001 {
                    horizon.push(self.face([a, b, next])?);
                } else {
                    faces.remove(i);
                    pending.extend([(c, b), (a, c)]);
                }
            }
            faces.extend(horizon);
        }
        let face = answer?;
        let mut normal = face.normal;
        let hit = normal.map(|x| x * face.distance);
        let [a, b, c] = face.vertices.map(|v| sub(self.difference(v), hit));
        let area = [
            length(cross(b, c)),
            length(cross(c, a)),
            length(cross(a, b)),
        ];
        let sum = area[1] + area[0] + area[2];
        if !sum.is_finite() || sum == 0. {
            return None;
        }
        let mut point = [0.; 3];
        // 0x141120ec0 normalizes each stored direction again before
        // querying triangle support. Rounding can change the winning vertex.
        for ((i, j), weight) in face.vertices.into_iter().zip(area) {
            let (i, _) = self.support(unit(directions[i][j]));
            point = advance(point, self.triangle[i], weight / sum);
        }
        point = sub(point, unit(normal.map(|x| -x)).map(|x| x * self.margin));
        let distance = (0. - face.distance) - (self.margin + self.radius);
        point = advance(point, normal, distance);
        normal = normal.map(|x| -x);
        if self.swap {
            point = advance(point, normal, distance);
            normal = normal.map(|x| -x);
        }
        Some(Result::Hit(
            point,
            Contact {
                normal,
                distance,
                surface_velocity: [0.; 3],
                surface: Surface::Fixed,
                excluded: false,
            },
        ))
    }
}

#[test]
fn axis_crosses_floor_with_both_body_orders() {
    let mut pair = Pair {
        axis: [[0., 0., -0.2], [0., 0., 0.8]],
        triangle: [[-1., -1., 0.], [1., -1., 0.], [0., 1., 0.]],
        radius: 0.4,
        margin: 0.,
        limit: 0.1,
        swap: false,
    };
    for swap in [false, true] {
        pair.swap = swap;
        let Result::Hit(p, contact) = pair.contact() else {
            panic!("Missing contact")
        };
        assert_eq!(contact.distance, -0.6);
        assert_eq!(contact.normal, [0., 0., if swap { 1. } else { -1. }]);
        assert_eq!(p, [0., 0., if swap { 0. } else { -0.6 }]);
    }
}
