//! Import/export codecs.
//!
//! Import produces immutable source pixels (the bytes a `RasterRef` points
//! at) plus working-space float pixels for rendering. Profiles are honored at
//! this edge once the ICC engine lands (Phase 3); until then everything is
//! treated as sRGB, which matches the naive pipeline in `chitrakar-color`.

pub mod container;
pub mod cube;
pub mod develop;
pub mod exif;
pub mod fringe;
pub mod inks;
pub mod lensfun;
pub mod opcodes;
pub mod pdf;
mod presence;
pub mod psd;
pub mod psd_export;
mod psd_looks;
pub mod raw;
pub mod resolution;
mod strokes;
mod subset;
pub mod svg;
mod svg_css;
pub mod svg_import;
mod svg_labels;
mod svg_vars;
mod svg_words;
pub mod tiff_export;
pub mod tiff_import;
pub mod varied;

pub use container::{
    draft_part, draft_parts, keep_part, load_chitra, load_chitra_with_fonts, load_chitra_within,
    part_unmade, restore_part, restore_part_within, save_chitra, save_chitra_keeping,
    save_chitra_skeleton, save_chitra_with_fonts, ContainerError, FontFile, Opened,
    WrittenPictures,
};
pub use pdf::{
    export_pdf, export_pdf_document, export_pdf_document_marked, export_pdf_frames,
    export_pdf_frames_marked, PdfError, PrintMarks,
};
pub use resolution::picture_dpi;
pub use svg::export_svg;
pub use svg_import::{import_svg, import_svg_with_words, ImportedSvg};
pub use tiff_export::{export_cmyk_tiff, export_rgb_tiff, TiffError};

/// How many threads the engine's parallel work runs on: the machine's
/// cores natively, the worker pool in the threaded WebAssembly build,
/// one in the plain one.
pub fn threads() -> usize {
    rayon::current_num_threads()
}

use chitrakar_color::LinearRgba;

#[derive(Debug, thiserror::Error)]
pub enum CodecError {
    #[error("failed to decode image: {0}")]
    Decode(#[from] image::ImageError),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("unsupported export format: {0}")]
    UnsupportedFormat(String),
    #[error("failed to encode image: {0}")]
    Encode(String),
    /// A format the engine reads itself (TIFF, a camera's raw file, PSD,
    /// PDF) saying what in it could not be read.
    #[error("{0}")]
    Format(String),
}

/// Decoded source image: original dimensions and 8-bit sRGB RGBA bytes.
pub struct SourceImage {
    pub width: u32,
    pub height: u32,
    pub rgba8: Vec<u8>,
    /// The inks it is made of, where the file is in ink and says for which
    /// press (`inks`).
    pub inks: Option<inks::Inks>,
}

impl SourceImage {
    /// Convert to working-space pixels (linear float, premultiplied).
    pub fn to_working(&self) -> Vec<LinearRgba> {
        self.rgba8
            .as_chunks::<4>()
            .0
            .iter()
            .map(|p| LinearRgba::from_srgb8(p[0], p[1], p[2], p[3]))
            .collect()
    }
}

/// The most pixels a picture may have, which is asked of a file's own
/// word for its size before a byte of it is set aside. A few hundred
/// bytes of JPEG can say they are 65500 pixels square, and a small 1-bit
/// PNG really is 30000 square; set aside as four bytes a pixel, either
/// was more memory than a page has, and the engine stopped for good —
/// the editor's page went blank and the work was lost with it. A hundred
/// and fifty-five megapixels is more than any camera makes (the largest
/// are a hundred and fifty-one, which a hundred and fifty turned away) and
/// what the editor has been seen to hold.
pub const MAX_PICTURE_PIXELS: u64 = 155_000_000;

/// Refused, in words, when a picture says it is larger than can be held.
pub fn fits(width: u32, height: u32) -> Result<(), CodecError> {
    let pixels = width as u64 * height as u64;
    if pixels > MAX_PICTURE_PIXELS {
        return Err(CodecError::Format(format!(
            "the picture is {width} × {height} — {} megapixels, more than the {} the editor can hold",
            pixels.div_ceil(1_000_000),
            MAX_PICTURE_PIXELS / 1_000_000
        )));
    }
    Ok(())
}

/// The most a PNG's colour profile may unpack to: real ones are a few
/// kilobytes, the largest tables a few megabytes.
const PNG_PROFILE_MOST: u64 = 8 << 20;

/// A PNG mended where its reader would go wrong; `None` for any file
/// that needs nothing. A colour profile that unpacks past any real one's
/// size is left out: the reader unpacked one of a 1 MB file to half a
/// gigabyte, and the engine's memory, which never gives back what it has
/// taken, stayed a gigabyte for the life of the tab. A palette's
/// transparency listing more entries than the palette has is cut to the
/// palette, as libpng and browsers cut it: the reader passed over the
/// whole of it, and every pixel came in opaque.
fn png_mended(bytes: &[u8]) -> Option<Vec<u8>> {
    use std::io::Read;
    if !bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return None;
    }
    let mut out = bytes[..8].to_vec();
    let mut changed = false;
    let mut palette_type = false;
    let mut palette_len: Option<usize> = None;
    let mut at = 8usize;
    while at + 12 <= bytes.len() {
        let len = u32::from_be_bytes(bytes[at..at + 4].try_into().ok()?) as usize;
        let kind = &bytes[at + 4..at + 8];
        let end = at.checked_add(12)?.checked_add(len)?;
        if end > bytes.len() {
            return None;
        }
        let data = &bytes[at + 8..at + 8 + len];
        match kind {
            b"IHDR" if len >= 10 => palette_type = data[9] == 3,
            b"PLTE" => palette_len = Some(len / 3),
            b"iCCP" => {
                // A name, a nought, the method, then the deflated profile.
                let packed = data
                    .iter()
                    .position(|&b| b == 0)
                    .and_then(|name| data.get(name + 2..))
                    .unwrap_or(&[]);
                let unpacked = std::io::copy(
                    &mut flate2::read::ZlibDecoder::new(packed).take(PNG_PROFILE_MOST + 1),
                    &mut std::io::sink(),
                )
                .unwrap_or(0);
                if unpacked > PNG_PROFILE_MOST {
                    changed = true;
                    at = end;
                    continue;
                }
            }
            b"tRNS" if palette_type => {
                if let Some(n) = palette_len.filter(|n| len > *n) {
                    let mut crc = flate2::Crc::new();
                    crc.update(b"tRNS");
                    crc.update(&data[..n]);
                    out.extend_from_slice(&(n as u32).to_be_bytes());
                    out.extend_from_slice(b"tRNS");
                    out.extend_from_slice(&data[..n]);
                    out.extend_from_slice(&crc.sum().to_be_bytes());
                    changed = true;
                    at = end;
                    continue;
                }
            }
            b"IDAT" if !changed => return None,
            _ => {}
        }
        out.extend_from_slice(&bytes[at..end]);
        at = end;
    }
    out.extend_from_slice(&bytes[at..]);
    changed.then_some(out)
}

/// A chunk of a PNG: its kind and what it holds.
type PngChunk<'a> = (&'a [u8], &'a [u8]);

/// The chunks of a PNG, each its kind and what it holds, as far as they
/// are whole; and whether that is the end of the file.
fn png_chunks(bytes: &[u8]) -> (Vec<PngChunk<'_>>, bool) {
    let mut out = Vec::new();
    let mut at = 8usize;
    if !bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return (out, false);
    }
    while let Some(head) = bytes.get(at..at + 8) {
        let len = u32::from_be_bytes([head[0], head[1], head[2], head[3]]) as usize;
        let Some(data) = bytes.get(at + 8..(at + 8).saturating_add(len)) else {
            break;
        };
        if bytes.len() < at + 12 + len {
            break;
        }
        out.push((&head[4..8], data));
        at += 12 + len;
    }
    (out, at == bytes.len())
}

/// A PNG that wants only its closing chunk, given one: cut off after its
/// last pixels it was refused, where browsers show the whole of it.
fn png_closed(bytes: &[u8]) -> Option<Vec<u8>> {
    let (chunks, whole) = png_chunks(bytes);
    let pixels = chunks.iter().any(|(kind, _)| *kind == b"IDAT");
    if !(whole && pixels && chunks.last().is_some_and(|(kind, _)| *kind != b"IEND")) {
        return None;
    }
    let mut out = bytes.to_vec();
    out.extend_from_slice(b"\0\0\0\0IEND\xaeB`\x82");
    Some(out)
}

/// The power a PNG says its values were made by, where it says nothing
/// surer of its colour (a profile, or that it is sRGB) and it is not what
/// sRGB is near enough. Passed over, a picture saved in linear light came
/// in far too dark.
fn png_gamma(bytes: &[u8]) -> Option<f32> {
    let (chunks, _) = png_chunks(bytes);
    let mut gamma = None;
    for (kind, data) in chunks {
        match kind {
            b"iCCP" | b"sRGB" | b"cICP" => return None,
            b"gAMA" if data.len() == 4 => {
                gamma = Some(u32::from_be_bytes([data[0], data[1], data[2], data[3]]));
            }
            b"IDAT" => break,
            _ => {}
        }
    }
    let gamma = gamma? as f32 / 100_000.0;
    ((0.1..=5.0).contains(&gamma) && (gamma - 0.45455).abs() > 0.02).then_some(gamma)
}

/// Decode PNG or JPEG bytes (format sniffed from content). An embedded ICC
/// profile is honored: pixels are normalized to sRGB at this edge, so the
/// engine holds exactly one internal encoding.
/// Whether `bytes` say in their header that they are a picture of
/// `width` by `height` (either way round, for one an EXIF turns), read
/// without decoding a pixel: a document's picture is decoded only once
/// it is the size the manifest gives it. A PNG of half a megabyte saying
/// twelve thousand pixels square was decoded to half a gigabyte and then
/// found to be the wrong size.
pub fn says_size(bytes: &[u8], width: u32, height: u32) -> bool {
    picture_size(bytes).is_some_and(|(w, h)| (w, h) == (width, height) || (h, w) == (width, height))
}

/// The size a picture's header says it is, read without decoding a pixel.
pub fn picture_size(bytes: &[u8]) -> Option<(u32, u32)> {
    // Mended first, as `decode` mends it: reading the header reads the
    // chunks before the pixels, a colour profile among them.
    let mended = png_mended(bytes);
    let bytes = mended.as_deref().unwrap_or(bytes);
    image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .ok()
        .and_then(|r| r.into_dimensions().ok())
}

pub fn decode(bytes: &[u8]) -> Result<SourceImage, CodecError> {
    if tiff_import::is_tiff(bytes) {
        return tiff_import::decode_tiff(bytes);
    }
    let unbombed;
    let bytes = match png_mended(bytes) {
        Some(b) => {
            unbombed = b;
            &unbombed[..]
        }
        None => bytes,
    };
    let closed;
    let bytes = match png_closed(bytes) {
        Some(b) => {
            closed = b;
            &closed[..]
        }
        None => bytes,
    };
    let reader = image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format()?;
    let mut decoder = reader.into_decoder()?;
    let (w, h) = image::ImageDecoder::dimensions(&decoder);
    fits(w, h)?;
    let icc = image::ImageDecoder::icc_profile(&mut decoder)
        .ok()
        .flatten();
    // A camera or a phone held on its side keeps its pixels as the sensor
    // read them and says in the EXIF which way is up; every viewer turns
    // the picture to match, so it comes in turned.
    // A JPEG's by its first EXIF segment, as every viewer reads it.
    // Only a JPEG with no EXIF segment is left to the decoder, which
    // reads the last: one whose first segment did not say was turned by
    // what a second said, where every viewer shows it as it lies.
    let orientation = match crate::exif::jpeg_said_orientation(bytes) {
        Some(said) => said.and_then(image::metadata::Orientation::from_exif),
        None => image::ImageDecoder::orientation(&mut decoder).ok(),
    }
    .unwrap_or(image::metadata::Orientation::NoTransforms);
    if let Some(read) = jpeg_in_scans(bytes)? {
        let rgba8 = in_scans_as_srgb(&read, icc.as_deref());
        let press = icc
            .filter(|icc| read.inks && chitrakar_color::cms::CmykCms::new(icc.as_slice()).is_ok());
        return Ok(upright(
            SourceImage {
                width: read.width,
                height: read.height,
                rgba8,
                inks: press.map(|icc| inks::Inks {
                    cmyk: read.pixels,
                    icc,
                }),
            },
            orientation,
        ));
    }
    let (width, height, mut rgba8) = match eight_bit(decoder)? {
        Ok(done) => done,
        Err(decoder) => {
            let img = image::DynamicImage::from_decoder(decoder)?.to_rgba8();
            let (width, height) = (img.width(), img.height());
            (width, height, img.into_raw())
        }
    };
    if let Some(gamma) = png_gamma(bytes).filter(|_| icc.is_none()) {
        let table: Vec<u8> = (0..=255u32)
            .map(|v| {
                let light = (v as f32 / 255.0).powf(1.0 / gamma);
                LinearRgba {
                    r: light,
                    g: light,
                    b: light,
                    a: 1.0,
                }
                .to_srgb8()[0]
            })
            .collect();
        for p in rgba8.chunks_exact_mut(4) {
            for v in &mut p[..3] {
                *v = table[*v as usize];
            }
        }
    }
    let mut own = None;
    if let Some(icc) = icc {
        // A CMYK JPEG with the press profile it was separated for is read
        // again for its inks and taken through that profile: the decoder
        // above has already made RGB of them the plain way, which a
        // profile for RGB cannot correct (a red ink came in as pure red,
        // not the red the press prints).
        if let Some((shown, cmyk)) = cmyk_jpeg(bytes, &icc) {
            rgba8 = shown;
            own = Some(inks::Inks { cmyk, icc });
        } else if !jpeg_holds_inks(bytes) {
            // Best effort: an unparseable or non-RGB profile leaves pixels as-is.
            chitrakar_color::cms::normalize_rgba8_to_srgb(&icc, &mut rgba8);
        }
        // (A CMYK JPEG whose profile is not for inks — an RGB one kept
        // through a conversion — is shown as its plain inks, as browsers
        // show it: taken through that profile, its colours were the inks
        // made RGB and then read as Adobe RGB, a hundred levels off.)
    } else if exif::says_adobe_rgb(bytes) && !jpeg_holds_inks(bytes) {
        chitrakar_color::cms::adobe_rgba8_to_srgb(&mut rgba8);
    }
    Ok(upright(
        SourceImage {
            width,
            height,
            rgba8,
            inks: own,
        },
        orientation,
    ))
}

/// A JPEG read a scan at a time: its size, and its pixels as RGB or, with
/// `inks`, as CMYK, no ink 0 and full ink 255.
struct InScans {
    width: u32,
    height: u32,
    pixels: Vec<u8>,
    inks: bool,
}

/// Whether a JPEG is a baseline one whose components do not all come in
/// its first scan (`jpegtran -scans`, some cameras' and phones' hardware).
fn comes_in_scans(bytes: &[u8]) -> bool {
    if !bytes.starts_with(&[0xff, 0xd8]) {
        return false;
    }
    let (mut at, mut components) = (2usize, 0u8);
    while let Some([0xff, marker]) = bytes.get(at..at + 2) {
        // Fill bytes, and markers that stand alone.
        if matches!(marker, 0xff) {
            at += 1;
            continue;
        }
        if matches!(marker, 0x01 | 0xd0..=0xd7) {
            at += 2;
            continue;
        }
        let Some([a, b]) = bytes.get(at + 2..at + 4) else {
            return false;
        };
        let long = usize::from(u16::from_be_bytes([*a, *b]));
        match marker {
            0xc0 | 0xc1 => components = bytes.get(at + 9).copied().unwrap_or(0),
            // Progressive and the rest are read as they are.
            0xc2 | 0xc3 | 0xc5..=0xc7 | 0xc9..=0xcb | 0xcd..=0xcf => return false,
            0xda => {
                let here = bytes.get(at + 4).copied().unwrap_or(0);
                return here > 0 && here < components;
            }
            0xd9 => return false,
            _ => {}
        }
        at += 2 + long.max(2);
    }
    false
}

/// What an Adobe marker says a JPEG's three colours are: `Some(true)` for
/// a brightness and two differences, `Some(false)` for red, green and
/// blue as they are.
fn adobe_says_ycc(bytes: &[u8]) -> Option<bool> {
    let mut at = 2usize;
    while let Some([0xff, marker]) = bytes.get(at..at + 2) {
        if matches!(marker, 0xff) {
            at += 1;
            continue;
        }
        if matches!(marker, 0x01 | 0xd0..=0xd7) {
            at += 2;
            continue;
        }
        let long = usize::from(u16::from_be_bytes([
            *bytes.get(at + 2)?,
            *bytes.get(at + 3)?,
        ]));
        match marker {
            0xee if bytes.get(at + 4..at + 9) == Some(b"Adobe") && long >= 14 => {
                return bytes.get(at + 15).map(|t| *t != 0);
            }
            0xda | 0xd9 => return None,
            _ => {}
        }
        at += 2 + long.max(2);
    }
    None
}

/// A baseline JPEG written a scan to a component, or `None` for any other:
/// the decoder all the others go
/// through walks each scan by the rows of the picture's own blocks, which
/// a scan of one component has twice as many of where the rest are
/// halved, and the picture came in as green stripes with nothing said.
fn jpeg_in_scans(bytes: &[u8]) -> Result<Option<InScans>, CodecError> {
    if !comes_in_scans(bytes) {
        return Ok(None);
    }
    // One that breaks off, or only lacks the marker that ends it, is read
    // as far as it goes, as any other JPEG is.
    let mut ended = bytes.to_vec();
    if !bytes.ends_with(&[0xff, 0xd9]) {
        ended.extend([0xff, 0xd9]);
    }
    let ycc = adobe_says_ycc(bytes);
    let read = || -> Option<InScans> {
        let mut decoder = jpeg_decoder::Decoder::new(&ended[..]);
        decoder.read_info().ok()?;
        let info = decoder.info()?;
        let (width, height) = (u32::from(info.width), u32::from(info.height));
        fits(width, height).ok()?;
        let inks = match info.pixel_format {
            jpeg_decoder::PixelFormat::RGB24 => false,
            jpeg_decoder::PixelFormat::CMYK32 => true,
            _ => return None,
        };
        // Asked for by the Adobe marker where there is one, as every reader
        // does: the decoder goes by the components' numbers first.
        if let (false, Some(ycc)) = (inks, ycc) {
            decoder.set_color_transform(if ycc {
                jpeg_decoder::ColorTransform::YCbCr
            } else {
                jpeg_decoder::ColorTransform::RGB
            });
        }
        let pixels = decoder.decode().ok()?;
        let each = if inks { 4 } else { 3 };
        (pixels.len() == width as usize * height as usize * each).then_some(InScans {
            width,
            height,
            pixels,
            inks,
        })
    };
    // Said, where it cannot be: handed on, it came in as green stripes.
    read()
        .map(Some)
        .ok_or_else(|| CodecError::Format("this JPEG is cut short or damaged".into()))
}

/// Its pixels as 8-bit sRGB RGBA, through the profile the file carries
/// where it is one for what the file holds.
fn in_scans_as_srgb(read: &InScans, icc: Option<&[u8]>) -> Vec<u8> {
    let mut out = Vec::with_capacity(read.width as usize * read.height as usize * 4);
    if !read.inks {
        for p in read.pixels.as_chunks::<3>().0 {
            out.extend_from_slice(&[p[0], p[1], p[2], 255]);
        }
        if let Some(icc) = icc {
            // Best effort, as for every other picture.
            chitrakar_color::cms::normalize_rgba8_to_srgb(icc, &mut out);
        }
        return out;
    }
    let cms = icc.and_then(|icc| chitrakar_color::cms::CmykCms::new(icc).ok());
    let srgb = |v: f32| (chitrakar_color::linear_to_srgb(v.clamp(0.0, 1.0)) * 255.0).round() as u8;
    for p in read.pixels.as_chunks::<4>().0 {
        let [c, m, y, k] = p.map(|v| f32::from(v) / 255.0);
        out.extend_from_slice(&match &cms {
            Some(cms) => {
                let w = cms.to_working(c, m, y, k, 1.0);
                [srgb(w.r), srgb(w.g), srgb(w.b), 255]
            }
            // The plain way, as browsers show inks with no profile.
            None => {
                let [r, g, b] =
                    [c, m, y].map(|ink| ((1.0 - ink) * (1.0 - k) * 255.0).round() as u8);
                [r, g, b, 255]
            }
        });
    }
    out
}

/// A CMYK JPEG's pixels through its own profile, as 8-bit sRGB RGBA in
/// the decoder's order — or `None` when it is not a CMYK JPEG, or the
/// profile is not a CMYK one. The inks come as Photoshop writes them,
/// inverted (the decoder reads every CMYK JPEG so), and go through the
/// profile as a TIFF's do (`tiff_import`).
/// Whether a JPEG holds its colour as inks (CMYK or YCCK).
fn jpeg_holds_inks(bytes: &[u8]) -> bool {
    use zune_core::{bytestream::ZCursor, colorspace::ColorSpace};
    if !bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        return false;
    }
    let mut d = zune_jpeg::JpegDecoder::new(ZCursor::new(bytes));
    d.decode_headers().is_ok()
        && matches!(
            d.input_colorspace(),
            Some(ColorSpace::CMYK | ColorSpace::YCCK)
        )
}

/// And the inks themselves beside, no ink 0 and full ink 255.
fn cmyk_jpeg(bytes: &[u8], icc: &[u8]) -> Option<(Vec<u8>, Vec<u8>)> {
    use zune_core::{bytestream::ZCursor, colorspace::ColorSpace, options::DecoderOptions};
    if !bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        return None;
    }
    let cms = chitrakar_color::cms::CmykCms::new(icc).ok()?;
    // Asked for in the space the file holds them in, untouched: plain
    // CMYK, or YCCK (Photoshop's usual, its C, M and Y carried as a
    // colour and brightness the way an RGB JPEG's are).
    let peek = {
        let mut d = zune_jpeg::JpegDecoder::new(ZCursor::new(bytes));
        d.decode_headers().ok()?;
        d.input_colorspace()?
    };
    if !matches!(peek, ColorSpace::CMYK | ColorSpace::YCCK) {
        return None;
    }
    let options = DecoderOptions::default().jpeg_set_out_colorspace(peek);
    let mut decoder = zune_jpeg::JpegDecoder::new_with_options(ZCursor::new(bytes), options);
    decoder.decode_headers().ok()?;
    let info = decoder.info()?;
    fits(info.width as u32, info.height as u32).ok()?;
    let raw = decoder.decode().ok()?;
    let pixels = info.width as usize * info.height as usize;
    if raw.len() != pixels * 4 {
        return None;
    }
    let srgb = |v: f32| (chitrakar_color::linear_to_srgb(v.clamp(0.0, 1.0)) * 255.0).round() as u8;
    let mut out = vec![0u8; pixels * 4];
    let mut inks = vec![0u8; pixels * 4];
    for (i, p) in raw.as_chunks::<4>().0.iter().enumerate() {
        // Each ink from 0 to 1. Stored inverted, as every reader takes
        // them (a YCCK's colour, once it is RGB again, is the inks the
        // right way round).
        let [c, m, y] = if peek == ColorSpace::YCCK {
            let (l, cb, cr) = (p[0] as f32, p[1] as f32 - 128.0, p[2] as f32 - 128.0);
            [
                l + 1.402 * cr,
                l - 0.344_136 * cb - 0.714_136 * cr,
                l + 1.772 * cb,
            ]
            .map(|v| (v / 255.0).clamp(0.0, 1.0))
        } else {
            [p[0], p[1], p[2]].map(|v| 1.0 - v as f32 / 255.0)
        };
        let k = 1.0 - p[3] as f32 / 255.0;
        let w = cms.to_working(c, m, y, k, 1.0);
        out[i * 4..i * 4 + 4].copy_from_slice(&[srgb(w.r), srgb(w.g), srgb(w.b), 255]);
        inks[i * 4..i * 4 + 4].copy_from_slice(&[c, m, y, k].map(|v| (v * 255.0).round() as u8));
    }
    Some((out, inks))
}

/// A decoded picture turned the way its file says it is seen.
pub(crate) fn upright(img: SourceImage, orientation: image::metadata::Orientation) -> SourceImage {
    use image::metadata::Orientation;
    if orientation == Orientation::NoTransforms
        || img.rgba8.len() != img.width as usize * img.height as usize * 4
    {
        return img;
    }
    let turn = |bytes: Vec<u8>| {
        let buffer = image::RgbaImage::from_raw(img.width, img.height, bytes)?;
        let mut turned = image::DynamicImage::ImageRgba8(buffer);
        turned.apply_orientation(orientation);
        Some(turned.into_rgba8())
    };
    // (Four bytes a pixel like the colours, and turned like them.)
    let inks = img.inks.and_then(|i| {
        Some(inks::Inks {
            cmyk: turn(i.cmyk)?.into_raw(),
            icc: i.icc,
        })
    });
    let Some(turned) = turn(img.rgba8) else {
        unreachable!("the length was checked above");
    };
    SourceImage {
        width: turned.width(),
        height: turned.height(),
        rgba8: turned.into_raw(),
        inks,
    }
}

/// Whether a JPEG's file stops before its picture does, as one half copied
/// from a card: its end is marked, and what stands for a missing end is
/// decoded as plain grey. (Looked for in the last half: the small picture a
/// camera keeps in front has an end of its own, and some write more after.)
pub fn cut_short(bytes: &[u8]) -> bool {
    bytes.starts_with(&[0xff, 0xd8, 0xff])
        && bytes.len() > 1000
        && !bytes[bytes.len() / 2..]
            .windows(2)
            .any(|w| w == [0xff, 0xd9])
}

/// Whether a layer's name is a picture's file's.
pub fn is_picture_name(name: &str) -> bool {
    let Some((stem, ext)) = name.rsplit_once('.') else {
        return name == "Pasted image";
    };
    !stem.is_empty()
        && (raw::is_raw_name(name)
            || matches!(
                ext.to_ascii_lowercase().as_str(),
                "jpg"
                    | "jpeg"
                    | "jfif"
                    | "png"
                    | "webp"
                    | "gif"
                    | "bmp"
                    | "tif"
                    | "tiff"
                    | "heic"
                    | "avif"
            ))
}

/// Decode a picture whose file name is known. A camera's raw file is told
/// by its name — many are TIFFs inside, and read as one they give the
/// small preview at their front — and anything else by its bytes; a TIFF
/// that will not read as a picture is asked once more as a raw file, for
/// a DNG that has lost its extension.
///
/// No raw format starts as a JPEG or a PNG does, so one named as a raw
/// file that does is the picture it looks like: a phone's ".dng" that is
/// its JPEG, or a Raspberry Pi's ".raw", which is a JPEG with the sensor's
/// values after it.
pub fn decode_named(bytes: &[u8], name: &str) -> Result<SourceImage, CodecError> {
    let jpeg_or_png = bytes.starts_with(&[0xff, 0xd8, 0xff]) || bytes.starts_with(b"\x89PNG");
    if raw::is_raw_name(name) && !jpeg_or_png {
        return raw::decode_raw(bytes);
    }
    match decode(bytes) {
        Err(e) if tiff_import::is_tiff(bytes) => raw::decode_raw(bytes).map_err(|_| e),
        other => other,
    }
}

/// An 8-bit picture — what a photograph almost always is — read straight
/// into the four-channel buffer it is kept in and widened there, back to
/// front so nothing is overwritten before it is read. Decoded and then
/// converted, a 12-megapixel photograph was a 36 MB RGB picture and a
/// 48 MB RGBA one alive at once; this is the 48 alone. Anything else (16
/// bits, floats) is handed back for the general road.
#[allow(clippy::type_complexity)]
fn eight_bit<D: image::ImageDecoder>(
    decoder: D,
) -> Result<Result<(u32, u32, Vec<u8>), D>, CodecError> {
    use image::ColorType;
    let channels = match decoder.color_type() {
        ColorType::L8 => 1,
        ColorType::La8 => 2,
        ColorType::Rgb8 => 3,
        ColorType::Rgba8 => 4,
        _ => return Ok(Err(decoder)),
    };
    let (width, height) = decoder.dimensions();
    let pixels = width as usize * height as usize;
    let read = decoder.total_bytes() as usize;
    if read != pixels * channels {
        return Ok(Err(decoder));
    }
    // Asked for, not demanded: memory a page cannot give is a refusal in
    // words, where a plain allocation that fails stops the engine.
    let mut out = Vec::new();
    out.try_reserve_exact(pixels * 4).map_err(|_| {
        CodecError::Format(format!(
            "there is not enough memory left for a picture of {width} × {height}; remove a layer or place a smaller one"
        ))
    })?;
    out.resize(pixels * 4, 0);
    decoder.read_image(&mut out[..read])?;
    // Widened from the last pixel back, each one written at or past where
    // it was read from, so a pixel is only ever overwritten once read.
    for i in (0..pixels).rev() {
        let s = i * channels;
        let px = match channels {
            1 => [out[s], out[s], out[s], 255],
            2 => [out[s], out[s], out[s], out[s + 1]],
            3 => [out[s], out[s + 1], out[s + 2], 255],
            _ => [out[s], out[s + 1], out[s + 2], out[s + 3]],
        };
        out[i * 4..i * 4 + 4].copy_from_slice(&px);
    }
    Ok(Ok((width, height, out)))
}

/// Encode 8-bit sRGB RGBA pixels as PNG.
pub fn encode_png(width: u32, height: u32, rgba8: &[u8]) -> Result<Vec<u8>, CodecError> {
    use std::io::Write;
    if rgba8.len() as u64 != width as u64 * height as u64 * 4 {
        return Err(CodecError::Encode(format!(
            "a picture said to be {width} × {height} with other pixels than that"
        )));
    }
    let failed = |e: std::io::Error| match e.kind() {
        std::io::ErrorKind::OutOfMemory => CodecError::Format(NO_ROOM_FOR_PNG.into()),
        _ => CodecError::Encode(e.to_string()),
    };
    let refused = |e: png::EncodingError| failed(e.into());
    // Written a piece at a time into what is asked for a piece at a time:
    // made whole and then copied, each time it doubled and once more at the
    // end, the PNG of a photograph took four times its room, and on a page of
    // two dozen the last of it stopped the engine.
    let mut out = Asked(Vec::new());
    let mut encoder = png::Encoder::new(&mut out, width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_compression(png::Compression::Fast);
    encoder.set_filter(png::Filter::Adaptive);
    let mut writer = encoder.write_header().map_err(refused)?;
    let mut rows = writer.stream_writer_with_size(1 << 20).map_err(refused)?;
    rows.write_all(rgba8).map_err(failed)?;
    rows.finish().map_err(refused)?;
    writer.finish().map_err(refused)?;
    let mut out = out.0;
    out.shrink_to_fit();
    Ok(out)
}

/// What is said where there is no memory for a picture's PNG.
pub(crate) const NO_ROOM_FOR_PNG: &str = "there is not enough memory left to write the picture";

/// Bytes written to memory that is asked for, and refused rather than fatal
/// where there is none.
struct Asked(Vec<u8>);

impl std::io::Write for Asked {
    fn write(&mut self, more: &[u8]) -> std::io::Result<usize> {
        if self.0.capacity() - self.0.len() < more.len() {
            // By a quarter past the first few megabytes, not twice over.
            let grow = match self.0.len() {
                n if n < 8 << 20 => n,
                n => n / 4,
            };
            self.0
                .try_reserve_exact(more.len().max(grow))
                .or_else(|_| self.0.try_reserve_exact(more.len()))
                .map_err(|_| std::io::ErrorKind::OutOfMemory)?;
        }
        self.0.extend_from_slice(more);
        Ok(more.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// A picture's PNG read and taken down to half its size, to be drawn where
/// there is no room to hold it whole.
pub fn small_of(png: &[u8]) -> Option<chitrakar_doc::Resource> {
    let img = decode(png).ok()?;
    Some(chitrakar_render::pyramid::half(&chitrakar_doc::Resource {
        width: img.width,
        height: img.height,
        rgba8: std::sync::Arc::new(img.rgba8),
        capture: None,
        inks: None,
    }))
}

/// A PNG or a JPEG that says how many of its pixels make an inch, so a
/// page made at 300 dpi opens elsewhere at its size rather than at 72
/// and four times too large: a PNG's `pHYs` chunk, put after its header,
/// and a JPEG's JFIF density. Anything else, or a resolution that is no
/// number, comes back as it was.
pub fn with_density(bytes: Vec<u8>, dpi: f32) -> Vec<u8> {
    if !(dpi.is_finite() && dpi > 0.0) {
        return bytes;
    }
    const PNG: &[u8] = b"\x89PNG\r\n\x1a\n";
    if bytes.starts_with(PNG) && bytes.len() >= 33 && &bytes[12..16] == b"IHDR" {
        let per_metre = (dpi / 0.0254).round().clamp(1.0, u32::MAX as f32) as u32;
        let mut body = Vec::with_capacity(13);
        body.extend_from_slice(b"pHYs");
        body.extend_from_slice(&per_metre.to_be_bytes());
        body.extend_from_slice(&per_metre.to_be_bytes());
        body.push(1); // the metre
        let mut chunk = Vec::with_capacity(21);
        chunk.extend_from_slice(&9u32.to_be_bytes());
        chunk.extend_from_slice(&body);
        chunk.extend_from_slice(&crc32(&body).to_be_bytes());
        let mut out = bytes;
        // One the file says already is said again, not said twice.
        let mut at = 8;
        while at + 12 <= out.len() {
            let len = u32::from_be_bytes([out[at], out[at + 1], out[at + 2], out[at + 3]]) as usize;
            let kind = &out[at + 4..at + 8];
            if kind == b"IDAT" || kind == b"IEND" {
                break;
            }
            if kind == b"pHYs" && len == 9 && at + 21 <= out.len() {
                out[at..at + 21].copy_from_slice(&chunk);
                return out;
            }
            at += 12 + len;
        }
        // After the header, which is 8 + 4 + 4 + 13 + 4 bytes in.
        out.splice(33..33, chunk);
        return out;
    }
    // A JPEG whose first segment is JFIF's: its units and densities.
    if bytes.len() >= 20 && bytes[0..4] == [0xFF, 0xD8, 0xFF, 0xE0] && &bytes[6..11] == b"JFIF\0" {
        let d = dpi.round().clamp(1.0, u16::MAX as f32) as u16;
        let mut out = bytes;
        out[13] = 1; // dots an inch
        out[14..16].copy_from_slice(&d.to_be_bytes());
        out[16..18].copy_from_slice(&d.to_be_bytes());
        return out;
    }
    bytes
}

/// The CRC a PNG chunk ends in, over its type and data.
fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in bytes {
        crc ^= b as u32;
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

/// Encode 8-bit sRGB RGBA pixels as lossless WebP.
///
/// The same pixels a PNG holds, transparency and all, usually in less:
/// what a page wants for a picture on the web that has to stay exact. A
/// lossy WebP is not offered — the encoder has only the lossless half,
/// and a JPEG is already the lossy picture.
///
/// Only the encoder is in the engine. Reading a WebP is the browser's
/// work (the app hands the engine a PNG of it): the decoder is six
/// times the encoder's weight in the WebAssembly, for something every
/// webview already does.
pub fn encode_webp(width: u32, height: u32, rgba8: &[u8]) -> Result<Vec<u8>, CodecError> {
    let mut out = Vec::new();
    image_webp::WebPEncoder::new(&mut out)
        .encode(rgba8, width, height, image_webp::ColorType::Rgba8)
        .map_err(|e| CodecError::Encode(e.to_string()))?;
    Ok(out)
}

/// The two pictures that keep transparency, for the exports that can go
/// either way: everything about a region, a slice or a scale is the same
/// up to the last step, and this is the last step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Raster {
    Png,
    Webp,
}

impl Raster {
    /// Encode 8-bit sRGB RGBA pixels as this kind of file.
    pub fn encode(self, width: u32, height: u32, rgba8: &[u8]) -> Result<Vec<u8>, CodecError> {
        match self {
            Raster::Png => encode_png(width, height, rgba8),
            Raster::Webp => encode_webp(width, height, rgba8),
        }
    }
}

/// Encode as JPEG, laid on white first.
///
/// JPEG has no alpha channel, so transparency has to become something:
/// white, the same choice the print exports make for unprinted paper —
/// and laid on it the way the editor's page shows it, which is the way
/// a PNG of the same page shows on anything white: the colour as it is
/// shown, mixed with white by how much of it there is. Mixed in linear
/// light instead, half a red was a pink half again as pale as the one
/// on the screen.
pub fn encode_jpeg(
    width: u32,
    height: u32,
    pixels: &[LinearRgba],
    quality: u8,
) -> Result<Vec<u8>, CodecError> {
    let mut rgb = Vec::with_capacity(pixels.len() * 3);
    // (By the table where there is nothing to mix, which is every pixel of
    // most photographs: worked out for each, the curve took twice as long as
    // the JPEG itself.)
    let shown = chitrakar_color::Srgb8::new();
    for px in pixels {
        let a = px.a.clamp(0.0, 1.0);
        if a >= 1.0 {
            rgb.extend([px.r, px.g, px.b].map(|v| shown.channel(v)));
            continue;
        }
        let over_white = |v: f32| {
            let shown = if a > 0.0 {
                chitrakar_color::linear_to_srgb((v / a).clamp(0.0, 1.0))
            } else {
                0.0
            };
            ((shown * a + (1.0 - a)) * 255.0).round().clamp(0.0, 255.0) as u8
        };
        rgb.push(over_white(px.r));
        rgb.push(over_white(px.g));
        rgb.push(over_white(px.b));
    }
    let mut out = std::io::Cursor::new(Vec::new());
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, quality.clamp(1, 100)).encode(
        &rgb,
        width,
        height,
        image::ExtendedColorType::Rgb8,
    )?;
    Ok(out.into_inner())
}

/// A random page made opaque (`opaque_page`) with its blends put
/// back, but for four kinds left out, each for a reason. The four
/// modes that move a colour as a whole — hue, saturation, colour,
/// luminosity — where resvg's arithmetic is not the W3C's: worked by
/// hand from the spec's SetLum and ClipColor, a blue brush at
/// Luminosity over a gold page is [84, 60, 0], the engine's answer,
/// and resvg draws [115, 60, 0]. Frames and copies holding what works
/// on the page under them — a clone, an adjustment — whose blend the
/// engine brings down only on what they paint (`render_child`), which
/// SVG has no way to say. And layers inside a frame: the engine draws
/// a plain frame where it stands, so a blend inside it reaches the
/// page; SVG says that now by putting the frame's cut on each layer
/// (`svg::passes_through`) and PDF by cutting rather than grouping, so
/// this one is a switch too, kept for frames a reader still isolates.
/// The four modes are a switch since what resvg gets wrong is its own.
#[cfg(test)]
pub(crate) fn blended_page(
    seed: u64,
    all_but_four: bool,
    not_in_frames: bool,
) -> chitrakar_doc::Document {
    let mut doc = chitrakar_doc::fixture::opaque_page(seed);
    let page = chitrakar_doc::fixture::page(seed);
    for (id, n) in page.nodes() {
        let in_place = n.kind.holds_children()
            && chitrakar_render::works_on_what_is_under(&doc, *id).unwrap_or(false);
        let separable = !matches!(
            n.blend,
            chitrakar_doc::BlendMode::Hue
                | chitrakar_doc::BlendMode::Saturation
                | chitrakar_doc::BlendMode::Color
                | chitrakar_doc::BlendMode::Luminosity
        );
        let in_frame = {
            let mut up = page.parent_of(*id);
            let mut found = false;
            while let Some(p) = up {
                found |= matches!(
                    page.node(p).map(|m| &m.kind),
                    Ok(chitrakar_doc::NodeKind::Artboard { .. })
                );
                up = page.parent_of(p);
            }
            found
        };
        if n.blend != chitrakar_doc::BlendMode::Normal
            && (separable || !all_but_four)
            && !in_place
            && (!in_frame || !not_in_frames)
            && doc.node(*id).is_ok_and(|m| m.visible)
        {
            doc.apply(chitrakar_doc::Command::SetBlendMode {
                id: *id,
                blend: n.blend,
            })
            .unwrap();
        }
    }
    doc
}

#[cfg(test)]
mod tests {
    /// A PNG of chunks written here: the signature, each chunk with its
    /// length and check.
    fn png_of(chunks: &[(&[u8; 4], Vec<u8>)]) -> Vec<u8> {
        let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
        for (kind, data) in chunks {
            let mut crc = flate2::Crc::new();
            crc.update(&kind[..]);
            crc.update(data);
            out.extend_from_slice(&(data.len() as u32).to_be_bytes());
            out.extend_from_slice(&kind[..]);
            out.extend_from_slice(data);
            out.extend_from_slice(&crc.sum().to_be_bytes());
        }
        out
    }

    fn zlib(data: &[u8]) -> Vec<u8> {
        use std::io::Write;
        let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::best());
        z.write_all(data).unwrap();
        z.finish().unwrap()
    }

    /// A palette's transparency listing more entries than the palette
    /// is cut to it, as browsers cut it: the whole was passed over and
    /// every pixel came in opaque. And a colour profile that unpacks past
    /// any real one's size is left out rather than unpacked.
    #[test]
    fn a_png_s_overlong_transparency_and_profile_bomb_are_mended() {
        use super::*;
        let ihdr = |colour: u8| {
            let mut d = Vec::new();
            d.extend_from_slice(&2u32.to_be_bytes());
            d.extend_from_slice(&1u32.to_be_bytes());
            d.extend_from_slice(&[8, colour, 0, 0, 0]);
            d
        };
        let paletted = png_of(&[
            (b"IHDR", ihdr(3)),
            (b"PLTE", vec![255, 0, 0, 0, 0, 255]),
            (b"tRNS", vec![0, 255, 255, 255]),
            (b"IDAT", zlib(&[0, 0, 1])),
            (b"IEND", Vec::new()),
        ]);
        let img = decode(&paletted).unwrap();
        assert_eq!(img.rgba8[3], 0, "index 0 is clear: {:?}", img.rgba8);
        assert_eq!(&img.rgba8[4..8], &[0, 0, 255, 255]);
        let mut iccp = b"bomb\0\0".to_vec();
        iccp.extend_from_slice(&zlib(&vec![0u8; 9 << 20]));
        let bombed = png_of(&[
            (b"IHDR", ihdr(2)),
            (b"iCCP", iccp),
            (b"IDAT", zlib(&[0, 10, 20, 30, 40, 50, 60])),
            (b"IEND", Vec::new()),
        ]);
        assert!(png_mended(&bombed).is_some_and(|m| m.len() < 200));
        let img = decode(&bombed).unwrap();
        assert_eq!(&img.rgba8, &[10, 20, 30, 255, 40, 50, 60, 255]);
    }

    /// A PNG that says its values are light is shown as the light it is,
    /// unless it also says it is sRGB; and one without its last chunk is
    /// read all the same.
    #[test]
    fn a_png_s_gamma_is_read_and_its_end_supplied() {
        use super::*;
        let ihdr = || {
            let mut d = Vec::new();
            d.extend_from_slice(&1u32.to_be_bytes());
            d.extend_from_slice(&1u32.to_be_bytes());
            d.extend_from_slice(&[8, 2, 0, 0, 0]);
            d
        };
        let read = |gamma: u32, srgb: bool, end: bool| {
            let mut chunks: Vec<(&[u8; 4], Vec<u8>)> = vec![(b"IHDR", ihdr())];
            chunks.push((b"gAMA", gamma.to_be_bytes().to_vec()));
            if srgb {
                chunks.push((b"sRGB", vec![0]));
            }
            chunks.push((b"IDAT", zlib(&[0, 1, 55, 255])));
            if end {
                chunks.push((b"IEND", Vec::new()));
            }
            decode(&png_of(&chunks)).unwrap().rgba8
        };
        assert_eq!(read(45455, false, true), [1, 55, 255, 255]);
        let linear = read(100_000, false, true);
        assert!(
            linear[0].abs_diff(13) <= 1 && linear[1].abs_diff(128) <= 1,
            "{linear:?}"
        );
        assert_eq!(read(100_000, true, true), [1, 55, 255, 255]);
        assert_eq!(read(45455, false, false), [1, 55, 255, 255]);
    }

    /// What is all there is written by the table, and is what the curve
    /// worked out for each gave, to the level.
    #[test]
    fn a_jpeg_of_what_is_opaque_is_as_the_page_shows_it() {
        let shown = chitrakar_color::Srgb8::new();
        for i in 0..=100_000 {
            let v = i as f32 / 90_000.0;
            let curve = (chitrakar_color::linear_to_srgb(v.clamp(0.0, 1.0)) * 255.0).round() as u8;
            assert_eq!(shown.channel(v), curve, "{v}");
        }
    }

    /// Laid on white the way the page shows it: half a red is the pink a
    /// screen shows, not the paler one linear light makes.
    #[test]
    fn a_jpeg_lays_what_is_clear_on_white_as_the_page_shows_it() {
        use super::*;

        let half_red = LinearRgba {
            r: 0.5,
            g: 0.0,
            b: 0.0,
            a: 0.5,
        };
        let jpeg = encode_jpeg(8, 8, &[half_red; 64], 100).unwrap();
        let back = decode(&jpeg).unwrap();
        let px = &back.rgba8[..3];
        assert!(px[0] > 248, "{px:?}");
        assert!(
            (px[1] as i32 - 128).abs() <= 4 && (px[2] as i32 - 128).abs() <= 4,
            "{px:?}"
        );
    }

    /// A JPEG of a few hundred bytes whose frame says it is 65500 pixels
    /// square: the four bytes a pixel were set aside before anything
    /// else was asked, which in a browser stopped the engine for good.
    /// It is refused in words, from the header alone.
    #[test]
    fn a_picture_saying_it_is_vast_is_refused_before_anything_is_set_aside() {
        use super::*;
        let mut jpeg = vec![0xFF, 0xD8];
        // A quantisation table of ones.
        jpeg.extend([0xFF, 0xDB, 0x00, 0x43, 0x00]);
        jpeg.extend([1u8; 64]);
        // The frame: 8 bits, 65500 high, 65500 wide, one channel.
        jpeg.extend([
            0xFF, 0xC0, 0x00, 0x0B, 0x08, 0xFF, 0xDC, 0xFF, 0xDC, 0x01, 0x01, 0x11, 0x00,
        ]);
        // A Huffman table each way: one code of length one, for zero.
        for class in [0x00u8, 0x10] {
            jpeg.extend([0xFF, 0xC4, 0x00, 0x14, class]);
            jpeg.extend([1u8]);
            jpeg.extend([0u8; 15]);
            jpeg.push(0);
        }
        jpeg.extend([0xFF, 0xDA, 0x00, 0x08, 0x01, 0x01, 0x00, 0x00, 0x3F, 0x00]);
        jpeg.extend([0u8; 300]);
        jpeg.extend([0xFF, 0xD9]);
        match decode(&jpeg) {
            Err(e) => {
                let said = e.to_string();
                assert!(said.contains("65500 × 65500"), "said in words: {said}");
            }
            Ok(img) => panic!("a {}×{} picture was read", img.width, img.height),
        }
        assert!(
            fits(12_000, 12_000).is_ok(),
            "and a big photograph still fits"
        );
    }

    /// A baseline JPEG of flat 8 by 8 blocks, 32 pixels square, its colour
    /// halved each way, written a scan to a component: `luma` by rows of
    /// four blocks, `blue` and `red` of two.
    fn jpeg_in_three_scans(
        luma: [i32; 16],
        blue: [i32; 4],
        red: [i32; 4],
        restart: u16,
    ) -> Vec<u8> {
        let mut out = vec![0xff, 0xd8];
        let seg = |out: &mut Vec<u8>, marker: u8, body: &[u8]| {
            out.extend([0xff, marker]);
            out.extend((body.len() as u16 + 2).to_be_bytes());
            out.extend(body);
        };
        // Every step 8, so a block's one number is its level.
        let mut table = vec![0u8];
        table.extend([8u8; 64]);
        seg(&mut out, 0xdb, &table);
        seg(
            &mut out,
            0xc0,
            &[8, 0, 32, 0, 32, 3, 1, 0x22, 0, 2, 0x11, 0, 3, 0x11, 0],
        );
        // Twelve sizes, each four bits long; and nothing after them.
        let mut dc = vec![0u8, 0, 0, 0, 12, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        dc.extend(0u8..12);
        seg(&mut out, 0xc4, &dc);
        seg(
            &mut out,
            0xc4,
            &[0x10, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
        );
        if restart > 0 {
            seg(&mut out, 0xdd, &restart.to_be_bytes());
        }
        for (c, blocks) in [(1u8, &luma[..]), (2, &blue[..]), (3, &red[..])] {
            seg(&mut out, 0xda, &[1, c, 0, 0, 63, 0]);
            let (mut bits, mut before) = (String::new(), 0);
            let flush = |bits: &mut String, out: &mut Vec<u8>| {
                while !bits.len().is_multiple_of(8) {
                    bits.push('1');
                }
                for byte in bits.as_bytes().chunks(8) {
                    let v = byte.iter().fold(0u8, |v, b| v << 1 | (b - b'0'));
                    out.push(v);
                    if v == 0xff {
                        out.push(0);
                    }
                }
                bits.clear();
            };
            for (n, level) in blocks.iter().enumerate() {
                if restart > 0 && n > 0 && n % restart as usize == 0 {
                    flush(&mut bits, &mut out);
                    out.extend([0xff, 0xd0 + ((n / restart as usize - 1) % 8) as u8]);
                    before = 0;
                }
                let d: i32 = level - before;
                before = *level;
                let size = (32 - d.unsigned_abs().leading_zeros()) as usize;
                bits += &format!("{size:04b}");
                if size > 0 {
                    let v = if d > 0 { d } else { d + (1 << size) - 1 };
                    bits += &format!("{v:0size$b}");
                }
                bits.push('0');
            }
            flush(&mut bits, &mut out);
        }
        out.extend([0xff, 0xd9]);
        out
    }

    /// One written a scan to a component comes in as the picture it is.
    #[test]
    fn a_jpeg_in_a_scan_to_a_component_comes_in_whole() {
        let mut luma = [0i32; 16];
        for (i, l) in luma.iter_mut().enumerate() {
            *l = i as i32 * 12 - 90;
        }
        for restart in [0, 3] {
            let bytes = jpeg_in_three_scans(luma, [0; 4], [0, 0, 60, 60], restart);
            assert!(comes_in_scans(&bytes));
            let read = decode(&bytes).unwrap();
            assert_eq!((read.width, read.height), (32, 32));
            for (i, l) in luma.iter().enumerate() {
                let (x, y) = (i % 4 * 8 + 4, i / 4 * 8 + 4);
                let p = &read.rgba8[(y * 32 + x) * 4..][..4];
                let red = if y > 20 {
                    60.0
                } else if y < 10 {
                    0.0
                } else {
                    continue;
                };
                let l = *l as f32 + 128.0;
                let want = [l + 1.402 * red, l - 0.714 * red, l];
                for (got, want) in p.iter().zip(want) {
                    let want = want.clamp(0.0, 255.0);
                    assert!(
                        (f32::from(*got) - want).abs() < 4.0,
                        "{restart} at {x},{y}: {p:?} for {want}"
                    );
                }
            }
        }
        // With its last two bytes lost it is the same picture.
        let whole = jpeg_in_three_scans(luma, [0; 4], [0; 4], 0);
        let ends = decode(&whole).unwrap().rgba8;
        assert_eq!(decode(&whole[..whole.len() - 2]).unwrap().rgba8, ends);
        // And stopped before its last colour it is said to be cut short,
        // where it came in whole and in the wrong colours.
        let last = whole.windows(2).rposition(|w| w == [0xff, 0xda]).unwrap();
        assert!(decode(&whole[..last]).is_err());
        // Red, green and blue rather than a brightness and two colours,
        // where an Adobe marker says so.
        let mut plain_rgb = whole[..2].to_vec();
        plain_rgb.extend([0xff, 0xee, 0, 14]);
        plain_rgb.extend(b"Adobe");
        plain_rgb.extend([0, 100, 0, 0, 0, 0, 0]);
        plain_rgb.extend(&whole[2..]);
        let read = decode(&plain_rgb).unwrap();
        let p = &read.rgba8[(4 * 32 + 4) * 4..][..3];
        assert!(
            p[0].abs_diff(38) < 4 && p[1].abs_diff(128) < 4 && p[2].abs_diff(128) < 4,
            "{p:?}"
        );
        // One of the ordinary kind is not read so.
        let mut plain = Vec::new();
        image::codecs::jpeg::JpegEncoder::new(&mut plain)
            .encode(&[90; 32 * 32 * 3], 32, 32, image::ExtendedColorType::Rgb8)
            .unwrap();
        assert!(!comes_in_scans(&plain));
    }

    /// A phone's JPEG taken upright is stored on its side with an EXIF
    /// orientation saying so (6: a quarter turn clockwise to be seen),
    /// and comes in as it is seen: the left half on top. And 8, the
    /// other way: the right half on top.
    #[test]
    fn a_jpeg_turned_on_its_side_comes_in_upright() {
        use super::*;

        let (w, h) = (32u32, 16u32);
        let mut px = Vec::new();
        for _ in 0..h {
            for x in 0..w {
                px.extend_from_slice(if x < w / 2 {
                    &[255, 0, 0]
                } else {
                    &[0, 0, 255]
                });
            }
        }
        let mut jpeg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 95)
            .encode(&px, w, h, image::ExtendedColorType::Rgb8)
            .unwrap();
        for (orientation, top_red) in [(6u8, true), (8u8, false)] {
            // An APP1 segment holding a one-entry EXIF: Orientation.
            let mut exif = b"Exif\0\0II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0".to_vec();
            exif.extend_from_slice(&[orientation, 0, 0, 0, 0, 0, 0, 0]);
            let mut file = jpeg[..2].to_vec();
            file.extend_from_slice(&[0xff, 0xe1]);
            file.extend_from_slice(&((exif.len() + 2) as u16).to_be_bytes());
            file.extend_from_slice(&exif);
            file.extend_from_slice(&jpeg[2..]);
            let img = decode(&file).unwrap();
            assert_eq!((img.width, img.height), (h, w), "orientation {orientation}");
            let red_at = |y: u32| {
                let p = &img.rgba8[(y * img.width + img.width / 2) as usize * 4..][..3];
                p[0] > 200 && p[2] < 60
            };
            assert_eq!(red_at(2), top_red, "orientation {orientation}: the top");
            assert_eq!(
                red_at(w - 3),
                !top_red,
                "orientation {orientation}: the bottom"
            );
        }
        // Two EXIF segments, 8 and then 1: the first is the one every
        // viewer reads, so the picture comes in turned.
        let segment = |o: u8| {
            let mut exif = b"Exif  II*         ".to_vec();
            exif.extend_from_slice(&[o, 0, 0, 0, 0, 0, 0, 0]);
            let mut seg = vec![0xff, 0xe1];
            seg.extend_from_slice(&((exif.len() + 2) as u16).to_be_bytes());
            seg.extend_from_slice(&exif);
            seg
        };
        let mut file = jpeg[..2].to_vec();
        file.extend_from_slice(&segment(8));
        file.extend_from_slice(&segment(1));
        file.extend_from_slice(&jpeg[2..]);
        let img = decode(&file).unwrap();
        assert_eq!((img.width, img.height), (h, w), "by the first segment");
        // A first segment that says nothing a reader takes (0 is no
        // orientation) is the one read all the same: the 6 after it is
        // not, and the picture comes in as it lies.
        let mut file = jpeg[..2].to_vec();
        file.extend_from_slice(&segment(0));
        file.extend_from_slice(&segment(6));
        file.extend_from_slice(&jpeg[2..]);
        let img = decode(&file).unwrap();
        assert_eq!((img.width, img.height), (w, h), "a first segment silent");
        // Nor is an orientation said to be two numbers.
        let mut exif = b"Exif\0\0II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x02\0\0\0".to_vec();
        exif.extend_from_slice(&[6, 0, 0, 0, 0, 0, 0, 0]);
        let mut file = jpeg[..2].to_vec();
        file.extend_from_slice(&[0xff, 0xe1]);
        file.extend_from_slice(&((exif.len() + 2) as u16).to_be_bytes());
        file.extend_from_slice(&exif);
        file.extend_from_slice(&jpeg[2..]);
        let img = decode(&file).unwrap();
        assert_eq!((img.width, img.height), (w, h), "a count of two");
        // An empty EXIF segment first is passed over, as Chromium passes
        // it: the one after it says, and the picture is turned.
        let mut file = jpeg[..2].to_vec();
        file.extend_from_slice(&[0xff, 0xe1, 0, 8]);
        file.extend_from_slice(b"Exif\0\0");
        file.extend_from_slice(&segment(6));
        file.extend_from_slice(&jpeg[2..]);
        let img = decode(&file).unwrap();
        assert_eq!((img.width, img.height), (h, w), "past an empty segment");
    }

    #[test]
    fn a_picture_named_as_a_raw_file_is_the_picture() {
        let px = [200u8, 100, 50, 255].repeat(4);
        let png = encode_png(2, 2, &px).unwrap();
        let img = decode_named(&png, "20190401_120000.dng").unwrap();
        assert_eq!((img.width, img.height, &img.rgba8[..4]), (2, 2, &px[..4]));
        assert!(decode_named(b"II*\0 and then not much", "photo.dng").is_err());
    }

    /// An 8-bit picture of every kind is read as the general road reads
    /// it — grey, grey with alpha, colour, colour with alpha — through the
    /// widening in place (`eight_bit`), pixel for pixel, and as a PNG and
    /// a JPEG both. Uneven sizes, so a row is not a multiple of anything.
    #[test]
    fn an_eight_bit_picture_is_widened_in_place_to_what_the_general_road_gives() {
        use image::{ColorType, ImageEncoder};
        let (w, h) = (13u32, 7u32);
        let pattern = |c: usize| -> Vec<u8> {
            (0..(w * h) as usize * c)
                .map(|i| ((i * 37 + i / 5 * 11) % 256) as u8)
                .collect()
        };
        for (kind, channels) in [
            (ColorType::L8, 1),
            (ColorType::La8, 2),
            (ColorType::Rgb8, 3),
            (ColorType::Rgba8, 4),
        ] {
            let raw = pattern(channels);
            let mut png = Vec::new();
            image::codecs::png::PngEncoder::new(&mut png)
                .write_image(&raw, w, h, kind.into())
                .unwrap();
            let general = image::load_from_memory(&png).unwrap().to_rgba8().into_raw();
            let mine = decode(&png).unwrap();
            assert_eq!((mine.width, mine.height), (w, h), "{kind:?}");
            assert_eq!(mine.rgba8, general, "{kind:?} as a PNG");
        }
        for (kind, channels) in [(ColorType::L8, 1), (ColorType::Rgb8, 3)] {
            let raw = pattern(channels);
            let mut jpeg = Vec::new();
            image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 90)
                .write_image(&raw, w, h, kind.into())
                .unwrap();
            let general = image::load_from_memory(&jpeg)
                .unwrap()
                .to_rgba8()
                .into_raw();
            assert_eq!(decode(&jpeg).unwrap().rgba8, general, "{kind:?} as a JPEG");
        }
    }

    use super::*;

    #[test]
    fn png_roundtrip_preserves_pixels() {
        let pixels: Vec<u8> = vec![
            255, 0, 0, 255, /**/ 0, 255, 0, 255, //
            0, 0, 255, 255, /**/ 255, 255, 255, 128,
        ];
        let png = encode_png(2, 2, &pixels).unwrap();
        let decoded = decode(&png).unwrap();
        assert_eq!((decoded.width, decoded.height), (2, 2));
        assert_eq!(decoded.rgba8, pixels);
    }

    /// A tagged picture arrives as the colour it names, not merely as
    /// different numbers.
    ///
    /// What this used to say was `assert_ne!` — that the pixel changed.
    /// Every wrong conversion changes the pixel too, so the only thing
    /// it ruled out was the profile being ignored altogether; channels
    /// swapped, the transfer function applied twice, or the transform
    /// run backwards would all have passed.
    ///
    /// Importing is one-way, so there is no round trip to lean on. What
    /// stands in for one is the definition: Display P3 and sRGB share a
    /// white point and a transfer function and differ in their primaries,
    /// so the answer follows from the two primary matrices alone.
    /// Linearize (200,100,50), through P3's matrix to XYZ, back through
    /// the inverse of sRGB's, and encode: (215, 93, 31). Wider primaries
    /// mean the same colour needs a more extreme triple to say it in
    /// sRGB, which is the sense of the change as well as its size.
    ///
    /// Two levels of slack, which is what a real profile's own
    /// chromatic adaptation and table rounding cost against the
    /// arithmetic — this lands one level under on red and green.
    #[test]
    fn embedded_icc_profile_is_honored_on_import() {
        use image::ImageEncoder;
        // Encode a PNG tagged as Display P3.
        let pixels = vec![200u8, 100, 50, 255];
        let mut png_p3 = std::io::Cursor::new(Vec::new());
        let mut enc = image::codecs::png::PngEncoder::new(&mut png_p3);
        enc.set_icc_profile(chitrakar_color::cms::display_p3_profile_bytes())
            .unwrap();
        enc.write_image(&pixels, 1, 1, image::ExtendedColorType::Rgba8)
            .unwrap();

        // The same pixel untagged decodes verbatim; tagged, it converts.
        let plain = decode(&encode_png(1, 1, &pixels).unwrap()).unwrap();
        assert_eq!(plain.rgba8, pixels);
        let tagged = decode(&png_p3.into_inner()).unwrap();
        assert_ne!(tagged.rgba8, pixels, "P3-tagged pixels must be normalized");
        let want = [215i32, 93, 31];
        for (c, name) in [(0usize, "red"), (1, "green"), (2, "blue")] {
            let got = tagged.rgba8[c] as i32;
            assert!(
                (got - want[c]).abs() <= 2,
                "the {name} the file names is {}, got {got} (whole pixel {:?})",
                want[c],
                &tagged.rgba8[..3]
            );
        }
        assert_eq!(tagged.rgba8[3], 255, "alpha preserved");
    }

    /// A WebP read back, for the tests: the engine never reads one.
    pub(crate) fn decode_webp(bytes: &[u8]) -> SourceImage {
        let mut d = image_webp::WebPDecoder::new(std::io::Cursor::new(bytes)).unwrap();
        let (width, height) = d.dimensions();
        assert!(d.has_alpha(), "the alpha was left out");
        let mut rgba8 = vec![0; d.output_buffer_size().unwrap()];
        d.read_image(&mut rgba8).unwrap();
        SourceImage {
            width,
            height,
            rgba8,
            inks: None,
        }
    }

    #[test]
    fn a_webp_holds_every_pixel_a_png_does() {
        // Lossless means lossless: every byte back, the half-covered
        // ones and the clear ones too, which is what it is for.
        let (w, h) = (37u32, 23u32);
        let mut seed = 0x2545_f491u32;
        let rgba8: Vec<u8> = (0..w * h * 4)
            .map(|_| {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                (seed >> 24) as u8
            })
            .collect();
        let webp = Raster::Webp.encode(w, h, &rgba8).unwrap();
        assert_eq!(&webp[0..4], b"RIFF");
        assert_eq!(&webp[8..12], b"WEBP");
        let back = decode_webp(&webp);
        assert_eq!((back.width, back.height), (w, h));
        assert!(back.rgba8 == rgba8, "a lossless WebP changed pixels");
        // And it is a different file from the PNG of the same pixels.
        assert_eq!(&Raster::Png.encode(w, h, &rgba8).unwrap()[1..4], b"PNG");
    }

    #[test]
    fn jpeg_flattens_transparency_onto_white() {
        // Two pixels: opaque red, and a half-covered red. JPEG has no alpha,
        // so the second must land halfway to white rather than being
        // dropped or coming out fully red.
        let half = LinearRgba {
            r: 0.5,
            g: 0.0,
            b: 0.0,
            a: 0.5,
        };
        let opaque = LinearRgba {
            r: 1.0,
            g: 0.0,
            b: 0.0,
            a: 1.0,
        };
        let jpeg = encode_jpeg(2, 1, &[opaque, half], 92).unwrap();
        assert_eq!(&jpeg[0..2], &[0xff, 0xd8], "JPEG SOI marker");

        let decoded = decode(&jpeg).unwrap();
        assert_eq!((decoded.width, decoded.height), (2, 1));
        let px = |i: usize| &decoded.rgba8[i * 4..i * 4 + 3];
        assert!(
            px(0)[0] > 240 && px(0)[1] < 30,
            "opaque red survives: {:?}",
            px(0)
        );
        // Half coverage over white: red stays high, the other channels lift
        // half way to white as the page shows it — about 128, not the 188
        // half of linear light comes to.
        assert!(
            (100..=160).contains(&px(1)[1]) && (100..=160).contains(&px(1)[2]),
            "half-covered pixel blends toward white: {:?}",
            px(1)
        );
        assert!(px(1)[0] > 200, "and keeps its red: {:?}", px(1));
    }

    #[test]
    fn working_conversion_premultiplies() {
        let png = encode_png(1, 1, &[255, 255, 255, 128]).unwrap();
        let working = decode(&png).unwrap().to_working();
        let px = working[0];
        assert!((px.a - 128.0 / 255.0).abs() < 1e-3);
        assert!(px.r <= px.a, "premultiplied channel can't exceed alpha");
    }
}
