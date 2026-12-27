// SPDX-License-Identifier: AGPL-3.0-or-later
//! Capsule contact integration for build 25810808, function 0x141108970.
//! Callers supply either the two contact sets, including extra slope
//! contacts, or a world-space triangle query for a translating capsule.

mod capsule;
pub(crate) use capsule::path::capsule_clear;
pub(crate) mod support;

// CharacterDesc in build 25810808, 0x140b04be6..0x140b04bf4.
pub(crate) const CONTACT_DISTANCE_M: f32 = 0.01;
pub(crate) const MAX_SUBSTEPS: u32 = 10;

type Vec3 = [f32; 3];

fn dot(a: Vec3, b: Vec3) -> f32 {
    // Preserve the order of the shufps/addss reductions.
    a[2] * b[2] + (a[1] * b[1] + a[0] * b[0])
}

fn advance(p: Vec3, v: Vec3, t: f32) -> Vec3 {
    std::array::from_fn(|i| p[i] + v[i] * t)
}

/// Decoded branches of 0x1410da990. The descriptor class comes from
/// +0xb8 of the referenced object. Leave game-specific lookup to the caller.
#[derive(Clone, Copy, Debug)]
#[cfg_attr(not(test), allow(dead_code))]
enum Surface {
    Fixed,
    Slope,
    Moving(i32),
}

#[derive(Clone, Copy, Debug)]
struct Contact {
    normal: Vec3,
    surface_velocity: Vec3,
    distance: f32,
    surface: Surface,
    excluded: bool,
}

struct Plane {
    normal: Vec3,
    velocity: Vec3,
    distance: f32,
    priority: i32,
}

impl Contact {
    fn plane(self, elapsed: f32) -> Plane {
        let priority = match self.surface {
            Surface::Slope => -10,
            Surface::Moving(..=1) => 20,
            Surface::Moving(2..=3) => 10,
            Surface::Moving(_) | Surface::Fixed => 0,
        };
        let mut distance = self.distance;
        let mut velocity = self.surface_velocity;
        if matches!(self.surface, Surface::Moving(_)) {
            distance -= dot(self.normal, velocity) * elapsed;
        }
        if distance < 0.0 {
            for (speed, normal) in velocity.iter_mut().zip(self.normal) {
                *speed -= (distance * 2.0) * normal;
            }
            distance = 0.0;
        }
        Plane {
            normal: self.normal,
            velocity,
            distance,
            priority,
        }
    }
}

// 0x14109a990 switches from insertion sort to partitioning above 32.
// 0x14109c680 preserves a single run of equal keys, including all static
// triangle contacts. Mixed priorities above 32 still need its tie order.
fn supported_order(planes: &[Plane]) -> bool {
    planes.len() <= 32 || planes.iter().all(|p| p.priority == planes[0].priority)
}

/// 0x141109089..0x1411091cf. The response to a moving or penetrating
/// surface accumulates separately from the clipped requested velocity.
fn project(request: Vec3, active: &mut [Plane]) -> Vec3 {
    if active.is_empty() {
        return request;
    }
    debug_assert!(supported_order(active));
    if active.len() <= 32 {
        active.sort_by_key(|p| p.priority);
    }
    let mut v = request;
    let mut correction = [0.0; 3];
    let mut retries = 0;
    loop {
        let mut largest = 0.0_f32;
        for p in active.iter() {
            let n = p.normal;
            let combined = std::array::from_fn(|i| correction[i] + v[i]);
            let clip = (0.0 - dot(v, n)).max(0.0);
            let deficit = ((0.0 - dot(combined, n)) + dot(n, p.velocity)).max(0.0);
            largest = largest.max(deficit);
            v = advance(v, n, clip);
            correction = advance(correction, n, deficit - clip);
            if dot(v, request) < 0.0 {
                v = [0.0; 3];
            }
        }
        if largest <= 0.01 {
            break;
        }
        retries += 1;
        if retries > 20 {
            break;
        }
    }
    if retries >= 20 {
        v = v.map(|s| s * 0.5);
        correction = correction.map(|s| s * 0.5);
    }
    std::array::from_fn(|i| correction[i] + v[i])
}

/// Inputs to one tick. Positive dt and a positive substep limit are required.
struct Tick {
    position: Vec3,
    requested: Vec3,
    dt: f32,
    contact_distance: f32,
    max_steps: u32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct State {
    pub(crate) position: Vec3,
    pub(crate) velocity: Vec3,
    pub(crate) elapsed: f32,
    pub(crate) steps: u32,
}

/// Integrate the requested velocity against world-space triangles. Return
/// None for unsupported geometry or a contact set with unknown tie order.
#[allow(clippy::too_many_arguments)]
pub(crate) fn solve_triangles(
    position: Vec3,
    requested: Vec3,
    dt: f32,
    contact_distance: f32,
    max_steps: u32,
    local_axis: [Vec3; 2],
    radius: f32,
    padding: f32,
    mut query: impl FnMut([Vec3; 2]) -> Vec<[Vec3; 3]>,
) -> Option<support::TriangleState> {
    if !dt.is_finite()
        || dt <= 0.
        || max_steps == 0
        || radius <= 0.
        || !radius.is_finite()
        || !padding.is_finite()
        || !contact_distance.is_finite()
        || !position
            .into_iter()
            .chain(requested)
            .chain(local_axis.into_iter().flatten())
            .all(f32::is_finite)
    {
        return None;
    }
    let tick = Tick {
        position,
        requested,
        dt,
        contact_distance,
        max_steps,
    };
    let mut near = Vec::new();
    let state = tick.checked_solve(|from, end| {
        let mut contacts = capsule::path::contacts(
            local_axis,
            radius,
            padding,
            from,
            end.map(|p| p.0),
            &mut query,
        )?;
        if end.is_none() {
            near = contacts.clone();
        } else {
            near.append(&mut contacts);
            return Some(near.clone());
        }
        Some(contacts)
    })?;
    Some(support::TriangleState {
        state,
        contacts: near,
    })
}
impl Tick {
    /// 0x14110900a loads the body's velocity again each iteration.
    /// 0x1411098f6 writes the last projection back only after the loop.
    #[cfg(test)]
    fn solve(
        &self,
        mut active_at: impl FnMut(Vec3) -> Vec<Contact>,
        mut after_sweep: impl FnMut(Vec3, Vec3, Vec3) -> Vec<Contact>,
    ) -> State {
        self.checked_solve(|position, end| {
            Some(match end {
                None => active_at(position),
                Some((target, delta)) => after_sweep(position, target, delta),
            })
        })
        .expect("unsupported contact set")
    }

    fn checked_solve(
        &self,
        mut query: impl FnMut(Vec3, Option<(Vec3, Vec3)>) -> Option<Vec<Contact>>,
    ) -> Option<State> {
        assert!(self.dt > 0.0 && self.max_steps > 0);
        let mut state = State {
            position: self.position,
            velocity: self.requested,
            elapsed: 0.0,
            steps: 0,
        };
        while state.elapsed < self.dt && state.steps < self.max_steps {
            let mut time = self.dt - state.elapsed;
            let mut active: Vec<_> = query(state.position, None)?
                .into_iter()
                .filter(|c| !c.excluded && c.distance <= self.contact_distance)
                .map(|c| c.plane(state.elapsed))
                .collect();
            if !supported_order(&active) {
                return None;
            }
            let v = project(self.requested, &mut active);
            let delta = v.map(|speed| speed * time);
            let end = advance(state.position, v, time);
            // 0x1411095aa filters the raw distance before plane construction.
            for c in query(state.position, Some((end, delta)))? {
                if c.excluded || c.distance <= self.contact_distance {
                    continue;
                }
                let p = c.plane(state.elapsed);
                let relative = std::array::from_fn(|i| v[i] - p.velocity[i]);
                let hit = -p.distance / dot(relative, p.normal);
                if hit > 0.0 {
                    time = time.min(hit);
                }
            }
            state.position = advance(state.position, v, time);
            state.velocity = v;
            state.elapsed += time;
            state.steps += 1;
        }
        Some(state)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixed(normal: Vec3, distance: f32) -> Contact {
        Contact {
            normal,
            surface_velocity: [0.0; 3],
            distance,
            surface: Surface::Fixed,
            excluded: false,
        }
    }

    #[test]
    fn original_request_returns_when_the_first_wall_disappears() {
        let mut tick = Tick {
            position: [0.0; 3],
            requested: [1.0, 2.0, 0.0],
            dt: 1.0,
            contact_distance: 0.01,
            max_steps: 1,
        };
        let near = |p: Vec3| {
            if p[1] == 0.0 {
                vec![fixed([-1.0, 0.0, 0.0], 0.0)]
            } else {
                vec![]
            }
        };
        let sweep = |p: Vec3, end: Vec3, _| {
            if p[1] == 0.0 {
                assert_eq!(end, [0.0, 2.0, 0.0]);
                vec![fixed([0.0, -1.0, 0.0], 0.5)]
            } else {
                vec![]
            }
        };
        assert_eq!(
            tick.solve(near, sweep),
            State {
                position: [0.0, 0.5, 0.0],
                velocity: [0.0, 2.0, 0.0],
                elapsed: 0.25,
                steps: 1,
            }
        );
        tick.max_steps = 2;
        assert_eq!(
            tick.solve(near, sweep),
            State {
                position: [0.75, 2.0, 0.0],
                velocity: tick.requested,
                elapsed: 1.0,
                steps: 2,
            }
        );
    }

    #[test]
    fn contact_at_threshold_is_active_and_excluded_contact_never_limits_time() {
        let tick = Tick {
            position: [0.0; 3],
            requested: [1.0, 2.0, 0.0],
            dt: 1.0,
            contact_distance: 0.01,
            max_steps: 1,
        };
        let wall = fixed([-1.0, 0.0, 0.0], tick.contact_distance);
        let ignored = Contact {
            excluded: true,
            ..fixed([0.0, -1.0, 0.0], 0.5)
        };
        let state = tick.solve(|_| vec![wall], |_, _, _| vec![ignored]);
        assert_eq!(state.position, [0.0, 2.0, 0.0]);
    }

    #[test]
    fn moving_surfaces_advance_before_the_next_constraint() {
        let wall = Contact {
            surface: Surface::Moving(1),
            surface_velocity: [1., 0., 0.],
            ..fixed([1., 0., 0.], 0.25)
        };
        assert_eq!(wall.plane(0.).distance, 0.25);
        assert_eq!(wall.plane(0.25).distance, 0.);
        // Penetration adds twice the depth to the moving plane's speed.
        let mut plane = wall.plane(0.5);
        assert_eq!(plane.priority, 20);
        assert_eq!(
            project([0., 1., 0.], std::slice::from_mut(&mut plane)),
            [1.5, 1., 0.]
        );
    }
}
