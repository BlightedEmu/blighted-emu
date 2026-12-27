// SPDX-License-Identifier: AGPL-3.0-or-later
//! World-space terrain and structure faces for capsule sweeps.
//! The caller tests slope and winding after collecting candidate faces.

use super::{Bounds, CollisionIndex, Geometry, Vec3, local_triangles, transform_point};
use crate::WorldFile;
use crate::height::HEIGHT_UNITS_PER_METRE;

/// A candidate face. Keys identify faces only while the ground stack is unchanged.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ReferenceTriangle {
    /// Vertices in world metres, retaining the source winding.
    pub vertices: [Vec3; 3],
    /// Placed body index across layers, or terrain when absent.
    pub body: Option<u32>,
    /// Mesh face index, generated planar face index, or global terrain triangle index.
    pub face: u32,
}

fn query([min, max]: [Vec3; 2]) -> Option<Bounds> {
    (0..3)
        .all(|a| min[a].is_finite() && max[a].is_finite() && min[a] <= max[a])
        .then_some(Bounds { min, max })
}

impl ReferenceTriangle {
    fn append(self, around: &Bounds, out: &mut Vec<Self>) {
        let mut bounds = Bounds::EMPTY;
        for vertex in self.vertices {
            if !vertex.into_iter().all(f32::is_finite) {
                return;
            }
            bounds.grow(vertex);
        }
        if bounds.meets(around) {
            out.push(self);
        }
    }
}

impl WorldFile {
    /// Include flat ground too. Use the same Y flip, diagonal and border
    /// clamping as terrain_contacts. The client's cell split is unverified.
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_precision_loss,
        clippy::cast_sign_loss
    )]
    pub fn reference_terrain(&self, bounds: [Vec3; 2], out: &mut Vec<ReferenceTriangle>) {
        let Some(around) = query(bounds) else { return };
        if !self.level.has_terrain || self.level.region_size == 0 {
            return;
        }
        let size = self.level.region_size as f32;
        let mut first_face = 0_usize;
        for region in &self.regions {
            let Some(grid) = &region.heights else {
                continue;
            };
            let Some(n) = grid.edge() else { continue };
            let base = first_face;
            first_face += grid.samples.len() * 2;
            let origin = [region.x as f32 * size, region.y as f32 * size];
            if (0..2).any(|a| around.max[a] < origin[a] || around.min[a] > origin[a] + size) {
                continue;
            }
            let step = size / n as f32;
            let cells = |a: usize| {
                // Include the neighbour across a boundary. The final face AABB
                // comparison also handles rounding of large world coordinates.
                let index = |x: f32| ((x - origin[a]) / step) as usize;
                index(around.min[a]).saturating_sub(1)
                    ..=index(around.max[a]).saturating_add(1).min(n - 1)
            };
            let point = |i: usize, j: usize| {
                let raw = grid.samples[(n - 1 - j.min(n - 1)) * n + i.min(n - 1)];
                [
                    origin[0] + i as f32 * step,
                    origin[1] + j as f32 * step,
                    f32::from(raw) / HEIGHT_UNITS_PER_METRE as f32,
                ]
            };
            for j in cells(1) {
                for i in cells(0) {
                    let sw = point(i, j);
                    let ne = point(i + 1, j + 1);
                    let pair = [[sw, point(i + 1, j), ne], [ne, point(i, j + 1), sw]];
                    for (side, vertices) in pair.into_iter().enumerate() {
                        let face = base + 2 * (j * n + i) + side;
                        if let Ok(face) = u32::try_from(face) {
                            ReferenceTriangle {
                                vertices,
                                body: None,
                                face,
                            }
                            .append(&around, out);
                        }
                    }
                }
            }
        }
    }
}

impl CollisionIndex {
    /// Append mesh, box and convex faces with overlapping AABBs. Return
    /// the offset for the next layer, independent of which bodies were hit.
    /// Curved primitives are handled by the existing shape contact query.
    pub fn reference_structures(
        &self,
        bounds: [Vec3; 2],
        base: u32,
        out: &mut Vec<ReferenceTriangle>,
    ) -> u32 {
        let next = self.bodies.last().map_or(base, |p| base + p.source + 1);
        let Some(around) = query(bounds) else {
            return next;
        };
        let grid = &self.grid;
        if grid.columns == 0 || grid.rows == 0 {
            return next;
        }
        let range =
            |a: usize, cells| grid.cell_range(around.min[a], around.max[a], grid.origin[a], cells);
        let (left, right) = range(0, grid.columns);
        let (bottom, top) = range(1, grid.rows);
        for row in bottom..=top {
            for column in left..=right {
                for &index in grid.bodies_in(column, row) {
                    let Some(placed) = self.standing(index) else {
                        continue;
                    };
                    let (x, y) = grid.first_cell(&placed.bounds);
                    if column != x.max(left)
                        || row != y.max(bottom)
                        || !placed.bounds.meets(&around)
                    {
                        continue;
                    }
                    let shape = placed.body.geometry as usize;
                    let place = &placed.body.place;
                    let mut emit = |face, vertices: [Vec3; 3]| {
                        ReferenceTriangle {
                            body: Some(base + placed.source),
                            vertices: vertices.map(|p| transform_point(place, p)),
                            face,
                        }
                        .append(&around, out);
                    };
                    match &self.shapes.geometries[shape] {
                        Geometry::Mesh { points, triangles } => {
                            let Some(tree) = &self.shapes.trees[shape] else {
                                continue;
                            };
                            // Transform the BVH bounds forward. Inverting a translated
                            // query can lose faces at a closed box boundary.
                            let mut stack = vec![0_usize];
                            while let Some(index) = stack.pop() {
                                let Some(node) = tree.nodes.get(index) else {
                                    continue;
                                };
                                if !node.bounds.placed(place).meets(&around) {
                                    continue;
                                }
                                let first = node.first as usize;
                                if node.count == 0 {
                                    stack.extend([first, first + 1]);
                                    continue;
                                }
                                for &face in &tree.order[first..first + node.count as usize] {
                                    let indices = triangles[face as usize].map(usize::from);
                                    if indices.iter().all(|&i| i < points.len()) {
                                        emit(face, indices.map(|i| points[i]));
                                    }
                                }
                            }
                        }
                        geometry @ (Geometry::Box { .. } | Geometry::Convex { .. }) => {
                            let (points, triangles) = local_triangles(geometry);
                            for (face, indices) in (0u32..).zip(triangles) {
                                emit(face, indices.map(|i| points[i as usize]));
                            }
                        }
                        Geometry::Sphere { .. }
                        | Geometry::Capsule { .. }
                        | Geometry::Cylinder { .. } => {}
                    }
                }
            }
        }
        next
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::collision::{Body, IDENTITY_AFFINE, LevelCollision};
    use crate::records::{HeightGrid, LevelInfo, Region};

    #[test]
    fn reference_triangles_include_flat_ground_and_both_sides_of_a_region_seam() {
        let region = |x, samples| Region {
            x,
            y: 1,
            heights: Some(HeightGrid { samples }),
        };
        let level = WorldFile {
            level: LevelInfo {
                region_size: 4,
                has_terrain: true,
                ..Default::default()
            },
            regions: vec![region(0, vec![96, 128, 32, 64]), region(1, vec![64; 4])],
            ..Default::default()
        };
        let mut faces = Vec::new();
        level.reference_terrain([[1., 5., 1.]; 2], &mut faces);
        assert_eq!(faces.len(), 2);
        assert_eq!(
            faces[0].vertices,
            [[0., 4., 1.], [2., 4., 2.], [2., 6., 4.]]
        );
        assert_eq!(
            faces[1].vertices,
            [[2., 6., 4.], [0., 6., 3.], [0., 4., 1.]]
        );
        faces.clear();
        level.reference_terrain([[4., 5., 2.]; 2], &mut faces);
        assert_eq!(
            faces.iter().map(|f| f.face).collect::<Vec<_>>(),
            [2, 3, 8, 9]
        );
        assert!(faces.iter().all(|f| f.body.is_none()));
        assert_eq!(
            faces[0].vertices,
            [[2., 4., 2.], [4., 4., 2.], [4., 6., 4.]]
        );
        faces.clear();
        for bounds in [
            [[f32::NAN; 3]; 2],
            [[4., 5., 6.]; 2],
            [[4., 5., 3.], [4., 5., 2.]],
        ] {
            level.reference_terrain(bounds, &mut faces);
        }
        assert!(faces.is_empty());
    }

    #[test]
    fn reference_triangles_transform_mesh_and_keep_face_ids_across_grid_cells() {
        let mut place = IDENTITY_AFFINE;
        place[0] = [0., -1., 0., 128.];
        place[1] = [2., 0., 0., 10.];
        place[2][3] = 9.;
        let level = CollisionIndex::new(LevelCollision {
            geometries: vec![Geometry::Mesh {
                points: vec![[0., 0., 0.], [40., 0., 0.], [0., 80., 0.], [0., 0., 3.]],
                triangles: vec![
                    [0, 1, 9],
                    [0, 1, 2],
                    [0, 1, 3],
                    [1, 2, 3],
                    [2, 0, 3],
                    [3, 3, 3],
                ],
            }],
            bodies: vec![Body { geometry: 0, place }],
            ..Default::default()
        });
        let mut faces = Vec::new();
        assert_eq!(
            level.reference_structures([[48., 10., 9.], [128., 90., 12.]], 7, &mut faces),
            8
        );
        faces.sort_by_key(|f| f.face);
        assert_eq!(faces.len(), 5);
        assert_eq!(
            faces[0],
            ReferenceTriangle {
                body: Some(7),
                face: 1,
                vertices: [[128., 10., 9.], [128., 90., 9.], [48., 10., 9.]],
            }
        );
        faces.clear();
        level.reference_structures([[48., 10., 9.]; 2], 7, &mut faces);
        faces.sort_by_key(|f| f.face);
        assert_eq!(faces.iter().map(|f| f.face).collect::<Vec<_>>(), [1, 3, 4]);
    }
}
