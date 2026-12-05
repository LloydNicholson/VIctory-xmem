//! Console textures a GFX12 card can sample where the title put them.
//!
//! For 64- and 128-bit elements (every BC format) the console's GFX10.3
//! `SW_4KB_D` and `SW_64KB_D` address every byte of a whole mip chain as
//! GFX12 `4KB_2D` and `64KB_2D` do (Mesa addrlib harness,
//! `local/flashtest/tile/`; on the card: `tests/gfx12_probe.rs`). `_S`
//! modes and 32-bit elements differ: those keep the host copy.

use crate::texture::{Dimension, Swizzle, Texture, TextureDesc};

/// The GFX12 mode a texture is created in (patched RADV flags).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gfx12Mode {
    /// `ADDR3_4KB_2D`, for the console's `SW_4KB_D`.
    Kb4,
    /// `ADDR3_64KB_2D`, for the console's `SW_64KB_D`.
    Kb64,
}

/// What a placed texture's description says.
#[derive(Debug, Clone, Copy)]
pub struct Shape {
    pub dimension: Dimension,
    pub width: u32,
    pub height: u32,
    pub depth_or_array: u32,
    /// 0: the full chain.
    pub mips: u32,
    /// DXGI format number.
    pub format: u32,
    pub samples: u32,
    /// 0x100 | console swizzle mode (0: the library's pick, 1: linear).
    pub layout: u32,
    /// D3D12 resource flags.
    pub flags: u32,
}

/// How to make a texture that reads the title's bytes in place.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pick {
    pub mode: Gfx12Mode,
    /// `VkFormat` of the image (UNORM/UFLOAT member of the format's class).
    pub vk_format: u32,
    /// DXGI typeless format of the D3D12 resource, so UNORM and SRGB views both fit.
    pub typeless: u32,
    /// Mip levels, resolved (never 0).
    pub mips: u32,
    /// Bytes of the whole chain on the console.
    pub size: u64,
    pub alignment: u64,
}

/// `VkImageCreateFlags` bit the patched RADV reads (`radv_um.h`).
pub fn force_flag(mode: Gfx12Mode) -> u32 {
    match mode {
        Gfx12Mode::Kb4 => 0x2000_0000,
        Gfx12Mode::Kb64 => 0x4000_0000,
    }
}

/// The cache key of a placed texture: words 1 and 13 of its description
/// are the title's stack filler (as `resource::texture_at` treats them).
pub fn key(address: u64, desc: &[u32; 14]) -> (u64, [u32; 14]) {
    let mut k = *desc;
    k[1] = 0;
    k[13] = 0;
    (address, k)
}

/// DXGI BC format → (`VkFormat`, DXGI typeless).
pub(crate) fn bc(dxgi: u32) -> Option<(u32, u32)> {
    Some(match dxgi {
        70..=72 => (133, 70), // BC1_RGBA_UNORM_BLOCK
        73..=75 => (135, 73), // BC2_UNORM_BLOCK
        76..=78 => (137, 76), // BC3_UNORM_BLOCK
        79 | 80 => (139, 79), // BC4_UNORM_BLOCK
        81 => (140, 79),      // BC4_SNORM_BLOCK
        82 | 83 => (141, 82), // BC5_UNORM_BLOCK
        84 => (142, 82),      // BC5_SNORM_BLOCK
        94 | 95 => (143, 94), // BC6H_UFLOAT_BLOCK
        96 => (144, 94),      // BC6H_SFLOAT_BLOCK
        97..=99 => (145, 97), // BC7_UNORM_BLOCK
        _ => return None,
    })
}

/// A cheap first look at a placed texture's description words (the
/// title's `D3D12_RESOURCE_DESC`, see [`key`]): `false` for everything
/// [`pick`] would refuse for its kind (dimension, layout, format, slices,
/// samples, flags), without working out a layout. Most placed textures are
/// `_S` and stop here.
pub fn candidate(desc: &[u32; 14]) -> bool {
    desc[0] == 3
        && matches!(desc[11], 0x106 | 0x10a)
        && bc(desc[8]).is_some()
        && desc[7] & 0xffff == 1
        && desc[9] <= 1
        && desc[12] & 0x7 == 0
}

/// Why a placed texture is not [`candidate`], the first reason in
/// `candidate`'s order: its kind, then its tiling (the low byte of the
/// layout word is the console's swizzle mode: Z, S, D, R by mode % 4,
/// 0 linear), then its format.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Miss {
    /// A candidate.
    Fits,
    /// Not a 2D texture (1D, 3D).
    NotTex2d,
    /// More than one slice (an array or a cube).
    Array,
    /// More than one sample.
    Multisample,
    /// Render target, depth or unordered access.
    Writable,
    /// Linear tiling.
    Linear,
    /// `_Z` tiling (depth-style).
    Z,
    /// `_S` tiling.
    S,
    /// `_R` tiling.
    R,
    /// `_D` tiling other than `SW_4KB_D` / `SW_64KB_D` (256 B, `_T`, `_X`).
    DOther,
    /// `SW_4KB_D` / `SW_64KB_D`, but not a BC format.
    DNotBc,
}

/// [`Miss`] of a placed texture's description, and whether its format is BC.
pub fn miss(desc: &[u32; 14]) -> (Miss, bool) {
    let bc = bc(desc[8]).is_some();
    let why = if desc[0] != 3 {
        Miss::NotTex2d
    } else if desc[7] & 0xffff != 1 {
        Miss::Array
    } else if desc[9] > 1 {
        Miss::Multisample
    } else if desc[12] & 0x7 != 0 {
        Miss::Writable
    } else if matches!(desc[11], 0x106 | 0x10a) {
        if bc { Miss::Fits } else { Miss::DNotBc }
    } else {
        match desc[11] & 0xff {
            0 => Miss::Linear,
            mode => match mode % 4 {
                0 => Miss::Z,
                1 => Miss::S,
                2 => Miss::DOther,
                _ => Miss::R,
            },
        }
    };
    (why, bc)
}

/// A DXGI typeless BC format: not one a view can read through.
pub fn is_typeless_bc(dxgi: u32) -> bool {
    matches!(dxgi, 70 | 73 | 76 | 79 | 82 | 94 | 97)
}

/// `Some` if the card can sample this texture where the title put it.
pub fn pick(s: &Shape) -> Option<Pick> {
    const WRITABLE: u32 = 0x1 | 0x2 | 0x4; // render target, depth, unordered access
    if s.dimension != Dimension::Tex2d
        || s.depth_or_array != 1
        || s.samples > 1
        || s.flags & WRITABLE != 0
    {
        return None;
    }
    let (mode, swizzle) = match s.layout {
        0x106 => (Gfx12Mode::Kb4, Swizzle::SW_4KB_D),
        0x10a => (Gfx12Mode::Kb64, Swizzle::SW_64KB_D),
        _ => return None,
    };
    let (vk_format, typeless) = bc(s.format)?;
    let t = Texture::new(&TextureDesc {
        dimension: Dimension::Tex2d,
        width: s.width,
        height: s.height,
        depth_or_array: 1,
        mips: s.mips,
        format: s.format,
        samples: 1,
        swizzle,
    })
    .ok()?;
    let layout = &t.planes.first()?.layout;
    Some(Pick {
        mode,
        vk_format,
        typeless,
        mips: u32::try_from(layout.mips.len()).ok()?,
        size: t.size,
        alignment: t.alignment,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shape(layout: u32, format: u32, w: u32, h: u32) -> Shape {
        Shape {
            dimension: Dimension::Tex2d,
            width: w,
            height: h,
            depth_or_array: 1,
            mips: 0,
            format,
            samples: 1,
            layout,
            flags: 0,
        }
    }

    /// A placed texture's description words: 2D, one slice, one sample.
    fn desc(layout: u32, format: u32) -> [u32; 14] {
        let mut d = [0u32; 14];
        d[0] = 3;
        d[4] = 1024;
        d[6] = 1024;
        d[7] = 1 | 11 << 16;
        d[8] = format;
        d[9] = 1;
        d[11] = layout;
        d
    }

    #[test]
    fn a_miss_names_the_first_reason() {
        assert_eq!(miss(&desc(0x10a, 71)), (Miss::Fits, true));
        assert_eq!(miss(&desc(0x106, 98)), (Miss::Fits, true));
        assert_eq!(miss(&desc(0x109, 71)), (Miss::S, true));
        assert_eq!(miss(&desc(0x105, 28)), (Miss::S, false));
        assert_eq!(miss(&desc(0x10a, 28)), (Miss::DNotBc, false));
        assert_eq!(miss(&desc(0x100, 71)), (Miss::Linear, true));
        assert_eq!(miss(&desc(0x108, 71)), (Miss::Z, true));
        assert_eq!(miss(&desc(0x10b, 71)), (Miss::R, true));
        assert_eq!(miss(&desc(0x102, 71)), (Miss::DOther, true));
        assert_eq!(miss(&desc(0x11a, 71)), (Miss::DOther, true));
        let mut d = desc(0x10a, 71);
        d[7] = 6 | 11 << 16;
        assert_eq!(miss(&d), (Miss::Array, true));
        let mut d = desc(0x109, 71);
        d[0] = 4;
        assert_eq!(miss(&d), (Miss::NotTex2d, true));
        let mut d = desc(0x10a, 71);
        d[9] = 4;
        assert_eq!(miss(&d), (Miss::Multisample, true));
        let mut d = desc(0x10a, 71);
        d[12] = 1;
        assert_eq!(miss(&d), (Miss::Writable, true));
    }

    /// [`miss`] says `Fits` exactly when [`candidate`] takes a texture.
    #[test]
    fn a_miss_fits_only_candidates() {
        for layout in [0, 0x100, 0x102, 0x105, 0x106, 0x108, 0x109, 0x10a, 0x10b, 0x11a] {
            for format in [10, 28, 70, 71, 77, 83, 95, 98] {
                for (array, samples, flags, dim) in [(1, 1, 0, 3), (6, 1, 0, 3), (1, 4, 0, 3), (1, 1, 4, 3), (1, 1, 0, 4)] {
                    let mut d = desc(layout, format);
                    d[7] = array | 11 << 16;
                    d[9] = samples;
                    d[12] = flags;
                    d[0] = dim;
                    assert_eq!(miss(&d).0 == Miss::Fits, candidate(&d), "{d:?}");
                }
            }
        }
    }

    #[test]
    fn pick_takes_d_modes_of_bc() {
        let p = pick(&shape(0x10a, 71, 1024, 1024)).unwrap();
        assert_eq!(p.mode, Gfx12Mode::Kb64);
        assert_eq!((p.vk_format, p.typeless, p.mips), (133, 70, 11));
        let p = pick(&shape(0x106, 98, 512, 256)).unwrap();
        assert_eq!(p.mode, Gfx12Mode::Kb4);
        assert_eq!((p.vk_format, p.typeless), (145, 97));
    }

    #[test]
    fn pick_size_is_the_console_size() {
        // 1024² BC1, full chain, 4 KiB blocks: 512+128+32+8 KiB and one tail block.
        let p = pick(&shape(0x106, 71, 1024, 1024)).unwrap();
        assert_eq!(p.size, 700_416);
        assert_eq!(p.alignment, 4096);
    }

    #[test]
    fn pick_refuses_s_modes_and_default() {
        assert!(pick(&shape(0x105, 71, 1024, 1024)).is_none());
        assert!(pick(&shape(0x109, 71, 1024, 1024)).is_none());
        assert!(pick(&shape(0, 71, 1024, 1024)).is_none());
    }

    #[test]
    fn pick_refuses_non_bc() {
        assert!(pick(&shape(0x10a, 28, 1024, 1024)).is_none()); // R8G8B8A8_UNORM
        assert!(pick(&shape(0x10a, 10, 1024, 1024)).is_none()); // R16G16B16A16_FLOAT
    }

    #[test]
    fn pick_refuses_writable() {
        for flags in [1, 2, 4] {
            let mut s = shape(0x10a, 71, 1024, 1024);
            s.flags = flags;
            assert!(pick(&s).is_none(), "flags {flags}");
        }
    }

    #[test]
    fn pick_refuses_arrays_3d_msaa() {
        let mut s = shape(0x10a, 71, 256, 256);
        s.depth_or_array = 6;
        assert!(pick(&s).is_none());
        let mut s = shape(0x10a, 71, 256, 256);
        s.dimension = Dimension::Tex3d;
        assert!(pick(&s).is_none());
        let mut s = shape(0x10a, 71, 256, 256);
        s.samples = 4;
        assert!(pick(&s).is_none());
    }

    #[test]
    fn every_bc_format_maps() {
        let want = [
            (70, 133, 70), (71, 133, 70), (72, 133, 70),
            (73, 135, 73), (74, 135, 73), (75, 135, 73),
            (76, 137, 76), (77, 137, 76), (78, 137, 76),
            (79, 139, 79), (80, 139, 79), (81, 140, 79),
            (82, 141, 82), (83, 141, 82), (84, 142, 82),
            (94, 143, 94), (95, 143, 94), (96, 144, 94),
            (97, 145, 97), (98, 145, 97), (99, 145, 97),
        ];
        for (dxgi, vk, typeless) in want {
            assert_eq!(bc(dxgi), Some((vk, typeless)), "dxgi {dxgi}");
        }
    }

    #[test]
    fn in_place_key_ignores_filler() {
        let mut a = [0u32; 14];
        a[0] = 3;
        a[4] = 1024;
        a[11] = 0x10a;
        let mut b = a;
        b[1] = 0xdead;
        b[13] = 0xbeef;
        assert_eq!(key(0x1000, &a), key(0x1000, &b));
        let mut more_mips = a;
        more_mips[7] = 1 | 11 << 16;
        assert_ne!(key(0x1000, &a), key(0x1000, &more_mips));
    }

    fn words(layout: u32, format: u32) -> [u32; 14] {
        let mut d = [0u32; 14];
        d[0] = 3; // Texture2D
        d[4] = 1024;
        d[6] = 1024;
        d[7] = 1 | 11 << 16;
        d[8] = format;
        d[9] = 1;
        d[11] = layout;
        d
    }

    #[test]
    fn candidate_takes_what_pick_may_take() {
        assert!(candidate(&words(0x10a, 71)));
        assert!(candidate(&words(0x106, 98)));
    }

    #[test]
    fn candidate_turns_away_the_rest_without_layout_work() {
        assert!(!candidate(&words(0x105, 71)), "_S");
        assert!(!candidate(&words(0x10a, 28)), "not BC");
        let mut d = words(0x10a, 71);
        d[12] = 4;
        assert!(!candidate(&d), "unordered access");
        let mut d = words(0x10a, 71);
        d[7] = 6 | 11 << 16;
        assert!(!candidate(&d), "array");
        let mut d = words(0x10a, 71);
        d[0] = 4;
        assert!(!candidate(&d), "3D");
        let mut d = words(0x10a, 71);
        d[9] = 4;
        assert!(!candidate(&d), "MSAA");
    }

    #[test]
    fn typeless_formats_are_known() {
        for t in [70, 73, 76, 79, 82, 94, 97] {
            assert!(is_typeless_bc(t), "{t}");
        }
        for f in [71, 72, 98, 99, 83, 0] {
            assert!(!is_typeless_bc(f), "{f}");
        }
    }

    #[test]
    fn flags_are_the_driver_bits() {
        assert_eq!(force_flag(Gfx12Mode::Kb4), 0x2000_0000);
        assert_eq!(force_flag(Gfx12Mode::Kb64), 0x4000_0000);
    }
}
