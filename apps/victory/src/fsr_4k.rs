//! Series X SDR 4K profiles for the title's PC FidelityFX dispatch.
use anyhow::{Context, Result, ensure};
use victory_loader::PreparedImage;

const RETAIL_BUILD: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";
const SDR_MODE: u32 = 0x0615_c100;
const STOCK_SDR_MODE: [u8; 16] = [0, 15, 0, 0, 112, 8, 0, 0, 60, 0, 0, 0, 1, 0, 0, 0];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FsrPreset {
    Quality,
    Balanced,
    Performance,
}

impl FsrPreset {
    pub(super) fn requested() -> Result<Option<Self>> {
        match std::env::var("VICTORY_FSR_4K") {
            Err(std::env::VarError::NotPresent) => Ok(None),
            Ok(name) if name == "0" => Ok(None),
            Ok(name) => Self::from_name(&name.trim().to_ascii_lowercase())
                .map(Some)
                .with_context(|| {
                    format!("VICTORY_FSR_4K={name}: expected quality, balanced, performance or 0")
                }),
            Err(error) => Err(error.into()),
        }
    }

    pub(super) fn from_name(name: &str) -> Option<Self> {
        match name {
            "quality" => Some(Self::Quality),
            "balanced" => Some(Self::Balanced),
            "performance" => Some(Self::Performance),
            _ => None,
        }
    }

    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Quality => "quality",
            Self::Balanced => "balanced",
            Self::Performance => "performance",
        }
    }

    // AMD SDK FFX_UPSCALE_QUALITY_MODE values and ratios.
    pub(super) fn mode(self) -> u8 {
        match self {
            Self::Quality => 1,
            Self::Balanced => 2,
            Self::Performance => 3,
        }
    }

    pub(super) fn render_scale(self) -> f32 {
        match self {
            Self::Quality => 2.0 / 3.0,
            Self::Balanced => 1.0 / 1.7,
            Self::Performance => 0.5,
        }
    }

    #[cfg(test)]
    pub(super) fn render_size(self) -> [u32; 2] {
        render_size(STOCK_OUTPUT, self.render_scale())
    }
}

/// The title's stock Series X output, which an FSR session keeps unless
/// `VICTORY_FSR_OUTPUT` names another.
pub(super) const STOCK_OUTPUT: (u32, u32) = (3840, 2160);

/// `VICTORY_FSR_SCALE=<s>`, 0.5 to 1.0: the share of the output an FSR
/// session renders at, in place of its preset's (2/3, 1/1.7, 1/2). Pick
/// one that gives a whole render size: into 2560x1440, the Quality preset's
/// 2/3 is 1706.67 pixels wide (the title drops the fraction, so the two
/// axes scale differently); 0.75 renders exactly 1920x1080.
///
/// Shadow flicker, measured (2026-12-01; the opening spot by the car,
/// standing; 60 frames over 12 s grabbed from the window, brightness of the
/// road under the tree shadow): the shadow drops out every other grabbed
/// frame or so (frames with ~700 fewer draws) with the title's own upscaler
/// at 2560x1440 (2 runs) and 3840x2160 (1 run), and with FSR 4 into 4K and
/// ray tracing off (1 run); with FSR 4 into 4K and ray tracing on it stayed
/// (2 runs). So it is not FSR's: likely a shadow cache the title reuses
/// between frames that is not kept. Earlier notes here blamed the fractional
/// size, then FSR 4 (one same-spot look each); both were wrong.
pub(super) fn requested_scale() -> Result<Option<f32>> {
    scale_from(std::env::var("VICTORY_FSR_SCALE").ok().as_deref())
}

fn scale_from(spec: Option<&str>) -> Result<Option<f32>> {
    let Some(spec) = spec else { return Ok(None) };
    let scale: f32 = spec
        .trim()
        .parse()
        .ok()
        .filter(|s| (0.5..=1.0).contains(s))
        .with_context(|| format!("VICTORY_FSR_SCALE={spec}: expected 0.5 to 1.0"))?;
    Ok(Some(scale))
}

/// The size the title renders at for `output` and `scale`: it multiplies
/// the output size by the scale and drops the fraction.
pub(super) fn render_size(output: (u32, u32), scale: f32) -> [u32; 2] {
    [output.0 as f32, output.1 as f32].map(|size| (size * scale) as u32)
}

/// Whether `output` times `scale` is a whole number of pixels both ways.
pub(super) fn whole(output: (u32, u32), scale: f32) -> bool {
    [output.0, output.1].iter().all(|&size| (size as f32 * scale).fract() == 0.0)
}

/// `VICTORY_FSR_OUTPUT=<w>x<h>`: the output an FSR session upscales into,
/// one of the title's modes (e.g. 2560x1440: the post-processing and the
/// upscaling run at 1440p, not 4K). Unset: the stock 3840x2160.
///
/// Known: into 2560x1440 the HUD, menus and weapon wheel come out too big.
/// Not FSR's doing: without FSR (`VICTORY_OUTPUT`) they are too big at a
/// 1440p output as well, and more so at 1080p; only a 3840x2160 output
/// looked right. The title lays its UI out for the 4K output; not the
/// display it is told of (4K either way). Where it takes that size is not
/// found yet.
pub(super) fn requested_output() -> Result<(u32, u32)> {
    output_from(std::env::var("VICTORY_FSR_OUTPUT").ok().as_deref())
}

fn output_from(spec: Option<&str>) -> Result<(u32, u32)> {
    match spec {
        None => Ok(STOCK_OUTPUT),
        Some(spec) => victory_loader::resolution::parse_output(spec).with_context(|| {
            format!(
                "VICTORY_FSR_OUTPUT={spec}: expected one of the title's modes: 3840x2160, 2560x1440, 1920x1080, 1664x936, 1280x720"
            )
        }),
    }
}

pub(super) fn prepare_fsr_4k(
    image: &mut PreparedImage,
    preset: FsrPreset,
    output: (u32, u32),
    scale: f32,
) -> Result<()> {
    // The stock FSR branch loads 2/3; any other scale is a private literal.
    let custom = scale != 2.0 / 3.0;
    ensure!(
        image.original_hash.to_hex().as_str() == RETAIL_BUILD,
        "FSR at 4K is unavailable for this retail game build"
    );
    ensure!(
        *field::<16>(image, SDR_MODE)? == STOCK_SDR_MODE,
        "Unexpected Series X SDR mode"
    );
    ensure!(
        *field::<4>(image, 0x0615_d95c)? == (2.0f32 / 3.0).to_le_bytes(),
        "Unexpected Series X FSR scene scale"
    );
    ensure!(
        *field::<8>(image, 0x007e_9421)? == [0xb8, 6, 0, 0, 0, 0x0f, 0x45, 0xc1],
        "Unexpected Series X temporal renderer selection"
    );
    ensure!(
        *field::<14>(image, 0x028e_f69a)?
            == [
                0x0f, 0xb6, 0xc0, 0x41, 0x89, 0x86, 0x90, 0, 0, 0, 0x84, 0xc0, 0x75, 0x0a
            ],
        "Unexpected Series X FSR render size selection"
    );
    const NATIVE_LOAD: u32 = 0x028e_f6a8;
    const QUALITY_LOAD: u32 = 0x028e_f6b2;
    if custom {
        ensure!(
            *field::<10>(image, NATIVE_LOAD)?
                == [0xc5, 0xfa, 0x10, 0x05, 0x28, 0x78, 0x6d, 0x03, 0xeb, 0x08]
                && *field::<8>(image, QUALITY_LOAD)?
                    == [0xc5, 0xfa, 0x10, 0x05, 0xa2, 0xe2, 0x86, 0x03],
            "Unexpected Series X FSR scale instructions"
        );
    }
    // The original selector has already run its capability check. An
    // explicit FSR session uses renderer 7 every time it queries this.
    *field::<8>(image, 0x007e_9421)? = [0xb8, 7, 0, 0, 0, 0x90, 0x90, 0x90];
    // Record the SDK mode and jump to the scaled-scene branch.
    *field::<14>(image, 0x028e_f69a)? = [
        0xb8,
        preset.mode(),
        0,
        0,
        0,
        0x41,
        0x89,
        0x86,
        0x90,
        0,
        0,
        0,
        0xeb,
        0x0a,
    ];
    if custom {
        // The jump makes the native-scale instruction unreachable. Reuse
        // its RIP operand bytes for a private literal, leaving the constants
        // used by other passes unchanged.
        let local_scale = NATIVE_LOAD + 4;
        *field::<4>(image, local_scale)? = scale.to_le_bytes();
        let displacement = local_scale as i32 - (QUALITY_LOAD as i32 + 8);
        *field::<4>(image, QUALITY_LOAD + 4)? = displacement.to_le_bytes();
    }
    tracing::info!(
        renderer = 7,
        preset = preset.name(),
        quality = preset.mode(),
        scale,
        expected_render = ?render_size(output, scale),
        output = ?[output.0, output.1],
        "Selected Series X FSR with the stock 4K frontend"
    );
    if !whole(output, scale) {
        tracing::warn!(
            scale,
            output = ?[output.0, output.1],
            "FSR: the render size is not a whole number of pixels (the title drops the fraction, so the axes scale differently): pick VICTORY_FSR_SCALE so that it is, e.g. 0.75 into 2560x1440"
        );
    }
    Ok(())
}

fn field<const N: usize>(image: &mut PreparedImage, rva: u32) -> Result<&mut [u8; N]> {
    let offset = image
        .info
        .rva_to_file_offset(rva)
        .context("Display profile field missing")? as usize;
    image
        .bytes
        .get_mut(offset..offset + N)
        .context("Incomplete display profile field")?
        .try_into()
        .context("Invalid display profile field length")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fsr_output_defaults_to_4k_and_takes_the_titles_modes() {
        assert_eq!(output_from(None).unwrap(), (3840, 2160));
        assert_eq!(output_from(Some("2560x1440")).unwrap(), (2560, 1440));
        assert!(output_from(Some("1600x900")).is_err());
        assert_eq!(render_size((2560, 1440), 2.0 / 3.0), [1706, 960]);
        assert_eq!(render_size((2560, 1440), 0.5), [1280, 720]);
        assert_eq!(render_size((2560, 1440), 0.75), [1920, 1080]);
        assert_eq!(FsrPreset::Quality.render_size(), [2560, 1440]);
        // Quality into 1440p is 1706.67 wide; 0.75 is whole.
        assert!(!whole((2560, 1440), 2.0 / 3.0));
        assert!(whole((2560, 1440), 0.75));
        assert!(whole((2560, 1440), 0.5));
        assert!(whole((3840, 2160), 2.0 / 3.0));
        assert_eq!(scale_from(None).unwrap(), None);
        assert_eq!(scale_from(Some("0.75")).unwrap(), Some(0.75));
        assert!(scale_from(Some("0.3")).is_err());
    }

    #[test]
    fn fsr_presets_leave_the_stock_scanout_and_settings_viewport() {
        let Some(path) = std::env::var_os("VICTORY_DISPLAY_PROFILE_TEST_IMAGE") else {
            return;
        };
        let bytes = std::fs::read(path).unwrap();
        for (preset, size) in [
            (FsrPreset::Quality, [2560, 1440]),
            (FsrPreset::Balanced, [2258, 1270]),
            (FsrPreset::Performance, [1920, 1080]),
        ] {
            let mut image = victory_loader::prepare(&bytes).unwrap();
            let scanout = *field::<5>(&mut image, 0x0247_ad4a).unwrap();
            let settings = *field::<8>(&mut image, 0x0580_48d4).unwrap();
            prepare_fsr_4k(&mut image, preset, STOCK_OUTPUT, preset.render_scale()).unwrap();
            assert_eq!(*field::<16>(&mut image, SDR_MODE).unwrap(), STOCK_SDR_MODE);
            assert_eq!(*field::<5>(&mut image, 0x0247_ad4a).unwrap(), scanout);
            assert_eq!(*field::<8>(&mut image, 0x0580_48d4).unwrap(), settings);
            assert_eq!(
                *field::<4>(&mut image, 0x007e_9422).unwrap(),
                7u32.to_le_bytes()
            );
            assert_eq!(
                *field::<4>(&mut image, 0x028e_f69b).unwrap(),
                u32::from(preset.mode()).to_le_bytes()
            );
            assert_eq!(preset.render_size(), size);
            let disp = i32::from_le_bytes(*field::<4>(&mut image, 0x028e_f6b6).unwrap());
            let reference = 0x028e_f6ba_u32.wrapping_add_signed(disp);
            let scale = f32::from_le_bytes(*field::<4>(&mut image, reference).unwrap());
            assert_eq!([3840.0, 2160.0].map(|w| (w * scale) as u32), size);
        }
    }
}
