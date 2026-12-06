//! Replaced code: a stretch of one program's GFX10 code swapped for other
//! GFX10 code before the program is decoded ([`replace_code`], from
//! [`crate::native::NativeProgram::patched_code`], which the translation
//! builds its IR from). What follows – IR, structurisation, lowering – then
//! treats the program like any other. The title is never updated, so a
//! program's code never changes and an entry here holds for good.
//!
//! The key is the length and the FNV-1a (64-bit) of the program's code as
//! stored, the only bytes that path holds; containers that differ only around
//! the code share an entry. Every entry is for one program and says what in
//! its console code justifies the change, and gives on the console the same
//! results as the title's code.
//!
//! Ported from the larp fork (`larp-shader/src/emit/by_hash/code.rs`, its
//! entries that hold on every host), itself after the Darner fork's
//! `first_thread_init` (issue #24).
//!
//! ## The water's transmission volumetrics
//!
//! CS_TV_Tiled (5dc3b25986622949), TV_Tiled_LocalLights (6f225b641c5b0708),
//! CS_TransmissionVolumetrics (6871d6e4b3ac9a10) and its VolumePortalsOnly
//! build (a10179ab7eda0dc3) run 8x8 thread groups, one console wave each.
//! The lanes of dry pixels are taken out of EXEC on the way in and do not come
//! back for any LDS access. Then thread 0 alone (`v_or_b32` of the thread's x
//! and y, `v_cmpx_eq_u32 exec, 0, v`) writes LDS[0] = 0 and LDS[4] = -1
//! (`ds_write2_b32`, EXEC put back after): the identities of a `ds_max_u32`
//! into LDS[0] and a `ds_min_u32` into LDS[4], whose values are a depth over
//! the lane's coordinate bytes. A `ds_read2_b32` reads both words back to pick
//! the group's min and max lanes. Nothing else in these programs touches LDS.
//!
//! When thread 0 of a group is a dry pixel and other lanes are water, nothing
//! writes the two words. A group's shared memory on the host starts with no
//! defined value, so the min, the max and the lanes picked are garbage, and CS_Transmission
//! (cad2edef5ecea3ba) then finds no weight at its taps and writes black 16x16
//! blocks of render pixels along the waterline: next to boat hulls and at the
//! horizon, where a tile's first pixel is often not water.
//!
//! The replacement is the `v_cmpx` (an `s_nop`), so that every water lane of
//! the group writes the same two constants to the same two dwords: the
//! title's initial values in every group that goes on to use them, since EXEC
//! at the `ds_min`, `ds_max` and `ds_read2` is a part of EXEC at the store.
//! Where thread 0 is water the words get the values they got before. Nothing
//! between the `v_cmpx` and the EXEC restore reads EXEC but the store, the
//! `v_cmpx` writes no other register, and the VGPR it read is written again
//! before any other read. The group is one wave (64 lanes, as on the host
//! here), so every lane's store lands before any lane's `ds_min`/`ds_max`.

/// A stretch of one program's code replaced by other code.
pub(crate) struct Code {
    /// The key: the length in bytes and the FNV-1a (64-bit) of the program's
    /// GFX10 code as stored.
    pub len: usize,
    pub fnv: u64,
    /// The bytes replaced, `from..to`: `words`, then `s_nop` up to `to`.
    pub from: usize,
    pub to: usize,
    pub words: &'static [u32],
}

const S_NOP: u32 = 0xBF80_0000;

/// The table. Several entries may name one program, each a stretch of its
/// own.
pub(crate) const CODE: &[Code] = &[
    // CS_TV_Tiled 5dc3b25986622949: `v_cmpx_eq_u32 exec, 0, v19` at 0x224
    // before the `ds_write2_b32` at 0x230 (EXEC put back from s[10:11] at
    // 0x238); `ds_min_u32` at 0x408, `ds_max_u32` at 0x440, `ds_read2_b32`
    // at 0x4c4. v19 and v20 are written again at 0x24c and 0x254.
    Code {
        len: 14528,
        fnv: 0xdd96_a4a9_16a1_62b7,
        from: 0x224,
        to: 0x228,
        words: &[S_NOP],
    },
    // TV_Tiled_LocalLights 6f225b641c5b0708: the same tile and words;
    // `v_cmpx_eq_u32 exec, 0, v19` at 0x238 before the store at 0x244
    // (EXEC put back at 0x24c); `ds_min_u32` at 0x41c, `ds_max_u32` at
    // 0x454, `ds_read2_b32` at 0x4e4. v19 and v20 are written again at 0x260
    // and 0x268.
    Code {
        len: 22592,
        fnv: 0x8ea4_3934_218a_8a8f,
        from: 0x238,
        to: 0x23c,
        words: &[S_NOP],
    },
    // CS_TransmissionVolumetrics 6871d6e4b3ac9a10, over the whole half-size
    // image. Lanes whose first depth gather is all zero run a first copy of
    // the body (0x194 to 0x587c), the water lanes a second (from 0x5880);
    // the copies are the same code and no group runs both. First copy:
    // `v_cmpx_eq_u32 exec, 0, v20` at 0x1c0 before the `ds_write2_b32` at
    // 0x1cc, `ds_min_u32` at 0x3c0, `ds_max_u32` at 0x414, `ds_read2_b32` at
    // 0x4b4; v19 and v20 written again at 0x1d8 and 0x1e0.
    Code {
        len: 44800,
        fnv: 0x19f9_5310_bb6c_3a94,
        from: 0x1c0,
        to: 0x1c4,
        words: &[S_NOP],
    },
    // CS_TransmissionVolumetrics 6871d6e4b3ac9a10, second copy: the `v_cmpx`
    // at 0x58b8 before the store at 0x58c4; `ds_min_u32` at 0x5ac0,
    // `ds_max_u32` at 0x5b18, `ds_read2_b32` at 0x5ba8; v19 and v20 written
    // again at 0x5934 and 0x5a88.
    Code {
        len: 44800,
        fnv: 0x19f9_5310_bb6c_3a94,
        from: 0x58b8,
        to: 0x58bc,
        words: &[S_NOP],
    },
    // CS_TransmissionVolumetrics_VolumePortalsOnly a10179ab7eda0dc3: the same
    // program with the same two copies and words. First copy:
    // `v_cmpx_eq_u32 exec, 0, v19` at 0x1c0 before the store at 0x1cc; v19
    // and v20 written again at 0x1e0 and 0x1e8.
    Code {
        len: 44032,
        fnv: 0x3167_8bb5_96b1_579e,
        from: 0x1c0,
        to: 0x1c4,
        words: &[S_NOP],
    },
    // a10179ab7eda0dc3, second copy (from 0x5714): the `v_cmpx` at 0x5728
    // before the store at 0x5734; v19 and v20 written again at 0x5748 and
    // 0x57b8.
    Code {
        len: 44032,
        fnv: 0x3167_8bb5_96b1_579e,
        from: 0x5728,
        to: 0x572c,
        words: &[S_NOP],
    },
];

/// The FNV-1a (64-bit) of a program's code as stored: with the code's
/// length, the key of a [`Code`] entry.
pub fn code_key(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, &b| {
        (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

/// `code` (a program's GFX10 code as stored) with what [`CODE`] replaces in
/// that program.
pub(crate) fn replace_code(code: &mut [u8]) {
    apply(CODE, code);
}

fn apply(table: &[Code], code: &mut [u8]) {
    let (len, fnv) = (code.len(), code_key(code));
    for rule in table.iter().filter(|r| r.len == len && r.fnv == fnv) {
        let words = rule.words.iter().copied().chain(std::iter::repeat(S_NOP));
        for (at, word) in (rule.from..rule.to).step_by(4).zip(words) {
            code[at..at + 4].copy_from_slice(&word.to_le_bytes());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entries_are_whole_words_inside_their_program() {
        for r in CODE {
            assert!(
                r.from < r.to && r.to <= r.len,
                "{:016x} at {:#x}",
                r.fnv,
                r.from
            );
            assert_eq!(r.from % 4, 0);
            assert_eq!(r.to % 4, 0);
            assert!(r.words.len() * 4 <= r.to - r.from);
        }
    }

    #[test]
    fn replaces_only_the_keyed_program() {
        let words = [0x7E00_0280u32, 0x7DA4_2680, 0xD8DC_0000, 0xBF81_0000];
        let code: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        let table = [Code {
            len: code.len(),
            fnv: code_key(&code),
            from: 4,
            to: 8,
            words: &[S_NOP],
        }];

        let mut patched = code.clone();
        apply(&table, &mut patched);
        assert_eq!(patched[..4], code[..4]);
        assert_eq!(patched[4..8], S_NOP.to_le_bytes());
        assert_eq!(patched[8..], code[8..]);

        // One byte different: another program, left alone.
        let mut other = code.clone();
        other[0] ^= 1;
        let before = other.clone();
        apply(&table, &mut other);
        assert_eq!(other, before);
    }

    #[test]
    fn known_fnv() {
        // FNV-1a 64 of "a", as published.
        assert_eq!(code_key(b"a"), 0xaf63_dc4c_8601_ec8c);
    }
}
