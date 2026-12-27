// SPDX-License-Identifier: AGPL-3.0-or-later
//! Build 25810808. Postprocess the physics queries without performing them.

const START_HEIGHT: f32 = 1.7;
const DEFAULT_HEIGHT: f32 = 10.0;

// Player m_maxSlope is 70 degrees. The client multiplies by 0x3c8efa36
// before cosf (0x1416ad2ae, 0x14109ed53). The result is also embedded
// at 0x1416116a5. Rust's to_radians rounds the input differently.
pub(crate) const PLAYER_MIN_NORMAL_Z: f32 = f32::from_bits(0x3eaf_1d40);

#[test]
fn player_ray_requires_a_normal_strictly_above_the_client_limit() {
    let cast = |z| probe_height(Some((0.9, [0., 0., z])), 2., PLAYER_MIN_NORMAL_Z);
    assert_eq!(cast(PLAYER_MIN_NORMAL_Z), DEFAULT_HEIGHT);
    assert!(cast(PLAYER_MIN_NORMAL_Z.next_up()) < 0.11);
}

/// The clearance probe starts above the feet. Use the same multiply
/// and subtract as build 25810808 at 0x141714e8d.
pub(crate) fn probe_height(hit: Option<(f32, [f32; 3])>, length: f32, min_z: f32) -> f32 {
    let Some((fraction, normal)) = hit else {
        return DEFAULT_HEIGHT;
    };
    if fraction >= 1. {
        return DEFAULT_HEIGHT;
    }
    if normal[2] > min_z {
        (fraction * length - START_HEIGHT).max(0.)
    } else {
        DEFAULT_HEIGHT
    }
}

#[test]
fn clearance_clamps_overlap_and_rejects_the_endpoint() {
    let gap = |t| probe_height(Some((t, [0., 0., 1.])), 10., PLAYER_MIN_NORMAL_Z);
    assert_eq!(gap(0.1), 0.);
    assert_eq!(gap(0.23).to_bits(), 0x3f19_9998);
    assert_eq!(gap(1.), DEFAULT_HEIGHT);
    assert_eq!(probe_height(None, 2., PLAYER_MIN_NORMAL_Z), DEFAULT_HEIGHT);
}
