//! Limits whose values the fixture page states.

/// Bytes in a kibibyte.
const KIB: usize = 1 << 10;

/// Bounds of a probe.
pub struct Limits {
    /// Largest body, in bytes.
    pub bytes: usize,
}

impl Limits {
    /// Most probes one request starts.
    pub const MAX_PROBES: usize = 8;
    /// Longest note, in bytes.
    pub const NOTE_MAX_BYTES: usize = 2 * KIB;
}

impl Default for Limits {
    fn default() -> Self {
        Self { bytes: 65_536 }
    }
}
