// SPDX-License-Identifier: AGPL-3.0-or-later
//! The client's own place correction limits (build 25810808). The client pulls its own body
//! toward the server's own place past these distances (Observed, `FUN_144870090`; findings
//! `2026-12-06-client-take-over-check.md` of the research repository).

/// The client's place correction limits (`g_localPlayer_*`, defaults written at `0x140FEC21A`,
/// registered by `FUN_141031800`; `docs/client-patch.md`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CorrectionLimits {
    /// `CorrectionThreshold` (`+0x2f0`): no correction while the gap is at most this, m.
    pub threshold_m: f32,
    /// `IdleHorizontalCorrectionThreshold` (`+0x2f8`): at rest on the ground, no correction while
    /// the gap on the ground plane is at most this, m.
    pub idle_horizontal_m: f32,
    /// `IdleVerticalCorrectionThreshold` (`+0x2f4`): and the height gap at most this, m.
    pub idle_vertical_m: f32,
    /// `ErrorDistanceForFullCorrection` (`+0x304`): past this (plus the missed states' share) the
    /// whole gap is pulled in at once, m.
    pub full_m: f32,
    /// `AddedErrorDistancePerMissedServerState` (`+0x2fc`), m.
    pub per_missed_state_m: f32,
    /// `AddedErrorDistanceMaxMissedServerStates` (`+0x300`).
    pub max_missed_states: u16,
}

impl CorrectionLimits {
    /// The retail client's limits. A client patched by `scripts/patch-client.py` has looser
    /// ones; a test checks against these, the strictest.
    pub const RETAIL: Self = Self {
        threshold_m: 0.01,
        idle_horizontal_m: 0.3,
        idle_vertical_m: 0.5,
        full_m: 1.0,
        per_missed_state_m: 0.4,
        max_missed_states: 5,
    };

    /// The limits of the client patched by `scripts/patch-client.py` (`CORRECTION_LIMIT_M`, since
    /// 2026-12-01): the correction threshold and the idle horizontal threshold raised to 0.5 m,
    /// the others retail's.
    pub const PATCHED: Self = Self {
        threshold_m: 0.5,
        idle_horizontal_m: 0.5,
        ..Self::RETAIL
    };
}
