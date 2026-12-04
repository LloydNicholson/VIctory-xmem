//! The patched RADV's forced GFX12 2D modes against the console's `_D`
//! layouts, on the card: `local/flashtest/tile/forceprobe.c` dumps images
//! the driver tiled; every block of every mip must be where the console
//! layout says. Run:
//! PROBE_DIR=/tmp/claude-1000/probe cargo test -p victory-formats --test gfx12_probe -- --ignored --nocapture

use victory_formats::texture::{Dimension, Swizzle, Texture, TextureDesc};

fn word(mip: u32, bx: u32, by: u32, k: u32) -> u32 {
    ((mip << 26) | (by << 13) | bx) ^ k.wrapping_mul(0x9e37_79b9)
}

#[test]
#[ignore = "needs forceprobe dumps from the card (PROBE_DIR)"]
fn forced_gfx12_matches_console_d() {
    let dir = std::env::var("PROBE_DIR").expect("PROBE_DIR");
    // (case, DXGI format, console swizzle, bytes per block, width, height)
    let cases = [
        ("bc1_4k_1024", 71, Swizzle::SW_4KB_D, 8u32, 1024u32, 1024u32),
        ("bc1_64k_1024", 71, Swizzle::SW_64KB_D, 8, 1024, 1024),
        ("bc7_4k_300x200", 98, Swizzle::SW_4KB_D, 16, 300, 200),
        ("bc7_64k_2048", 98, Swizzle::SW_64KB_D, 16, 2048, 2048),
        ("bc1_64k_4096x512", 71, Swizzle::SW_64KB_D, 8, 4096, 512),
    ];
    for (name, dxgi, swizzle, bpe, w, h) in cases {
        let raw = std::fs::read(format!("{dir}/{name}.bin")).expect(name);
        let t = Texture::new(&TextureDesc {
            dimension: Dimension::Tex2d,
            width: w,
            height: h,
            depth_or_array: 1,
            mips: 0,
            format: dxgi,
            samples: 1,
            swizzle,
        })
        .expect(name);
        let layout = &t.planes[0].layout;
        assert_eq!(raw.len() as u64, layout.size, "{name}: card size vs console size");
        for (m, mip) in layout.mips.iter().enumerate() {
            let pitch = mip.width as usize * bpe as usize;
            let mut linear = vec![0u8; pitch * mip.height as usize];
            let len = linear.len();
            layout.detile(&raw, m as u32, 0, &mut linear, pitch, len).expect(name);
            for by in 0..mip.height {
                for bx in 0..mip.width {
                    for k in 0..bpe / 4 {
                        let at = by as usize * pitch + bx as usize * bpe as usize + k as usize * 4;
                        let got = u32::from_le_bytes(linear[at..at + 4].try_into().unwrap());
                        assert_eq!(got, word(m as u32, bx, by, k), "{name} mip {m} block ({bx},{by}) word {k}");
                    }
                }
            }
        }
        println!("{name}: {} mips, {} bytes: every block in place", layout.mips.len(), layout.size);
    }
}
