// SPDX-License-Identifier: AGPL-3.0-or-later
//! Support query on the last contact set. Build 25810808, 0x1410d3d10.
use super::{Contact, State, Vec3, dot, project};

#[derive(Debug)]
pub(crate) struct TriangleState {
    pub(super) state: State,
    pub(super) contacts: Vec<Contact>,
}

impl std::ops::Deref for TriangleState {
    type Target = State;
    fn deref(&self) -> &State {
        &self.state
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Support {
    pub(crate) status: u32,
    pub(crate) normal: Vec3,
    pub(crate) velocity: Vec3,
    pub(crate) distance: f32,
}

impl TriangleState {
    pub(crate) fn support(&self, probe: Vec3, range: f32, slope_cos: f32) -> Option<Support> {
        #[cfg(target_arch = "x86_64")]
        let rsqrt = |x| safe_arch::reciprocal_sqrt_m128([x; 4].into()).to_array()[0];
        #[cfg(not(target_arch = "x86_64"))]
        let rsqrt = |x: f32| x.sqrt().recip();
        classify(&self.contacts, probe, range, slope_cos, rsqrt)
    }
}

fn classify(
    contacts: &[Contact],
    probe: Vec3,
    range: f32,
    slope_cos: f32,
    rsqrt: impl FnOnce(f32) -> f32,
) -> Option<Support> {
    let mut active: Vec<_> = contacts
        .iter()
        .filter(|c| !c.excluded && c.distance <= range)
        .map(|c| c.plane(0.))
        .collect();
    if !super::supported_order(&active) {
        return None;
    }
    // 0x1410d3de0 saves velocities in insertion order and zeroes them.
    // Only the plane array is sorted inside projection.
    let velocities: Vec<_> = active
        .iter_mut()
        .map(|p| std::mem::take(&mut p.velocity))
        .collect();
    let projected = project(probe, &mut active);
    let mut result = Support {
        status: 1,
        normal: [0.; 3],
        velocity: [0.; 3],
        distance: -1.,
    };
    if projected == probe {
        return Some(result);
    }
    // 0x1410e64d0. A nearly stopped probe skips the slope test.
    result.status = 0;
    if projected.iter().any(|x| x.abs() > 0.01) {
        let inverse = rsqrt(dot(projected, projected));
        let unit = projected.map(|x| x * inverse);
        let d = dot(unit, probe);
        if 1. - d * d < slope_cos * slope_cos {
            result.status = 2;
        }
    }
    result.distance = f32::MAX;
    let mut count = 0u32;
    for (plane, velocity) in active.iter().zip(velocities) {
        if dot(plane.normal, probe) > -slope_cos {
            continue;
        }
        for (i, component) in velocity.into_iter().enumerate() {
            result.normal[i] += plane.normal[i];
            result.velocity[i] += component;
        }
        result.distance = result.distance.min(plane.distance);
        count += 1;
    }
    if count == 0 {
        result.status = 1;
    } else {
        let len = dot(result.normal, result.normal).sqrt();
        result.normal = if len <= 0.01 {
            [1., 0., 0.]
        } else {
            result.normal.map(|x| x / len)
        };
        result.velocity = result.velocity.map(|x| x / count as f32);
    }
    Some(result)
}

#[test]
fn support_uses_last_contacts_and_its_own_distance_limit() {
    let state = super::solve_triangles(
        [0., 0., 0.05],
        [0., 0., 0.],
        1. / 60.,
        super::CONTACT_DISTANCE_M,
        super::MAX_SUBSTEPS,
        [[0., 0., 0.5], [0., 0., 1.5]],
        0.5,
        0.1,
        |_| vec![[[-4., -4., 0.], [4., -4., 0.], [0., 4., 0.]]],
    )
    .unwrap();
    let probe = [0., 0., -1.];
    let short = state.support(probe, 0.01, 0.6).unwrap();
    assert_eq!(short.status, 1);
    let full = state.support(probe, 0.09, 0.6).unwrap();
    assert_eq!(full.status, 0);
    assert!(full.normal[2] > 0.99);
    assert!((full.distance - 0.05).abs() < 0.001);
    assert_eq!(full.velocity, [0.; 3]);
}

#[test]
fn large_static_manifolds_keep_all_planes_but_mixed_priorities_delegate() {
    let mut contacts = [Contact {
        normal: [0., 0., 1.],
        surface_velocity: [0.; 3],
        distance: 0.05,
        surface: super::Surface::Fixed,
        excluded: false,
    }; 257];
    contacts[256].distance = 0.01;
    let result = classify(&contacts, [0., 0., -1.], 0.09, 0.5, |x| x.sqrt().recip()).unwrap();
    assert_eq!(result.status, 0);
    assert_eq!(result.distance, 0.01);
    assert_eq!(result.normal, [0., 0., 1.]);
    contacts[256].surface = super::Surface::Slope;
    assert!(classify(&contacts, [0., 0., -1.], 0.09, 0.5, |x| x.sqrt().recip()).is_none());
}
