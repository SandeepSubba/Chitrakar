//! CMYK TIFF export for print handoff: the composite is separated into ink
//! values through the document's press profile and written as a 4-channel
//! CMYK TIFF with that same profile embedded, so a printer or RIP
//! reproduces exactly what soft proofing showed.
//!
//! Without a press profile there is nothing authoritative to separate
//! into, so export refuses rather than guessing with a device formula.

use chitrakar_color::LinearRgba;
use std::io::Cursor;
use tiff::encoder::{colortype, TiffEncoder};
use tiff::tags::Tag;

/// ICC profile tag (34675, "InterColorProfile") — TIFF's standard slot for
/// an embedded profile.
const TAG_ICC_PROFILE: u16 = 34675;

#[derive(Debug, thiserror::Error)]
pub enum TiffError {
    #[error("CMYK TIFF export needs a CMYK press profile loaded on the document")]
    NoProfile,
    #[error("tiff encoding failed: {0}")]
    Encode(#[from] tiff::TiffError),
    #[error("color conversion failed: {0}")]
    Color(String),
}

/// Separate a linear-light composite into 8-bit CMYK through `icc`, and
/// write a TIFF with the profile embedded.
pub fn export_cmyk_tiff(
    pixels: &[LinearRgba],
    width: u32,
    height: u32,
    icc: &[u8],
    dpi: f32,
) -> Result<Vec<u8>, TiffError> {
    let sep = chitrakar_color::cms::RgbToCmyk::new(icc).map_err(TiffError::Color)?;

    // Composite over white paper: TIFF CMYK has no alpha, and unprinted
    // areas are paper. Laid on it as the JPEG lays it (`encode_jpeg`):
    // the colour as it is shown, mixed with white by how much of it there
    // is. Mixed in linear light, a soft shadow at 30% printed forty
    // levels paler than the JPEG and the PSD of the same page.
    //
    // A stretch at a time: the whole page's colours and inks held as floats
    // beside the page took three times the memory it does, and a page of
    // ninety megapixels stopped the engine.
    const STRETCH: usize = 1 << 18;
    let mut cmyk = Vec::with_capacity(pixels.len() * 4);
    let mut srgb = Vec::with_capacity(STRETCH.min(pixels.len()) * 3);
    for stretch in pixels.chunks(STRETCH) {
        srgb.clear();
        for px in stretch {
            let a = px.a.clamp(0.0, 1.0);
            let over_white = |v: f32| {
                let shown = if a > 0.0 {
                    chitrakar_color::linear_to_srgb((v / a).clamp(0.0, 1.0))
                } else {
                    0.0
                };
                (shown * a + (1.0 - a)).clamp(0.0, 1.0)
            };
            srgb.push(over_white(px.r));
            srgb.push(over_white(px.g));
            srgb.push(over_white(px.b));
        }
        cmyk.extend(sep.separate(&srgb).map_err(TiffError::Color)?);
    }

    let mut out = Cursor::new(Vec::new());
    {
        let mut encoder = TiffEncoder::new(&mut out)?;
        // Packed without loss, as the RGB one is: an A4 page at 300 dots an
        // inch came to 35 MB of mostly paper.
        let mut image = encoder.new_image_with_compression::<colortype::CMYK8, _>(
            width,
            height,
            tiff::encoder::compression::Lzw,
        )?;
        image
            .encoder()
            .write_tag(Tag::Unknown(TAG_ICC_PROFILE), icc)?;
        // The page's resolution, so a layout program places the file at
        // the size the PDF of the same page is: without it, a reader
        // takes one pixel an inch, or its own guess.
        let per_inch = (dpi.clamp(1.0, 9600.0) * 100.0).round() as u32;
        image.resolution(
            tiff::tags::ResolutionUnit::Inch,
            tiff::encoder::Rational {
                n: per_inch,
                d: 100,
            },
        );
        image.write_data(&cmyk)?;
    }
    Ok(out.into_inner())
}

/// An RGB TIFF of 8-bit sRGB pixels with their transparency (straight,
/// as ExtraSamples 2 says), LZW-compressed, at the page's resolution:
/// what a TIFF is when no press profile is loaded to separate through.
pub fn export_rgb_tiff(
    width: u32,
    height: u32,
    rgba8: &[u8],
    dpi: f32,
) -> Result<Vec<u8>, TiffError> {
    let mut out = Cursor::new(Vec::new());
    {
        let mut encoder = TiffEncoder::new(&mut out)?;
        let mut image = encoder.new_image_with_compression::<colortype::RGBA8, _>(
            width,
            height,
            tiff::encoder::compression::Lzw,
        )?;
        image.encoder().write_tag(Tag::ExtraSamples, 2u16)?;
        let per_inch = (dpi.clamp(1.0, 9600.0) * 100.0).round() as u32;
        image.resolution(
            tiff::tags::ResolutionUnit::Inch,
            tiff::encoder::Rational {
                n: per_inch,
                d: 100,
            },
        );
        image.write_data(rgba8)?;
    }
    Ok(out.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn profile() -> Option<Vec<u8>> {
        std::env::var("CHITRAKAR_TEST_CMYK_ICC")
            .ok()
            .and_then(|p| std::fs::read(p).ok())
    }

    #[test]
    fn exports_a_cmyk_tiff_with_the_profile_embedded() {
        let Some(icc) = profile() else {
            eprintln!("skipped: set CHITRAKAR_TEST_CMYK_ICC to run");
            return;
        };
        // 2×1: opaque red, then fully transparent (paper).
        let pixels = vec![
            LinearRgba {
                r: 1.0,
                g: 0.0,
                b: 0.0,
                a: 1.0,
            },
            LinearRgba::TRANSPARENT,
        ];
        let bytes = export_cmyk_tiff(&pixels, 2, 1, &icc, 300.0).unwrap();

        assert!(
            bytes.starts_with(b"II") || bytes.starts_with(b"MM"),
            "TIFF byte-order marker"
        );
        // The embedded profile is present verbatim.
        assert!(
            bytes
                .windows(icc.len().min(512))
                .any(|w| w == &icc[..icc.len().min(512)]),
            "ICC profile embedded"
        );

        // Read it back: 4 samples per pixel, CMYK photometric, and red
        // separates to mostly magenta+yellow while paper is near-zero ink.
        let mut dec = tiff::decoder::Decoder::new(Cursor::new(&bytes)).unwrap();
        let (w, h) = dec.dimensions().unwrap();
        assert_eq!((w, h), (2, 1));
        // At the page's resolution, in inches, so it places at the size
        // the PDF of the same page does.
        let tiff::decoder::ifd::Value::Rational(n, d) = dec.get_tag(Tag::XResolution).unwrap()
        else {
            panic!("a resolution is a ratio");
        };
        let x = n as f64 / d as f64;
        let unit = dec.get_tag_u32(Tag::ResolutionUnit).unwrap();
        assert!((x - 300.0).abs() < 1e-6 && unit == 2, "{x} per unit {unit}");
        let tiff::decoder::DecodingResult::U8(data) = dec.read_image().unwrap() else {
            panic!("expected 8-bit samples");
        };
        assert_eq!(data.len(), 8, "two CMYK pixels");
        let (red, paper) = (&data[0..4], &data[4..8]);
        assert!(
            red[1] > 100 && red[2] > 100 && red[0] < 90,
            "red is magenta+yellow ink, got {red:?}"
        );
        assert!(
            paper.iter().all(|ink| *ink < 40),
            "transparent area is near-bare paper, got {paper:?}"
        );
    }

    /// A see-through colour on bare paper separates as the JPEG lays it
    /// on white: a black at 30% prints as the grey it is shown as (179),
    /// not one mixed in linear light (217).
    #[test]
    fn a_see_through_colour_prints_as_shown_over_paper() {
        let Some(icc) = profile() else {
            eprintln!("skipped: set CHITRAKAR_TEST_CMYK_ICC to run");
            return;
        };
        let faint = LinearRgba {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 0.3,
        };
        let grey = chitrakar_color::srgb_to_linear(0.7);
        let shown = LinearRgba {
            r: grey,
            g: grey,
            b: grey,
            a: 1.0,
        };
        let inks = |px: LinearRgba| {
            let bytes = export_cmyk_tiff(&[px], 1, 1, &icc, 72.0).unwrap();
            let mut dec = tiff::decoder::Decoder::new(Cursor::new(&bytes)).unwrap();
            let tiff::decoder::DecodingResult::U8(data) = dec.read_image().unwrap() else {
                panic!("expected 8-bit samples");
            };
            data
        };
        let (a, b) = (inks(faint), inks(shown));
        assert!(
            a.iter().zip(&b).all(|(x, y)| x.abs_diff(*y) <= 2),
            "{a:?} against {b:?}"
        );
    }

    #[test]
    fn non_cmyk_profile_is_refused() {
        let icc = chitrakar_color::cms::display_p3_profile_bytes();
        let err = export_cmyk_tiff(&[LinearRgba::TRANSPARENT], 1, 1, &icc, 72.0);
        assert!(matches!(err, Err(TiffError::Color(_))));
    }

    #[test]
    fn an_rgb_tiff_comes_back_as_it_went() {
        let px = [255u8, 0, 0, 255, 0, 0, 255, 128];
        let bytes = export_rgb_tiff(2, 1, &px, 300.0).unwrap();
        let back = crate::decode(&bytes).unwrap();
        assert_eq!((back.width, back.height), (2, 1));
        assert_eq!(&back.rgba8[..4], &[255, 0, 0, 255]);
        assert_eq!(back.rgba8[7], 128, "and its transparency");
    }
}
