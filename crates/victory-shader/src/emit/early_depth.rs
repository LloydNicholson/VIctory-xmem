//! When a pixel program tests depth before it runs.
//!
//! The console's `DB_SHADER_CONTROL.DEPTH_BEFORE_SHADER` (bit 12) is what an
//! HLSL `[earlydepthstencil]` compiles to: the depth and stencil tests run
//! before the program, so a pixel behind what is already drawn never runs it.
//! D3D12 and Vulkan test late unless the program declares the early tests
//! (`ForceEarlyDepthStencil`, `EarlyFragmentTests`). The colour a late test
//! rejects never lands either way; what the program writes elsewhere (its
//! unordered views) does, so with the late test a glass program's writes land
//! on pixels behind a character, and the glass shows through her.
//!
//! Upstream ported this for one program only (the prison cell window,
//! VI-BR-PORT 34ceddaa/ed21d00d, upstream #13): there the pane showed across
//! the character's hair. Here every pixel program the console tests first
//! gets the early tests on the host too: with it, the salon's glass blocks
//! and a car's windscreen no longer show through the character in front of
//! them (seen in game 2026-12-05). `VICTORY_EARLY_DEPTH=0` goes back to the
//! cell window alone (the switch is part of the shader cache's key).

/// The prison cell window's prepass, which always gets the early tests.
const CELL_WINDOW_PREPASS: &str =
    "d16aa6328e7f5025ea1252a86a511e4d8dc2a674a8c77aa0db7d8f4c66b51cb9";
/// `DB_SHADER_CONTROL.DEPTH_BEFORE_SHADER`.
pub(crate) const DEPTH_BEFORE_SHADER: u32 = 1 << 12;
/// `Z_EXPORT_ENABLE`, the two stencil exports and `MASK_EXPORT_ENABLE`: a
/// program that exports depth, stencil or coverage cannot be tested first.
const DEPTH_OR_COVERAGE_EXPORT: u32 = 0b111 | 1 << 8;

/// Whether every program the console tests first gets the early tests:
/// unless `VICTORY_EARLY_DEPTH=0`.
pub fn all() -> bool {
    switch(crate::envs::var("VICTORY_EARLY_DEPTH").ok().as_deref())
}

fn switch(value: Option<&str>) -> bool {
    value != Some("0")
}

/// Whether the console tests depth before a pixel program with this
/// `DB_SHADER_CONTROL` runs. `exports` says whether its output signature
/// writes depth, stencil or coverage.
pub(crate) fn console_tests_first(db_shader_control: u32, exports: bool) -> bool {
    db_shader_control & DEPTH_BEFORE_SHADER != 0
        && db_shader_control & DEPTH_OR_COVERAGE_EXPORT == 0
        && !exports
}

fn cell_window(container: &[u8]) -> bool {
    blake3::hash(container).to_hex().as_str() == CELL_WINDOW_PREPASS
}

/// Whether the translation of `container` declares the early tests: when
/// the console tests first, and the program is the cell window or `all`.
pub(crate) fn forced(db_shader_control: u32, exports: bool, container: &[u8], all: bool) -> bool {
    console_tests_first(db_shader_control, exports) && (all || cell_window(container))
}

#[cfg(test)]
mod tests {
    use super::*;

    const OTHER: &[u8] = b"not the cell window";

    /// The salon's glass blocks and a car's windscreen show through the
    /// character in front of them (2026-12-05), as the cell window did
    /// before upstream #13: with the switch, every program the console tests
    /// first is tested first on the host, not only the cell window.
    #[test]
    fn with_the_switch_every_program_the_console_tests_first_is_tested_first() {
        assert!(forced(DEPTH_BEFORE_SHADER, false, OTHER, true));
    }

    /// On unless set to 0: the fix is the default.
    #[test]
    fn every_program_is_tested_first_unless_the_switch_is_0() {
        assert!(switch(None));
        assert!(switch(Some("all")));
        assert!(switch(Some("1")));
        assert!(!switch(Some("0")));
    }

    #[test]
    fn without_the_switch_only_the_cell_window_is_tested_first() {
        assert!(!forced(DEPTH_BEFORE_SHADER, false, OTHER, false));
    }

    #[test]
    fn a_program_the_console_tests_late_stays_late() {
        assert!(!forced(0, false, OTHER, true));
        // The kill bit alone does not move the test.
        assert!(!forced(1 << 6, false, OTHER, true));
    }

    #[test]
    fn a_program_exporting_depth_stencil_or_coverage_stays_late() {
        for export in [1, 2, 4, 1 << 8] {
            assert!(!forced(DEPTH_BEFORE_SHADER | export, false, OTHER, true));
        }
        assert!(!forced(DEPTH_BEFORE_SHADER, true, OTHER, true));
    }
}
