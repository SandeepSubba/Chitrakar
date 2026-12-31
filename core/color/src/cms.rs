//! ICC color management, built on moxcms (pure Rust, wasm-compatible; see
//! docs/spikes/color-management.md for the moxcms-vs-lcms2 decision).
//!
//! Two jobs today:
//! - **Import normalization**: pixels arriving with an embedded ICC profile
//!   are converted to sRGB once at the import edge, so the rest of the
//!   engine keeps exactly one internal encoding.
//! - **CMYK documents**: a press profile turns authored CMYK ink values into
//!   working-space color for compositing and proofing, replacing the naive
//!   preview formula whenever a profile is set.

use crate::{srgb_to_linear, LinearRgba};
use moxcms::{ColorProfile, DataColorSpace, Layout, TransformF32Executor, TransformOptions};
use std::sync::Arc;

/// A profile read, but not one whose table says a tag ends past what four
/// bytes can count to: the reader adds the two up unasked, which wraps round
/// where a pointer is that wide, and one damaged length in a picture's profile
/// stopped the engine in the browser.
fn read_profile(icc: &[u8]) -> Result<ColorProfile, moxcms::CmsError> {
    let word = |at: usize| {
        icc.get(at..at + 4)
            .map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    };
    let tags = word(128).unwrap_or(0) as usize;
    let table = icc.get(132..).unwrap_or(&[]).chunks_exact(12).take(tags);
    for tag in table {
        let part = |at: usize| u32::from_be_bytes([tag[at], tag[at + 1], tag[at + 2], tag[at + 3]]);
        if part(4).checked_add(part(8)).is_none() {
            return Err(moxcms::CmsError::InvalidProfile);
        }
    }
    ColorProfile::new_from_slice(icc)
}

/// Convert RGBA8 pixels tagged with an embedded ICC profile into sRGB, in
/// place. Returns false (pixels untouched) when the profile doesn't parse,
/// isn't an RGB profile, or is already sRGB-equivalent enough to skip.
pub fn normalize_rgba8_to_srgb(icc: &[u8], pixels: &mut [u8]) -> bool {
    let Ok(profile) = read_profile(icc) else {
        return false;
    };
    if profile.color_space == DataColorSpace::Gray {
        // Only a grey picture is read through a grey profile. A colour one
        // carrying one is mislabelled, and is taken as its colours say —
        // as a browser takes it: read through the grey, (200, 100, 50)
        // came in as (229, 229, 229).
        let grey = pixels.chunks_exact(4).all(|p| p[0] == p[1] && p[1] == p[2]);
        return grey && normalize_grey(&profile, pixels);
    }
    if profile.color_space != DataColorSpace::Rgb {
        return false;
    }
    rgb_through(&profile, pixels)
}

/// RGBA8 pixels in Adobe RGB, which a camera set to it says in a JPEG's EXIF
/// and gives no profile for, into sRGB, in place.
pub fn adobe_rgba8_to_srgb(pixels: &mut [u8]) {
    rgb_through(&ColorProfile::new_adobe_rgb(), pixels);
}

/// Pixels of light already put on sRGB's curve — a 32-bit picture's,
/// which Photoshop takes to be light whatever its profile's curve says —
/// taken from the profile's primaries to sRGB's. Left alone, a linear
/// ProPhoto picture came in as though it were sRGB, its red 203 for 255.
/// Its curve is not used (the light is on sRGB's already); a profile of
/// tables rather than primaries is passed over.
pub fn normalize_light_rgba8_to_srgb(icc: &[u8], pixels: &mut [u8]) -> bool {
    let Ok(mut profile) = read_profile(icc) else {
        return false;
    };
    if profile.color_space != DataColorSpace::Rgb
        || profile.lut_a_to_b_perceptual.is_some()
        || profile.lut_a_to_b_colorimetric.is_some()
        || profile.lut_a_to_b_saturation.is_some()
        || profile.red_trc.is_none()
    {
        return false;
    }
    let srgb = ColorProfile::new_srgb();
    profile.red_trc = srgb.red_trc.clone();
    profile.green_trc = srgb.green_trc.clone();
    profile.blue_trc = srgb.blue_trc.clone();
    profile.cicp = None;
    rgb_through(&profile, pixels)
}

/// RGBA pixels taken through an RGB profile to sRGB, a piece at a time.
fn rgb_through(profile: &ColorProfile, pixels: &mut [u8]) -> bool {
    let srgb = ColorProfile::new_srgb();
    // A photograph saved in sRGB with the profile written into the file —
    // which is what a browser's own encoder does, and many cameras — is
    // sRGB already. Taken through the transform it came out the same and
    // cost the time of a pass over every pixel and a copy of all of them.
    if is_srgb_already(profile, &srgb) {
        return false;
    }
    let Ok(transform) = profile.create_transform_8bit(
        Layout::Rgba,
        &srgb,
        Layout::Rgba,
        TransformOptions::default(),
    ) else {
        return false;
    };
    // A piece at a time rather than through a copy of the whole picture:
    // a phone's photograph is usually Display P3, so this is the road it
    // takes, and a copy of a 12-megapixel one was 48 MB more at the
    // moment of opening it, on the device that can least spare it.
    const PIECE: usize = 64 * 1024;
    let mut src = vec![0u8; PIECE.min(pixels.len())];
    for piece in pixels.chunks_mut(PIECE) {
        let src = &mut src[..piece.len()];
        src.copy_from_slice(piece);
        if transform.transform(src, piece).is_err() {
            return false;
        }
    }
    true
}

/// A grey picture, decoded to RGBA with its grey in all three, taken
/// through its own grey profile to sRGB. A grey profile whose curve is
/// not sRGB's — a linear one, Photoshop's Dot Gain 20% — came in with the
/// grey read as sRGB's, 127 where a browser shows 187, and nothing said.
fn normalize_grey(profile: &ColorProfile, pixels: &mut [u8]) -> bool {
    let srgb = ColorProfile::new_srgb();
    let Ok(transform) = profile.create_transform_8bit(
        Layout::GrayAlpha,
        &srgb,
        Layout::Rgba,
        TransformOptions::default(),
    ) else {
        return false;
    };
    const PIECE: usize = 64 * 1024;
    let mut grey = vec![0u8; (PIECE / 4) * 2];
    for piece in pixels.chunks_mut(PIECE) {
        let n = piece.len() / 4;
        let grey = &mut grey[..n * 2];
        for (g, p) in grey.chunks_exact_mut(2).zip(piece.chunks_exact(4)) {
            g[0] = p[0];
            g[1] = p[3];
        }
        if transform.transform(grey, &mut piece[..n * 4]).is_err() {
            return false;
        }
    }
    true
}

/// Whether a profile says what sRGB says: a matrix and three curves, the
/// matrix's primaries and white within a two-thousandth of sRGB's (a
/// profile's numbers are fixed point, and every maker of an sRGB profile
/// rounds them its own way), and each curve within a ten-thousandth of
/// sRGB's at every one of a thousand points along it — which is closer
/// than eight bits can show.
fn is_srgb_already(profile: &ColorProfile, srgb: &ColorProfile) -> bool {
    if !profile.is_matrix_shaper() {
        return false;
    }
    let near = |a: &moxcms::Xyzd, b: &moxcms::Xyzd| {
        (a.x - b.x).abs() < 2e-3 && (a.y - b.y).abs() < 2e-3 && (a.z - b.z).abs() < 2e-3
    };
    if !(near(&profile.red_colorant, &srgb.red_colorant)
        && near(&profile.green_colorant, &srgb.green_colorant)
        && near(&profile.blue_colorant, &srgb.blue_colorant)
        && near(&profile.white_point, &srgb.white_point))
    {
        return false;
    }
    let curves = [
        (&profile.red_trc, &srgb.red_trc),
        (&profile.green_trc, &srgb.green_trc),
        (&profile.blue_trc, &srgb.blue_trc),
    ];
    curves.iter().all(|(theirs, ours)| {
        let (Some(theirs), Some(ours)) = (theirs, ours) else {
            return false;
        };
        let (Ok(theirs), Ok(ours)) = (theirs.make_linear_evaluator(), ours.make_linear_evaluator())
        else {
            return false;
        };
        (0..=1000).all(|i| {
            let x = i as f32 / 1000.0;
            (theirs.evaluate_value(x) - ours.evaluate_value(x)).abs() < 1e-4
        })
    })
}

/// A monitor's own profile, as the transform the screen wants: sRGB in,
/// that display's numbers out.
///
/// Everything in the engine is sRGB by the time it is presented, and a
/// screen that is not sRGB will show those numbers as its own — a
/// wide-gamut display draws sRGB's red at its own red, which is a good
/// deal further out. Converting here is what makes a picture look the
/// same on that screen as on a plain one; a display already sRGB needs
/// none of it.
///
/// A view setting rather than a document one: it belongs to the machine
/// the document is being looked at on, so it is never saved with the
/// file and never applied to what is exported.
#[derive(Clone)]
pub struct DisplayCms {
    transform: Arc<moxcms::Transform8BitExecutor>,
}

impl std::fmt::Debug for DisplayCms {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("DisplayCms")
    }
}

impl DisplayCms {
    /// Parse ICC bytes; errors unless the profile's device space is RGB,
    /// since a monitor is an RGB device.
    pub fn new(icc: &[u8]) -> Result<Self, String> {
        let profile = read_profile(icc).map_err(|e| format!("{e:?}"))?;
        if profile.color_space != DataColorSpace::Rgb {
            return Err(format!(
                "profile device space is {:?}, expected RGB",
                profile.color_space
            ));
        }
        let srgb = ColorProfile::new_srgb();
        let transform = srgb
            .create_transform_8bit(
                Layout::Rgba,
                &profile,
                Layout::Rgba,
                TransformOptions::default(),
            )
            .map_err(|e| format!("{e:?}"))?;
        Ok(Self { transform })
    }

    /// Take presented sRGB pixels to the display's own numbers, in place.
    /// Alpha rides through untouched. Pixels are left alone rather than
    /// corrupted if the transform refuses them.
    pub fn to_display_rgba8(&self, pixels: &mut [u8]) {
        let src = pixels.to_vec();
        let _ = self.transform.transform(&src, pixels);
    }
}

/// A parsed CMYK press profile with a cached CMYK→sRGB transform, used for
/// authored CMYK colors in documents that carry a profile.
#[derive(Clone)]
pub struct CmykCms {
    transform: Arc<TransformF32Executor>,
}

impl std::fmt::Debug for CmykCms {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CmykCms")
    }
}

/// No press profile is larger than this — the largest, with every table at
/// its finest, are a few megabytes — and one a document can be given is
/// one a saved file brings back.
pub const PROFILE_MOST: usize = 64 << 20;

impl CmykCms {
    /// Parse ICC bytes; errors unless the profile's device space is CMYK.
    pub fn new(icc: &[u8]) -> Result<Self, String> {
        if icc.len() > PROFILE_MOST {
            return Err(format!(
                "it is {} MB, past the {} MB a press profile may be",
                icc.len() >> 20,
                PROFILE_MOST >> 20
            ));
        }
        let profile = read_profile(icc).map_err(|e| format!("{e:?}"))?;
        if profile.color_space != DataColorSpace::Cmyk {
            return Err(format!(
                "profile device space is {:?}, expected CMYK",
                profile.color_space
            ));
        }
        let srgb = ColorProfile::new_srgb();
        let transform = profile
            .create_transform_f32(
                Layout::Rgba,
                &srgb,
                Layout::Rgb,
                TransformOptions::default(),
            )
            .map_err(|e| format!("{e:?}"))?;
        Ok(Self { transform })
    }

    /// Ink coverage (0..=1 each) → premultiplied linear working color.
    pub fn to_working(&self, c: f32, m: f32, y: f32, k: f32, alpha: f32) -> LinearRgba {
        let src = [c, m, y, k];
        let mut dst = [0f32; 3];
        if self.transform.transform(&src, &mut dst).is_err() {
            return LinearRgba::TRANSPARENT;
        }
        LinearRgba {
            r: srgb_to_linear(dst[0].clamp(0.0, 1.0)) * alpha,
            g: srgb_to_linear(dst[1].clamp(0.0, 1.0)) * alpha,
            b: srgb_to_linear(dst[2].clamp(0.0, 1.0)) * alpha,
            a: alpha,
        }
    }
}

/// Soft-proofing transform: round-trips display pixels through a CMYK press
/// profile (sRGB → press → sRGB) so the screen shows what the press can
/// actually reproduce, with optional out-of-gamut marking.
#[derive(Clone)]
pub struct ProofCms {
    to_press: Arc<TransformF32Executor>,
    from_press: Arc<TransformF32Executor>,
}

impl std::fmt::Debug for ProofCms {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ProofCms")
    }
}

/// Channel delta (0..=1) beyond which a round-tripped pixel counts as
/// out-of-gamut for the warning overlay.
const GAMUT_TOLERANCE: f32 = 0.04;
/// Neutral grey painted over out-of-gamut pixels (Photoshop convention).
const GAMUT_MARK: [u8; 3] = [128, 128, 128];

impl ProofCms {
    /// Parse ICC bytes; errors unless the profile's device space is CMYK.
    pub fn new(icc: &[u8]) -> Result<Self, String> {
        let profile = read_profile(icc).map_err(|e| format!("{e:?}"))?;
        if profile.color_space != DataColorSpace::Cmyk {
            return Err(format!(
                "profile device space is {:?}, expected CMYK",
                profile.color_space
            ));
        }
        let srgb = ColorProfile::new_srgb();
        let to_press = srgb
            .create_transform_f32(
                Layout::Rgb,
                &profile,
                Layout::Rgba,
                TransformOptions::default(),
            )
            .map_err(|e| format!("{e:?}"))?;
        let from_press = profile
            .create_transform_f32(
                Layout::Rgba,
                &srgb,
                Layout::Rgb,
                TransformOptions::default(),
            )
            .map_err(|e| format!("{e:?}"))?;
        Ok(Self {
            to_press,
            from_press,
        })
    }

    /// Proof RGBA8 pixels in place. With `gamut_warn`, pixels whose
    /// round-trip moves more than the tolerance are painted neutral grey
    /// instead. Alpha is untouched.
    pub fn proof_rgba8(&self, pixels: &mut [u8], gamut_warn: bool) {
        // Chunked so temporaries stay small on big frames.
        const CHUNK: usize = 16 * 1024;
        let mut rgb = Vec::with_capacity(CHUNK * 3);
        let mut press = vec![0f32; CHUNK * 4];
        let mut back = vec![0f32; CHUNK * 3];
        for chunk in pixels.chunks_mut(CHUNK * 4) {
            let n = chunk.len() / 4;
            rgb.clear();
            // A press prints on paper: what is see-through is seen over
            // white, as the separation lays it down, and proofed as that.
            // Proofed as its own colour, a red faded to 30% on a page with
            // no ground showed redder than it prints and was flagged out
            // of gamut, where the same tint over a white shape was not.
            for px in chunk.as_chunks_mut::<4>().0.iter_mut() {
                if px[3] < 255 {
                    let a = px[3] as f32 / 255.0;
                    // Laid on the white as the separation lays it
                    // (`export_cmyk_tiff`) and the JPEG does: as shown,
                    // not in linear light, which proofed a soft shadow
                    // forty levels paler than the JPEG of the page.
                    for c in &mut px[..3] {
                        let shown = *c as f32 / 255.0 * a + (1.0 - a);
                        *c = (shown.clamp(0.0, 1.0) * 255.0).round() as u8;
                    }
                    px[3] = 255;
                }
                rgb.extend_from_slice(&[
                    px[0] as f32 / 255.0,
                    px[1] as f32 / 255.0,
                    px[2] as f32 / 255.0,
                ]);
            }
            if self
                .to_press
                .transform(&rgb, &mut press[..n * 4])
                .and_then(|_| {
                    self.from_press
                        .transform(&press[..n * 4], &mut back[..n * 3])
                })
                .is_err()
            {
                return; // leave pixels unproofed rather than corrupt them
            }
            for (i, px) in chunk.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                let proofed = &back[i * 3..i * 3 + 3];
                let out_of_gamut =
                    (0..3).any(|k| (proofed[k] - rgb[i * 3 + k]).abs() > GAMUT_TOLERANCE);
                if gamut_warn && out_of_gamut {
                    px[0..3].copy_from_slice(&GAMUT_MARK);
                } else {
                    for k in 0..3 {
                        px[k] = (proofed[k].clamp(0.0, 1.0) * 255.0).round() as u8;
                    }
                }
            }
        }
    }
}

/// sRGB → CMYK separation through a press profile: the transform print
/// export needs, turning composite color into the ink values a press lays
/// down.
#[derive(Clone)]
pub struct RgbToCmyk {
    transform: Arc<TransformF32Executor>,
}

impl std::fmt::Debug for RgbToCmyk {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RgbToCmyk")
    }
}

impl RgbToCmyk {
    /// Parse ICC bytes; errors unless the profile's device space is CMYK.
    pub fn new(icc: &[u8]) -> Result<Self, String> {
        let profile = read_profile(icc).map_err(|e| format!("{e:?}"))?;
        if profile.color_space != DataColorSpace::Cmyk {
            return Err(format!(
                "profile device space is {:?}, expected CMYK",
                profile.color_space
            ));
        }
        let srgb = ColorProfile::new_srgb();
        let transform = srgb
            .create_transform_f32(
                Layout::Rgb,
                &profile,
                Layout::Rgba,
                TransformOptions::default(),
            )
            .map_err(|e| format!("{e:?}"))?;
        Ok(Self { transform })
    }

    /// Separate non-linear sRGB triples (0..=1) into 8-bit CMYK quads.
    pub fn separate(&self, srgb: &[f32]) -> Result<Vec<u8>, String> {
        let pixels = srgb.len() / 3;
        let mut ink = vec![0f32; pixels * 4];
        self.transform
            .transform(srgb, &mut ink)
            .map_err(|e| format!("{e:?}"))?;
        Ok(ink
            .into_iter()
            .map(|v| (v.clamp(0.0, 1.0) * 255.0).round() as u8)
            .collect())
    }
}

/// Display P3 profile bytes — used by tests and (later) for assigning
/// well-known profiles without shipping .icc files.
pub fn display_p3_profile_bytes() -> Vec<u8> {
    ColorProfile::new_display_p3()
        .encode()
        .expect("encoding a built-in profile cannot fail")
}

#[cfg(test)]
mod tests {
    /// A tag that says it ends past what four bytes count to is no profile,
    /// for a picture or a press; one that only ends past the file is as it was.
    #[test]
    fn a_profile_with_a_length_past_counting_is_refused() {
        let icc = ColorProfile::new_srgb().encode().unwrap();
        let tags = u32::from_be_bytes(icc[128..132].try_into().unwrap()) as usize;
        assert!(read_profile(&icc).is_ok());
        for k in 0..tags {
            let mut bad = icc.clone();
            let at = 132 + k * 12 + 8;
            bad[at..at + 4].copy_from_slice(&[0xff; 4]);
            assert!(read_profile(&bad).is_err());
            assert!(!normalize_rgba8_to_srgb(&bad, &mut [200, 100, 50, 255]));
        }
        for cut in 0..icc.len().min(400) {
            let _ = read_profile(&icc[..cut]);
        }
    }

    #[test]
    fn a_grey_picture_goes_through_its_grey_profile() {
        // A linear grey (gamma 1): 128 of it is half the light, which sRGB
        // writes as about 188. Read as sRGB's own curve it stayed 128.
        let icc = ColorProfile::new_gray_with_gamma(1.0).encode().unwrap();
        let mut px = vec![128u8, 128, 128, 255, 0, 0, 0, 200];
        assert!(normalize_rgba8_to_srgb(&icc, &mut px));
        assert!(
            (185..=190).contains(&px[0]) && px[0] == px[1] && px[1] == px[2],
            "{px:?}"
        );
        assert_eq!(px[3], 255);
        assert_eq!(&px[4..], &[0, 0, 0, 200]);
        // A colour picture that carries a grey profile keeps its colours.
        let mut colour = vec![200u8, 100, 50, 255];
        assert!(!normalize_rgba8_to_srgb(&icc, &mut colour));
        assert_eq!(colour, [200, 100, 50, 255]);
    }

    use super::*;

    #[test]
    fn p3_pixels_normalize_into_srgb() {
        let icc = display_p3_profile_bytes();
        // A saturated but in-gamut color: its sRGB coordinates differ
        // measurably from its P3 coordinates.
        let mut px = vec![200u8, 100, 50, 255];
        assert!(normalize_rgba8_to_srgb(&icc, &mut px));
        assert_eq!(px[3], 255, "alpha preserved");
        let moved =
            (px[0] as i32 - 200).abs() + (px[1] as i32 - 100).abs() + (px[2] as i32 - 50).abs();
        assert!(moved > 10, "P3 color must convert, got {px:?}");

        // Neutral grey is gamut-safe and must survive (small tolerance).
        let mut grey = vec![128u8, 128, 128, 255];
        assert!(normalize_rgba8_to_srgb(&icc, &mut grey));
        for ch in &grey[0..3] {
            assert!((*ch as i32 - 128).abs() <= 2, "grey shifted: {grey:?}");
        }
    }

    /// A picture whose profile is sRGB's is left as it is — the same
    /// bytes, and no pass over them — and one in Display P3 is carried
    /// across a piece at a time to what the whole of it at once gives.
    #[test]
    fn srgb_is_left_alone_and_p3_is_converted_in_pieces() {
        let srgb = ColorProfile::new_srgb().encode().unwrap();
        let mut px: Vec<u8> = (0..4000u32)
            .flat_map(|i| [(i * 7) as u8, (i * 13) as u8, (i * 29) as u8, 255])
            .collect();
        let before = px.clone();
        assert!(
            !normalize_rgba8_to_srgb(&srgb, &mut px),
            "nothing to do for sRGB"
        );
        assert_eq!(px, before);

        // Bigger than a piece, and not a whole number of them.
        let n = 70_001usize;
        let mut big: Vec<u8> = (0..n as u32)
            .flat_map(|i| {
                [
                    (i * 7) as u8,
                    (i * 13) as u8,
                    (i * 29) as u8,
                    (i % 256) as u8,
                ]
            })
            .collect();
        let original = big.clone();
        let p3 = display_p3_profile_bytes();
        assert!(normalize_rgba8_to_srgb(&p3, &mut big));
        let whole = ColorProfile::new_from_slice(&p3)
            .unwrap()
            .create_transform_8bit(
                Layout::Rgba,
                &ColorProfile::new_srgb(),
                Layout::Rgba,
                TransformOptions::default(),
            )
            .unwrap();
        let mut at_once = vec![0u8; original.len()];
        whole.transform(&original, &mut at_once).unwrap();
        assert_eq!(big, at_once, "in pieces is the same as all at once");
        assert_ne!(big, original, "and P3 did move");
    }

    #[test]
    fn garbage_and_wrong_space_profiles_are_rejected() {
        let mut px = vec![1u8, 2, 3, 4];
        assert!(!normalize_rgba8_to_srgb(b"not an icc profile", &mut px));
        assert_eq!(px, [1, 2, 3, 4]);
        assert!(CmykCms::new(&display_p3_profile_bytes()).is_err());
    }

    /// Needs a real press profile (CHITRAKAR_TEST_CMYK_ICC), like the other
    /// CMYK tests.
    #[test]
    fn soft_proof_clamps_saturated_colors_and_marks_gamut() {
        let Ok(path) = std::env::var("CHITRAKAR_TEST_CMYK_ICC") else {
            eprintln!("skipped: set CHITRAKAR_TEST_CMYK_ICC to run");
            return;
        };
        let icc = std::fs::read(path).unwrap();
        let proof = ProofCms::new(&icc).unwrap();

        // Saturated blue is far outside a press gamut; near-white paper
        // tone is reproducible.
        let mut px = vec![0u8, 0, 255, 255, /**/ 240, 240, 238, 255];
        proof.proof_rgba8(&mut px, false);
        assert_ne!(&px[0..3], &[0, 0, 255], "saturated blue must shift");
        assert_eq!(px[3], 255, "alpha untouched");
        let paper_delta: i32 = (px[4] as i32 - 240).abs() + (px[5] as i32 - 240).abs();
        assert!(paper_delta < 30, "printable tone survives: {:?}", &px[4..7]);

        // Gamut warning paints the unprintable pixel grey.
        let mut px = vec![0u8, 0, 255, 255];
        proof.proof_rgba8(&mut px, true);
        assert_eq!(&px[0..3], &[128, 128, 128], "gamut mark applied");

        // A faded red on bare paper is proofed as the tint it prints, the
        // same as that tint laid over white as it is shown (as the JPEG
        // and the separation lay it), and is not flagged.
        let a = 77u8;
        let g = ((1.0 - a as f32 / 255.0) * 255.0).round() as u8;
        let tint = [255, g, g, 255];
        let mut faded = vec![255u8, 0, 0, a];
        proof.proof_rgba8(&mut faded, true);
        let mut over_white = tint.to_vec();
        proof.proof_rgba8(&mut over_white, true);
        assert_eq!(faded, over_white, "proofed over paper");

        assert!(ProofCms::new(&display_p3_profile_bytes()).is_err());
    }

    /// Full CMYK verification needs a real press profile, which is not
    /// redistributable in this repo. Point CHITRAKAR_TEST_CMYK_ICC at any
    /// CMYK .icc (e.g. ghostscript's default_cmyk.icc) to run this.
    #[test]
    fn cmyk_profile_converts_ink_to_color() {
        let Ok(path) = std::env::var("CHITRAKAR_TEST_CMYK_ICC") else {
            eprintln!("skipped: set CHITRAKAR_TEST_CMYK_ICC to run");
            return;
        };
        let icc = std::fs::read(path).unwrap();
        let cms = CmykCms::new(&icc).unwrap();

        // 100% cyan must come out as a cyan-ish blue-green, not pure #00FFFF.
        let cyan = cms.to_working(1.0, 0.0, 0.0, 0.0, 1.0).to_srgb8();
        assert!(cyan[0] < 60 && cyan[2] > 150, "cyan looks wrong: {cyan:?}");
        // Paper white (no ink) is near-white.
        let paper = cms.to_working(0.0, 0.0, 0.0, 0.0, 1.0).to_srgb8();
        assert!(paper[0] > 230 && paper[1] > 230 && paper[2] > 230);
        // 100K is a dark grey/black.
        let black = cms.to_working(0.0, 0.0, 0.0, 1.0, 1.0).to_srgb8();
        assert!(black[0] < 80 && black[1] < 80 && black[2] < 80);
    }
}
