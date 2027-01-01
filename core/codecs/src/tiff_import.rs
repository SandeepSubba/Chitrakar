//! Reading a TIFF: what scanners, print shops and photographers' archives
//! keep pictures in. The engine wrote TIFFs (a press's CMYK separation)
//! long before it could read one; a TIFF placed in the browser went to the
//! browser's decoder, which only Safari has, so everywhere else it was
//! refused.
//!
//! Every picture comes out as 8-bit sRGB, as a PNG or a JPEG does: grey,
//! a palette, RGB and RGBA, CMYK and YCbCr; one bit a sample up to
//! sixteen, and floating point. An embedded profile is honoured — an RGB
//! one through the same normalisation a photograph's goes through, a CMYK
//! one through the press transform — and associated (premultiplied) alpha
//! is undone, since the engine keeps straight alpha at this edge. Only the
//! first picture of a many-page TIFF is read. Two layouts are refused in
//! words: colours kept in planes of their own, and a fax's compression.
//!
//! The `tiff` crate refuses a palette picture outright (it has no colour
//! type for one), and reads samples narrower than a byte as if each were
//! a byte, running off the end of the strip. So a palette picture, or a
//! grey one of 1, 2 or 4 bits, is read through a copy whose directory says
//! it is plain grey — of 8 bits, as many columns as each row has bytes,
//! when it is narrower — and the decoder hands back the bytes as stored:
//! they are unpacked, and the palette looked up, here.

use crate::{CodecError, SourceImage};
use std::io::Cursor;
use tiff::decoder::{Decoder, DecodingResult, Limits};
use tiff::tags::Tag;
use tiff::ColorType;

/// Whether the bytes are a TIFF (classic or big, either byte order).
pub fn is_tiff(b: &[u8]) -> bool {
    b.len() >= 4 && matches!(&b[..4], b"II*\0" | b"MM\0*" | b"II+\0" | b"MM\0+")
}

fn bad(what: impl std::fmt::Display) -> CodecError {
    let mut what = what.to_string();
    // By name, where the reader has only the number.
    for (number, name) in [
        ("50000", "Zstandard"),
        ("50001", "WebP"),
        ("34925", "LZMA"),
        ("34712", "JPEG 2000"),
    ] {
        if what.contains(&format!("Unknown({number})")) {
            what = format!(
                "packed with {name}, which is not read here. Saved again with LZW or ZIP compression, it opens"
            );
        }
    }
    CodecError::Format(format!("TIFF: {what}"))
}

/// A decoder held to what the editor holds of any picture rather than to
/// the crate's own quarter of a gigabyte, which refused a 45-megapixel
/// 16-bit photograph — a camera's ordinary TIFF — that came in as a PNG.
type Reading<'a> = Decoder<Cursor<&'a [u8]>>;

fn decoder(bytes: &[u8]) -> Result<Reading<'_>, CodecError> {
    decoder_at(bytes).map(|(dec, _)| dec)
}

/// The same, and which of the file's pictures it stands at.
fn decoder_at(bytes: &[u8]) -> Result<(Reading<'_>, usize), CodecError> {
    let mut limits = Limits::default();
    // Eight bytes a pixel is sixteen-bit colour with alpha, at the most
    // pixels any reader takes.
    limits.decoding_buffer_size = (crate::MAX_PICTURE_PIXELS as usize).saturating_mul(8);
    // And a strip or a tile as large as the picture: a TIFF in one strip,
    // as dcraw, LibRaw and tifffile write one, held to the crate's own
    // 128 megabytes, refused a 24-megapixel 16-bit photograph.
    limits.intermediate_buffer_size = limits.decoding_buffer_size;
    let mut dec = Decoder::new(Cursor::new(bytes))
        .map_err(bad)?
        .with_limits(limits);
    // Past pictures that say they are a smaller copy of another (the first
    // bit of the subfile's type), as some put before the picture itself: a
    // photograph came in as its own thumbnail. Where that is all there is,
    // it is the picture.
    let small = |dec: &mut Decoder<Cursor<&[u8]>>| {
        dec.find_tag(Tag::NewSubfileType)
            .ok()
            .flatten()
            .and_then(|v| v.into_u32().ok())
            .is_some_and(|v| v & 1 == 1)
    };
    let mut past = 0;
    while small(&mut dec) {
        past += 1;
        if past > 64 || !dec.more_images() || dec.next_image().is_err() {
            dec.seek_to_image(0).map_err(bad)?;
            past = 0;
            break;
        }
    }
    Ok((dec, past))
}

/// How large a JPEG says it is, in its frame's header.
fn jpeg_says(bytes: &[u8]) -> Option<[usize; 2]> {
    let mut at = 2;
    loop {
        while *bytes.get(at)? == 0xff && *bytes.get(at + 1)? == 0xff {
            at += 1;
        }
        if *bytes.get(at)? != 0xff {
            return None;
        }
        let kind = *bytes.get(at + 1)?;
        let long =
            |i: usize| Some(usize::from(*bytes.get(i)?) << 8 | usize::from(*bytes.get(i + 1)?));
        if matches!(kind, 0xc0..=0xcf) && !matches!(kind, 0xc4 | 0xc8 | 0xcc) {
            return Some([long(at + 7)?, long(at + 5)?]);
        }
        at += 2 + long(at + 2)?;
    }
}

/// The largest a tile is made of a picture smaller than it, in pixels.
const TILE_MOST: usize = 4096 * 4096;

/// How many pages a TIFF has: its pictures, but for the smaller copies and
/// the masks of others.
pub fn tiff_pages(bytes: &[u8]) -> usize {
    if !is_tiff(bytes) {
        return 0;
    }
    let Ok(mut dec) = decoder(bytes) else {
        return 0;
    };
    let mut pages = 0;
    for _ in 0..1000 {
        let kind = dec
            .find_tag(Tag::NewSubfileType)
            .ok()
            .flatten()
            .and_then(|v| v.into_u32().ok())
            .unwrap_or(0);
        pages += usize::from(kind & 0b101 == 0);
        if !dec.more_images() || dec.next_image().is_err() {
            break;
        }
    }
    pages
}

/// The first picture in a TIFF, as 8-bit sRGB with straight alpha.
pub fn decode_tiff(bytes: &[u8]) -> Result<SourceImage, CodecError> {
    let (mut dec, nth) = decoder_at(bytes)?;
    let (width, height) = dec.dimensions().map_err(bad)?;
    crate::fits(width, height)?;
    let as_grey;
    let mut white_is_zero = false;
    let mut differenced = false;
    // Colours in planes of their own are not read; said before the
    // decoder says it in its own words.
    let planes = dec
        .find_tag_unsigned::<u16>(Tag::PlanarConfiguration)
        .ok()
        .flatten()
        == Some(2)
        && dec
            .find_tag_unsigned::<u16>(Tag::SamplesPerPixel)
            .ok()
            .flatten()
            .is_some_and(|n| n > 1);
    if planes {
        return Err(bad(
            "its colours are kept in separate planes, which is not read; save it again with the pixels interleaved",
        ));
    }
    // Kinds the reader cannot take, said as what they are: handed on,
    // they failed as "damaged" or as channels the file does not have.
    fn tag(dec: &mut Decoder<Cursor<&[u8]>>, t: Tag) -> Option<u32> {
        dec.find_tag_unsigned::<u32>(t).ok().flatten()
    }
    let samples = tag(&mut dec, Tag::SamplesPerPixel).unwrap_or(1);
    let bits = dec
        .find_tag_unsigned_vec::<u16>(Tag::BitsPerSample)
        .ok()
        .flatten()
        .and_then(|b| b.first().copied())
        .unwrap_or(1);
    let tiled = tag(&mut dec, Tag::TileWidth).is_some();
    let grey = matches!(tag(&mut dec, Tag::PhotometricInterpretation), Some(0 | 1));
    if samples == 1 && bits < 8 && tiled {
        return Err(bad(
            "a tiled picture of fewer than eight bits a sample is not read; save it again in strips, or at 8 bits",
        ));
    }
    if grey && samples == 2 && (tiled || !matches!(bits, 8 | 16)) {
        return Err(bad(
            "grey with transparency is read at 8 or 16 bits, in strips; save it again so, or as RGB",
        ));
    }
    let color = match as_plain_grey(bytes, nth) {
        Some(plain) => {
            as_grey = plain.bytes;
            white_is_zero = plain.white_is_zero;
            differenced = plain.differenced;
            dec = decoder(&as_grey[..])?;
            if !matches!(dec.colortype().map_err(bad)?, ColorType::Gray(_)) {
                return Err(bad("a grey or palette picture that is neither"));
            }
            if plain.palette {
                ColorType::Palette(plain.bits)
            } else if plain.alpha {
                ColorType::GrayA(plain.bits)
            } else {
                ColorType::Gray(plain.bits)
            }
        }
        None => dec.colortype().map_err(bad)?,
    };
    // Which way up the picture is meant to be seen (a camera turned on
    // its side writes 6 or 8 here and leaves the pixels as they fell).
    let orientation = dec
        .find_tag_unsigned::<u16>(Tag::Orientation)
        .ok()
        .flatten()
        .and_then(|o| u8::try_from(o).ok())
        .and_then(image::metadata::Orientation::from_exif)
        .unwrap_or(image::metadata::Orientation::NoTransforms);
    // The profile's bytes come back as a list of integers of whatever
    // width the reader settles on, which the byte-vector helper refuses.
    let icc = dec
        .find_tag_unsigned_vec::<u8>(Tag::Unknown(34675))
        .ok()
        .flatten()
        .or_else(|| dec.get_tag_u8_vec(Tag::Unknown(34675)).ok());
    // ExtraSamples 1 is associated alpha: colour already multiplied by it.
    // And 0 is "unspecified": not transparency at all but what Photoshop
    // writes for a saved selection, which cut everything outside it away.
    let extra = dec
        .find_tag_unsigned_vec::<u16>(Tag::ExtraSamples)
        .ok()
        .flatten();
    let premultiplied = extra.as_ref().is_some_and(|v| v.first() == Some(&1));
    let not_alpha = extra.as_ref().is_some_and(|v| v.first() == Some(&0));
    let palette = if matches!(color, ColorType::Palette(_)) {
        Some(
            dec.find_tag_unsigned_vec::<u16>(Tag::ColorMap)
                .ok()
                .flatten()
                // Of sixteen bits, though some old writers put eight in
                // them: read as they stand, such a picture was black.
                .map(|map: Vec<u16>| {
                    if map.iter().all(|v| *v < 256) {
                        map.into_iter().map(|v| v * 257).collect()
                    } else {
                        map
                    }
                })
                .ok_or_else(|| bad("a palette picture with no palette"))?,
        )
    } else {
        None
    };
    // A JPEG inside a TIFF comes out of its decoder as RGB already.
    let jpeg_inside = matches!(
        dec.find_tag_unsigned::<u16>(Tag::Compression)
            .ok()
            .flatten(),
        Some(6 | 7)
    );
    // Colour sampled at less than every pixel (YCbCrSubSampling, 2×2 when
    // unsaid) outside a JPEG is not something the decoder reads: said so,
    // rather than as the "damaged or cut short" its shortfall came out as.
    if matches!(color, ColorType::YCbCr(_)) && !jpeg_inside {
        let sampling = dec
            .find_tag_unsigned_vec::<u16>(Tag::Unknown(530))
            .ok()
            .flatten()
            .unwrap_or_else(|| vec![2, 2]);
        if sampling.iter().any(|&s| s > 1) {
            return Err(bad(
                "a YCbCr picture with its colour sampled at less than every pixel is read only when JPEG-compressed; save it again as RGB",
            ));
        }
    }
    // Whether the JPEG inside says it is Adobe's (APP14: FF EE, its
    // length, then "Adobe"), asked of the JPEG alone — its shared tables
    // and its first strip or tile: asked of the whole file, a Photoshop
    // thumbnail beside the picture answered for it, and the picture came
    // in as its own negative after all.
    let adobe_marked = jpeg_inside && {
        let marked = |b: &[u8]| {
            b.windows(9)
                .any(|w| w[0] == 0xff && w[1] == 0xee && &w[4..] == b"Adobe")
        };
        let tables = dec.get_tag_u8_vec(Tag::JPEGTables).ok().unwrap_or_default();
        let mut first = |offsets: Tag, counts: Tag| {
            let off = dec
                .find_tag_unsigned_vec::<u64>(offsets)
                .ok()
                .flatten()?
                .first()
                .copied()? as usize;
            let len = dec
                .find_tag_unsigned_vec::<u64>(counts)
                .ok()
                .flatten()?
                .first()
                .copied()? as usize;
            bytes.get(off..off.checked_add(len)?.min(bytes.len()))
        };
        marked(&tables)
            || first(Tag::StripOffsets, Tag::StripByteCounts).is_some_and(marked)
            || first(Tag::TileOffsets, Tag::TileByteCounts).is_some_and(marked)
    };
    // And how large each of the JPEGs inside says it is, which is taken at its
    // word for the room: one byte wrong there asked for gigabytes, and stopped
    // the engine.
    if jpeg_inside {
        let across = tag(&mut dec, Tag::TileWidth).unwrap_or(width);
        // (A strip of all the rows may say any number of them; a tile is as
        // large as it says, however small the picture in it.)
        let down = tag(&mut dec, Tag::TileLength).unwrap_or_else(|| {
            tag(&mut dec, Tag::RowsPerStrip)
                .unwrap_or(height)
                .min(height.max(16) * 2)
        });
        // (And no larger than a tile is made: one of the size a small damaged
        // file said, its JPEG with it, stopped the engine.)
        let large = (across as usize).saturating_mul(down as usize);
        let picture = (width as usize).saturating_mul(height as usize);
        if large > picture.saturating_mul(2).max(TILE_MOST) {
            return Err(bad(
                "it is damaged: it says it is in parts far larger than the picture is",
            ));
        }
        let most = (across as usize)
            .saturating_mul(down as usize)
            .saturating_mul(2)
            .saturating_add(1 << 20);
        let mut list = |t: Tag| {
            dec.find_tag_unsigned_vec::<u64>(t)
                .ok()
                .flatten()
                .unwrap_or_default()
        };
        let mut places = list(Tag::StripOffsets);
        places.extend(list(Tag::TileOffsets));
        for place in places {
            let jpeg = usize::try_from(place).ok().and_then(|p| bytes.get(p..));
            if jpeg
                .and_then(jpeg_says)
                .is_some_and(|[w, h]| w.saturating_mul(h) > most)
            {
                return Err(bad(
                    "it is damaged: a part of it says it is larger than the picture it is of",
                ));
            }
        }
    }
    let (channels, bits) = match color {
        ColorType::Gray(b) | ColorType::Palette(b) => (1, b),
        ColorType::GrayA(b) => (2, b),
        ColorType::RGB(b) | ColorType::YCbCr(b) => (3, b),
        ColorType::RGBA(b) | ColorType::CMYK(b) => (4, b),
    };
    if bits == 0 {
        return Err(bad("it says its samples have no bits in them"));
    }
    let pixels = width as usize * height as usize;
    // A fax machine's compression, which the decoder cannot read, said in
    // words rather than in its own. (Colours in planes of their own,
    // Photoshop's "Per Channel" order, are said at the start.)
    if matches!(
        dec.find_tag_unsigned::<u16>(Tag::Compression)
            .ok()
            .flatten(),
        Some(2..=4)
    ) {
        return Err(bad(
            "it is compressed as a fax is (CCITT), which is not read; save it again uncompressed or with LZW",
        ));
    }
    // Bits written last first in each byte (FillOrder 2), which the
    // decoder takes as written: a fax-style scan came in with its pixels
    // scrambled inside every byte. Turned round here, where the bytes are
    // as stored — uncompressed; compressed that way it is said.
    let reversed = dec.find_tag_unsigned::<u16>(Tag::FillOrder).ok().flatten() == Some(2);
    let stored = dec
        .find_tag_unsigned::<u16>(Tag::Compression)
        .ok()
        .flatten()
        .unwrap_or(1)
        == 1;
    if reversed && !stored {
        return Err(bad(
            "its bits are stored last first in each byte (FillOrder 2) and compressed, which is not read; save it again in the usual order",
        ));
    }
    let mut data = dec.read_image().map_err(bad)?;
    if reversed {
        match &mut data {
            DecodingResult::U8(v) => v.iter_mut().for_each(|b| *b = b.reverse_bits()),
            // Wider samples stored that way are read as stored no longer:
            // a sixteen-bit file came in scrambled without a word.
            _ => {
                return Err(bad(
                    "its bits are stored last first in each byte (FillOrder 2) in samples wider than a byte, which is not read; save it again in the usual order",
                ))
            }
        }
    }
    // Each row's samples are differences from the one two before (grey
    // from grey, alpha from alpha): added back up, a row at a time.
    if differenced {
        let row = width as usize * 2;
        match &mut data {
            DecodingResult::U8(v) => v.chunks_mut(row).for_each(|r| {
                for i in 2..r.len() {
                    r[i] = r[i].wrapping_add(r[i - 2]);
                }
            }),
            DecodingResult::U16(v) => v.chunks_mut(row).for_each(|r| {
                for i in 2..r.len() {
                    r[i] = r[i].wrapping_add(r[i - 2]);
                }
            }),
            _ => {}
        }
    }
    // A floating-point file's alpha is coverage, not a colour: it is read
    // straight, where its colours go through the curve a screen shows.
    let is_float = matches!(data, DecodingResult::F32(_) | DecodingResult::F64(_));
    let float_alpha = match color {
        ColorType::RGBA(_) | ColorType::GrayA(_) => Some(channels - 1),
        _ => None,
    };
    // Each sample as 0..=255 — or, for a palette, as its index.
    let samples: Vec<u16> = match data {
        DecodingResult::U8(v) if bits < 8 => {
            let raw = unpack(&v, width as usize, height as usize, channels, bits);
            if palette.is_some() {
                raw
            } else {
                let top = (1u32 << bits) - 1;
                raw.into_iter()
                    .map(|x| (x as u32 * 255 / top) as u16)
                    .collect()
            }
        }
        DecodingResult::U8(v) => v.into_iter().map(u16::from).collect(),
        DecodingResult::U16(v) if palette.is_some() => v,
        DecodingResult::U16(v) => v
            .into_iter()
            .map(|x| ((x as u32 + 128) / 257) as u16)
            .collect(),
        DecodingResult::U32(v) => v.into_iter().map(|x| (x >> 24) as u16).collect(),
        // A float TIFF is light, not code values: encoded for the screen
        // — its colour. Its transparency is coverage, and is not: put on
        // the screen's curve, half transparent came in at 188 of 255.
        DecodingResult::F32(v) => float_samples(&v, channels, float_alpha, premultiplied),
        DecodingResult::F64(v) => float_samples(&v, channels, float_alpha, premultiplied),
        _ => return Err(bad("signed or 64-bit samples are not read")),
    };
    if samples.len() < pixels * channels {
        return Err(bad("fewer samples than the picture is big"));
    }
    // Read through the plain copy, white-is-zero grey is still the
    // other way up (the decoder turns it only when it reads it itself).
    // Only the grey: an alpha beside it is coverage either way.
    let samples = if white_is_zero {
        samples
            .into_iter()
            .enumerate()
            .map(|(i, v)| {
                if i % channels == 0 {
                    255 - v.min(255)
                } else {
                    v
                }
            })
            .collect()
    } else {
        samples
    };
    // Inks a JPEG inside the file carries with no Adobe marker are read
    // by the decoder as Adobe's, stored the other way up, and turned: so
    // they are turned back. libtiff writes them so (Pillow, GIMP,
    // ImageMagick), and every such file came in as its own negative.
    let samples = if jpeg_inside && matches!(color, ColorType::CMYK(_)) && !adobe_marked {
        samples.into_iter().map(|v| 255 - v.min(255)).collect()
    } else {
        samples
    };

    let mut rgba8 = vec![0u8; pixels * 4];
    let mut cmyk: Option<chitrakar_color::cms::CmykCms> = None;
    if matches!(color, ColorType::CMYK(_)) {
        cmyk = icc
            .as_deref()
            .and_then(|p| chitrakar_color::cms::CmykCms::new(p).ok());
    }
    let mut inks = match &cmyk {
        Some(_) => vec![0u8; pixels * 4],
        None => Vec::new(),
    };
    for i in 0..pixels {
        let s = &samples[i * channels..i * channels + channels];
        let px: [u8; 4] = match color {
            ColorType::Gray(_) => [s[0] as u8, s[0] as u8, s[0] as u8, 255],
            ColorType::GrayA(_) if not_alpha => [s[0] as u8, s[0] as u8, s[0] as u8, 255],
            ColorType::GrayA(_) => [s[0] as u8, s[0] as u8, s[0] as u8, s[1] as u8],
            ColorType::RGB(_) => [s[0] as u8, s[1] as u8, s[2] as u8, 255],
            ColorType::RGBA(_) if not_alpha => [s[0] as u8, s[1] as u8, s[2] as u8, 255],
            ColorType::RGBA(_) => [s[0] as u8, s[1] as u8, s[2] as u8, s[3] as u8],
            ColorType::YCbCr(_) if jpeg_inside => [s[0] as u8, s[1] as u8, s[2] as u8, 255],
            ColorType::YCbCr(_) => ycbcr(s[0], s[1], s[2]),
            ColorType::Palette(_) => {
                let map = palette.as_deref().unwrap_or(&[]);
                let n = map.len() / 3;
                let k = (s[0] as usize).min(n.saturating_sub(1));
                let at = |c: usize| map.get(c * n + k).map_or(0, |v| (v >> 8) as u8);
                [at(0), at(1), at(2), 255]
            }
            ColorType::CMYK(_) => {
                let ink = |v: u16| v as f32 / 255.0;
                match &cmyk {
                    // Through the press profile it was separated for.
                    Some(t) => {
                        inks[i * 4..i * 4 + 4]
                            .copy_from_slice(&[s[0], s[1], s[2], s[3]].map(|v| v.min(255) as u8));
                        let c = t.to_working(ink(s[0]), ink(s[1]), ink(s[2]), ink(s[3]), 1.0);
                        let srgb = |v: f32| {
                            (chitrakar_color::linear_to_srgb(v.clamp(0.0, 1.0)) * 255.0).round()
                                as u8
                        };
                        [srgb(c.r), srgb(c.g), srgb(c.b), 255]
                    }
                    // No profile: the plain subtraction every reader falls back on.
                    None => {
                        let k = 1.0 - ink(s[3]);
                        let ch = |v: u16| ((1.0 - ink(v)) * k * 255.0).round() as u8;
                        [ch(s[0]), ch(s[1]), ch(s[2]), 255]
                    }
                }
            }
        };
        rgba8[i * 4..i * 4 + 4].copy_from_slice(&px);
    }
    // A float file's colour was taken off its alpha in light, before the
    // screen's curve (`float_samples`): taken off again here, in 8-bit
    // after the curve, it came in far too bright.
    let floats = is_float && float_alpha.is_some();
    if premultiplied && !floats {
        for p in rgba8.as_chunks_mut::<4>().0 {
            let a = p[3] as u32;
            if a > 0 && a < 255 {
                for c in &mut p[..3] {
                    *c = ((*c as u32 * 255 + a / 2) / a).min(255) as u8;
                }
            }
        }
    }
    // Every kind of picture in colour or grey, whatever it was stored as:
    // a YCbCr one (a JPEG inside) and a palette are RGB once read, and a
    // Display P3 one of either came in as though it were sRGB.
    if let (
        Some(icc),
        ColorType::RGB(_)
        | ColorType::RGBA(_)
        | ColorType::Gray(_)
        | ColorType::GrayA(_)
        | ColorType::YCbCr(_)
        | ColorType::Palette(_),
    ) = (icc.as_deref(), color)
    {
        if is_float {
            // A float file's samples are light, already taken onto the
            // screen's curve above, as Photoshop takes every 32-bit
            // picture to be light whatever its profile's curve: put
            // through a linear profile's curve as well, the light was
            // brightened twice (40 of 255 came in at 175 for 110). Its
            // primaries are still its own.
            chitrakar_color::cms::normalize_light_rgba8_to_srgb(icc, &mut rgba8);
        } else {
            chitrakar_color::cms::normalize_rgba8_to_srgb(icc, &mut rgba8);
        }
    }
    Ok(crate::upright(
        SourceImage {
            width,
            height,
            rgba8,
            inks: cmyk
                .and(icc)
                .map(|icc| crate::inks::Inks { cmyk: inks, icc }),
        },
        orientation,
    ))
}

/// A TIFF the decoder is handed in another's words: see the module's
/// note. `bits` is the width of a sample as stored.
struct PlainGrey {
    bytes: Vec<u8>,
    bits: u8,
    palette: bool,
    /** Grey and alpha, interleaved. */
    alpha: bool,
    /** Written with horizontal differencing, to be undone here, two
     * samples apart. */
    differenced: bool,
    white_is_zero: bool,
}

/// A copy of a palette picture, or a grey one narrower than a byte, whose
/// directory (the `nth`, a smaller copy of it going before in some) says
/// plain grey; `None` for any other picture, and for
/// one whose directory cannot be read or rewritten in place.
fn as_plain_grey(bytes: &[u8], nth: usize) -> Option<PlainGrey> {
    let little = match bytes.get(..2)? {
        b"II" => true,
        b"MM" => false,
        _ => return None,
    };
    let int = |at: usize, n: usize| -> Option<u64> {
        let b = bytes.get(at..at.checked_add(n)?)?;
        Some(if little {
            b.iter().rev().fold(0, |v, &x| v << 8 | x as u64)
        } else {
            b.iter().fold(0, |v, &x| v << 8 | x as u64)
        })
    };
    let big = int(2, 2)? == 43;
    // Where the directory is, how many entries it has, and how long each
    // is, classic or big. Each says at its end where the next is.
    let (mut first, entry, head, long) = if big {
        (int(8, 8)?, 20, 8, 8)
    } else {
        (int(4, 4)?, 12, 2, 4)
    };
    for _ in 0..nth {
        let at = usize::try_from(first).ok()?;
        let entries = usize::try_from(int(at, head)?).ok()?;
        first = int(
            at.checked_add(head)?
                .checked_add(entries.checked_mul(entry)?)?,
            long,
        )?;
    }
    let first = usize::try_from(first).ok()?;
    let count = int(first, head)?;
    let value_at = if big { 12 } else { 8 };
    // Each tag asked about: where its value sits in its entry, its type,
    // the value — only a SHORT or LONG held in the entry — and where its
    // count is and what it says.
    struct Entry {
        value_at: usize,
        kind: u64,
        value: u64,
        count_at: usize,
        count: u64,
    }
    let mut found: [Option<Entry>; 7] = Default::default();
    const TAGS: [u64; 7] = [256, 258, 262, 277, 322, 284, 317];
    for i in 0..usize::try_from(count).ok()?.min(4096) {
        let at = first + head + i * entry;
        let tag = int(at, 2)?;
        if let Some(k) = TAGS.iter().position(|&t| t == tag) {
            let kind = int(at + 2, 2)?;
            let n = int(at + 4, if big { 8 } else { 4 })?;
            let width = match kind {
                3 => 2,
                4 => 4,
                _ => return None,
            };
            // Bits a sample may be given once a sample (grey and its
            // alpha: two SHORTs, still in the entry); everything else once.
            if n != 1 && !(tag == 258 && n == 2 && kind == 3) {
                return None;
            }
            found[k] = Some(Entry {
                value_at: at + value_at,
                kind,
                value: int(at + value_at, width)?,
                count_at: at + 4,
                count: n,
            });
        }
    }
    let [width, bits, photometric, samples, tiled, planar, predictor] = found;
    let width = width?;
    let bits_value = bits.as_ref().map_or(1, |b| b.value);
    let photometric = photometric?;
    let samples_n = samples.as_ref().map_or(1, |s| s.value);
    if !matches!(photometric.value, 0 | 1 | 3) {
        return None;
    }
    let palette = photometric.value == 3;
    let narrow = samples_n == 1 && matches!(bits_value, 1 | 2 | 4);
    // Grey with an alpha beside it, which the crate has no colour type for
    // either: read as plain grey twice as wide, the two interleaved. Not
    // where the samples are in planes of their own, or each differs from
    // the one before (a predictor), or tiles count pixels across.
    let with_alpha = samples_n == 2
        && !palette
        && matches!(bits_value, 8 | 16)
        && planar.as_ref().is_none_or(|p| p.value == 1)
        && predictor.as_ref().is_none_or(|p| matches!(p.value, 1 | 2))
        && tiled.is_none();
    // Each sample the difference from the one before it of its own kind:
    // read as one kind twice as wide, the crate would take the difference
    // from the wrong one, so it is told there is none and it is undone
    // here (`PlainGrey::differenced`).
    let differenced = with_alpha && predictor.as_ref().is_some_and(|p| p.value == 2);
    if samples_n != 1 && !with_alpha {
        return None;
    }
    if !(narrow || with_alpha || palette && matches!(bits_value, 1 | 2 | 4 | 8 | 16)) {
        return None;
    }
    // A tile is a number of pixels across, which a narrower sample does
    // not keep; tiled narrow pictures are left to the decoder.
    if narrow && tiled.is_some() {
        return None;
    }
    let mut copy = bytes.to_vec();
    let mut put = |at: usize, n: usize, v: u64| {
        for i in 0..n {
            let shift = if little { 8 * i } else { 8 * (n - 1 - i) };
            copy[at + i] = (v >> shift) as u8;
        }
    };
    let size = |kind: u64| if kind == 3 { 2 } else { 4 };
    put(photometric.value_at, 2, 1);
    if narrow {
        // A file that does not say how many bits a sample takes means one,
        // the format's own default (Pillow writes a black-and-white TIFF
        // so). The reader takes no word to mean eight, which is what it
        // is to be told here anyway.
        if let Some(b) = bits.as_ref() {
            put(b.value_at, 2, 8);
        }
        put(
            width.value_at,
            size(width.kind),
            (width.value * bits_value).div_ceil(8),
        );
    }
    if with_alpha {
        let s = samples?;
        put(s.value_at, size(s.kind), 1);
        put(width.value_at, size(width.kind), width.value * 2);
        if let Some(b) = bits.filter(|b| b.count == 2) {
            put(b.count_at, if big { 8 } else { 4 }, 1);
        }
        if let Some(p) = predictor.filter(|_| differenced) {
            put(p.value_at, size(p.kind), 1);
        }
    }
    Some(PlainGrey {
        bytes: copy,
        bits: bits_value as u8,
        palette,
        alpha: with_alpha,
        differenced,
        white_is_zero: photometric.value == 0 && !palette,
    })
}

/// Samples narrower than a byte, packed along each row (a row starts on a
/// byte), spread out one to a sample, unscaled: a palette's are indices,
/// and the caller scales anything else to 0..=255.
fn unpack(packed: &[u8], width: usize, height: usize, channels: usize, bits: u8) -> Vec<u16> {
    let bits = bits as usize;
    let per_row = width * channels;
    let row_bytes = (per_row * bits).div_ceil(8);
    let top = (1u32 << bits) - 1;
    let mut out = Vec::with_capacity(per_row * height);
    for y in 0..height {
        let row =
            &packed[(y * row_bytes).min(packed.len())..((y + 1) * row_bytes).min(packed.len())];
        for i in 0..per_row {
            let bit = i * bits;
            let byte = row.get(bit / 8).copied().unwrap_or(0);
            let v = (byte >> (8 - bits - bit % 8)) as u32 & top;
            out.push(v as u16);
        }
    }
    out
}

/// A floating-point sample is light, 0..=1, encoded here for the screen.
fn float_to_srgb8(x: f64) -> u16 {
    (chitrakar_color::linear_to_srgb(x.clamp(0.0, 1.0) as f32) * 255.0).round() as u16
}

/// A float sample as eight bits: colour on the screen's curve, coverage
/// as it is.
/// A float file's samples, each as 0..=255: its colours on the screen's
/// curve and its alpha as coverage. Premultiplied, the colour is taken
/// off the alpha first, in light, where it was multiplied.
/// Float samples as the editor's, a pixel at a time: the whole picture
/// widened to double precision first was a copy twice its size, past what
/// the engine can hold in one piece for a float TIFF of seventy megapixels,
/// and the engine stopped.
fn float_samples<T: Copy + Into<f64>>(
    v: &[T],
    channels: usize,
    alpha: Option<usize>,
    premultiplied: bool,
) -> Vec<u16> {
    let channels = channels.max(1);
    let mut out = Vec::with_capacity(v.len());
    let mut px = vec![0f64; channels];
    for chunk in v.chunks(channels) {
        for (to, from) in px.iter_mut().zip(chunk) {
            *to = (*from).into();
        }
        let px = &mut px[..chunk.len()];
        if let (Some(at), true) = (alpha, premultiplied) {
            let a = px.get(at).copied().unwrap_or(1.0);
            if a.is_finite() && a > 0.0 && a < 1.0 {
                for (i, c) in px.iter_mut().enumerate() {
                    if i != at {
                        *c /= a;
                    }
                }
            }
        }
        out.extend(
            px.iter()
                .enumerate()
                .map(|(i, x)| float_sample(*x, alpha == Some(i))),
        );
    }
    out
}

fn float_sample(x: f64, coverage: bool) -> u16 {
    if coverage {
        (if x.is_finite() {
            x.clamp(0.0, 1.0)
        } else {
            0.0
        } * 255.0)
            .round() as u16
    } else {
        float_to_srgb8(if x.is_finite() { x } else { 0.0 })
    }
}

fn ycbcr(y: u16, cb: u16, cr: u16) -> [u8; 4] {
    let (y, cb, cr) = (y as f32, cb as f32 - 128.0, cr as f32 - 128.0);
    let c = |v: f32| v.round().clamp(0.0, 255.0) as u8;
    [
        c(y + 1.402 * cr),
        c(y - 0.344_136 * cb - 0.714_136 * cr),
        c(y + 1.772 * cb),
        255,
    ]
}

#[cfg(test)]
mod tests {
    /// A picture that says it is a smaller copy of another is passed over
    /// for the one it is a copy of, and is the picture where it is alone.
    #[test]
    fn a_thumbnail_before_the_picture_is_passed_over() {
        use tiff::encoder::{colortype::Gray8, TiffEncoder};
        let write = |sizes: &[(u32, u32, bool)]| {
            let mut out = Cursor::new(Vec::new());
            let mut enc = TiffEncoder::new(&mut out).unwrap();
            for &(w, h, small) in sizes {
                let mut img = enc.new_image::<Gray8>(w, h).unwrap();
                img.encoder()
                    .write_tag(Tag::NewSubfileType, u32::from(small))
                    .unwrap();
                img.write_data(&vec![90u8; (w * h) as usize]).unwrap();
            }
            out.into_inner()
        };
        let size = |bytes: &[u8]| {
            let got = decode_tiff(bytes).unwrap();
            (got.width, got.height)
        };
        assert_eq!(size(&write(&[(4, 3, true), (16, 12, false)])), (16, 12));
        assert_eq!(size(&write(&[(16, 12, false), (4, 3, true)])), (16, 12));
        assert_eq!(size(&write(&[(4, 3, true)])), (4, 3));
    }

    type Written<'a> = (&'a [(u16, u32)], &'a [u8]);

    /// A TIFF of pictures one after another, each its tags (all held in
    /// their entries) and its one strip.
    fn written(pictures: &[Written]) -> Vec<u8> {
        let mut b = b"II\x2a\0\x08\0\0\0".to_vec();
        for (k, (tags, strip)) in pictures.iter().enumerate() {
            let mut tags: Vec<(u16, u32)> = tags.to_vec();
            let data_at = b.len() + 2 + (tags.len() + 2) * 12 + 4;
            tags.push((273, data_at as u32));
            tags.push((279, strip.len() as u32));
            tags.sort();
            b.extend_from_slice(&(tags.len() as u16).to_le_bytes());
            for (tag, value) in &tags {
                b.extend_from_slice(&tag.to_le_bytes());
                b.extend_from_slice(&4u16.to_le_bytes());
                b.extend_from_slice(&1u32.to_le_bytes());
                b.extend_from_slice(&value.to_le_bytes());
            }
            let last = k + 1 == pictures.len();
            let next = if last { 0 } else { data_at + strip.len() };
            b.extend_from_slice(&(next as u32).to_le_bytes());
            b.extend_from_slice(strip);
        }
        b
    }

    /// The picture after its thumbnail is read as what it is, and not as
    /// what the thumbnail is: a scan of one bit, or grey behind one.
    #[test]
    fn a_picture_after_its_thumbnail_is_read_as_its_own_kind() {
        let bits: &[(u16, u32)] = &[
            (254, 0),
            (256, 16),
            (257, 2),
            (258, 1),
            (259, 1),
            (262, 1),
            (277, 1),
            (278, 2),
        ];
        let grey: &[(u16, u32)] = &[
            (254, 0),
            (256, 2),
            (257, 2),
            (258, 8),
            (259, 1),
            (262, 1),
            (277, 1),
            (278, 2),
        ];
        let small = |tags: &[(u16, u32)]| -> Vec<(u16, u32)> {
            tags.iter()
                .map(|&(t, v)| (t, if t == 254 { 1 } else { v }))
                .collect()
        };
        let data: &[u8] = &[0xFF, 0x00, 0x20, 0xE0];
        for kind in [bits, grey] {
            let alone = decode_tiff(&written(&[(kind, data)])).unwrap();
            for thumb in [bits, grey] {
                let small = small(thumb);
                let got = decode_tiff(&written(&[(&small, &[1, 2, 3, 4]), (kind, data)])).unwrap();
                assert_eq!((got.width, got.height), (alone.width, alone.height));
                assert_eq!(got.rgba8, alone.rgba8);
            }
        }
    }

    /// A JPEG inside that says it is far larger than the picture is refused
    /// in words, before room is made for it.
    #[test]
    fn a_jpeg_inside_that_lies_about_its_size_is_refused() {
        let mut jpeg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new(&mut jpeg)
            .encode(&[120u8; 16 * 16], 16, 16, image::ExtendedColorType::L8)
            .unwrap();
        let tags: &[(u16, u32)] = &[
            (256, 16),
            (257, 16),
            (258, 8),
            (259, 7),
            (262, 1),
            (277, 1),
            (278, 16),
        ];
        assert_eq!(decode_tiff(&written(&[(tags, &jpeg)])).unwrap().width, 16);
        // Nor does a tile as large as that have room made for it, said by the
        // file as well.
        let tiled: &[(u16, u32)] = &[
            (256, 16),
            (257, 16),
            (258, 8),
            (259, 7),
            (262, 1),
            (277, 1),
            (322, 65520),
            (323, 65520),
        ];
        assert!(decode_tiff(&written(&[(tiled, &jpeg)]))
            .err()
            .is_some_and(|e| e.to_string().contains("far larger")));
        let at = jpeg
            .windows(2)
            .position(|w| w == [0xff, 0xc0])
            .expect("its frame");
        jpeg[at + 5..at + 9].copy_from_slice(&[0x75, 0x30, 0x75, 0x30]);
        let said = decode_tiff(&written(&[(tags, &jpeg)]))
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default();
        assert!(said.contains("larger than the picture"), "{said}");
    }

    /// A black-and-white TIFF that does not say how many bits a sample
    /// takes — Pillow writes them so — means one, the format's default.
    /// It was refused as damaged.
    #[test]
    fn a_one_bit_tiff_that_does_not_say_so_opens() {
        // Sixteen wide, two tall: the first row white then black, the
        // second the other way.
        let pixels = [0xFFu8, 0x00, 0x00, 0xFF];
        let entries: [(u16, u16, u32, u32); 8] = [
            (256, 3, 1, 16), // width
            (257, 3, 1, 2),  // height
            (259, 3, 1, 1),  // no compression
            (262, 3, 1, 1),  // black is zero
            (273, 4, 1, 0),  // where the strip is, filled in below
            (277, 3, 1, 1),  // one sample
            (278, 3, 1, 2),  // rows a strip
            (279, 4, 1, 4),  // the strip's bytes
        ];
        let ifd_at = 8u32;
        let data_at = ifd_at + 2 + entries.len() as u32 * 12 + 4;
        let mut b = Vec::new();
        b.extend_from_slice(b"II");
        b.extend_from_slice(&42u16.to_le_bytes());
        b.extend_from_slice(&ifd_at.to_le_bytes());
        b.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        for (tag, kind, count, value) in entries {
            let value = if tag == 273 { data_at } else { value };
            b.extend_from_slice(&tag.to_le_bytes());
            b.extend_from_slice(&kind.to_le_bytes());
            b.extend_from_slice(&count.to_le_bytes());
            if kind == 3 {
                b.extend_from_slice(&(value as u16).to_le_bytes());
                b.extend_from_slice(&[0, 0]);
            } else {
                b.extend_from_slice(&value.to_le_bytes());
            }
        }
        b.extend_from_slice(&0u32.to_le_bytes());
        b.extend_from_slice(&pixels);
        let img = decode_tiff(&b).unwrap();
        assert_eq!((img.width, img.height), (16, 2));
        let at = |x: usize, y: usize| img.rgba8[(y * 16 + x) * 4];
        assert_eq!((at(0, 0), at(15, 0), at(0, 1), at(15, 1)), (255, 0, 0, 255));
    }

    use super::*;
    use tiff::encoder::{colortype, TiffEncoder};

    fn write<C: colortype::ColorType>(w: u32, h: u32, data: &[C::Inner]) -> Vec<u8>
    where
        [C::Inner]: tiff::encoder::TiffValue,
    {
        let mut out = Cursor::new(Vec::new());
        TiffEncoder::new(&mut out)
            .unwrap()
            .write_image::<C>(w, h, data)
            .unwrap();
        out.into_inner()
    }

    #[test]
    fn an_rgb_tiff_reads_as_its_pixels() {
        let bytes = write::<colortype::RGB8>(2, 1, &[255, 0, 0, 10, 20, 30]);
        assert!(is_tiff(&bytes));
        let img = crate::decode(&bytes).unwrap();
        assert_eq!((img.width, img.height), (2, 1));
        assert_eq!(img.rgba8, vec![255, 0, 0, 255, 10, 20, 30, 255]);
    }

    #[test]
    fn bits_stored_last_first_are_turned_round() {
        let mut out = Cursor::new(Vec::new());
        let mut enc = TiffEncoder::new(&mut out).unwrap();
        let mut img = enc.new_image::<colortype::Gray8>(2, 1).unwrap();
        img.encoder().write_tag(Tag::FillOrder, 2u16).unwrap();
        img.write_data(&[0b0000_0001, 0b1100_0000]).unwrap();
        let img = crate::decode(&out.into_inner()).unwrap();
        assert_eq!((img.rgba8[0], img.rgba8[4]), (0b1000_0000, 0b0000_0011));
    }

    /// A TIFF from a camera turned on its side says so in its
    /// Orientation tag, and comes in turned: 6 is a quarter turn
    /// clockwise, so the left column is the top row.
    #[test]
    fn a_tiff_turned_on_its_side_comes_in_upright() {
        let mut out = Cursor::new(Vec::new());
        let mut enc = TiffEncoder::new(&mut out).unwrap();
        let mut img = enc.new_image::<colortype::RGB8>(2, 1).unwrap();
        img.encoder().write_tag(Tag::Orientation, 6u16).unwrap();
        img.write_data(&[255, 0, 0, 0, 0, 255]).unwrap();
        let img = crate::decode(&out.into_inner()).unwrap();
        assert_eq!((img.width, img.height), (1, 2));
        assert_eq!(img.rgba8, vec![255, 0, 0, 255, 0, 0, 255, 255]);
    }

    #[test]
    fn sixteen_bits_round_to_eight() {
        let bytes = write::<colortype::RGBA16>(1, 1, &[65535, 32896, 0, 65535]);
        let img = crate::decode(&bytes).unwrap();
        assert_eq!(img.rgba8, vec![255, 128, 0, 255]);
    }

    #[test]
    fn grey_reads_as_grey() {
        let bytes = write::<colortype::Gray8>(3, 1, &[0, 128, 255]);
        let img = crate::decode(&bytes).unwrap();
        assert_eq!(
            img.rgba8,
            vec![0, 0, 0, 255, 128, 128, 128, 255, 255, 255, 255, 255]
        );
    }

    #[test]
    fn cmyk_without_a_profile_is_the_plain_subtraction() {
        // Pure cyan, and black at half.
        let bytes = write::<colortype::CMYK8>(2, 1, &[255, 0, 0, 0, 0, 0, 0, 128]);
        let img = crate::decode(&bytes).unwrap();
        assert_eq!(&img.rgba8[..4], &[0, 255, 255, 255]);
        assert_eq!(&img.rgba8[4..], &[127, 127, 127, 255]);
    }

    #[test]
    fn the_engines_own_cmyk_tiff_comes_back_in_through_its_profile() {
        // Only with a real press profile, as the export's own tests are.
        let Ok(path) = std::env::var("CHITRAKAR_TEST_CMYK_ICC") else {
            return;
        };
        let icc = std::fs::read(path).unwrap();
        let cms = chitrakar_color::cms::CmykCms::new(&icc).unwrap();
        let mut bytes = Vec::new();
        {
            let mut out = Cursor::new(&mut bytes);
            let mut enc = TiffEncoder::new(&mut out).unwrap();
            let mut img = enc.new_image::<colortype::CMYK8>(1, 1).unwrap();
            img.encoder()
                .write_tag(Tag::Unknown(34675), &icc[..])
                .unwrap();
            img.write_data(&[255, 0, 0, 0]).unwrap();
        }
        let got = crate::decode(&bytes).unwrap();
        let want = cms.to_working(1.0, 0.0, 0.0, 0.0, 1.0);
        let srgb = |v: f32| (chitrakar_color::linear_to_srgb(v) * 255.0).round() as u8;
        assert_eq!(&got.rgba8[..3], &[srgb(want.r), srgb(want.g), srgb(want.b)]);
        // And not the plain subtraction: a press's cyan is not (0, 255, 255).
        assert_ne!(&got.rgba8[..3], &[0, 255, 255]);
    }

    /// A float picture's profile still says its primaries: a linear
    /// ProPhoto 32-bit picture came in as though it were sRGB. Display P3
    /// has sRGB's curve, so its light on the screen's curve and then
    /// through P3 is what P3's own transform makes of the same values.
    #[test]
    fn a_floating_point_picture_keeps_its_profiles_primaries() {
        let p3 = chitrakar_color::cms::display_p3_profile_bytes();
        let light = [0.05f32, 0.5, 0.2];
        let mut bytes = Vec::new();
        {
            let mut out = Cursor::new(&mut bytes);
            let mut enc = TiffEncoder::new(&mut out).unwrap();
            let mut img = enc.new_image::<colortype::RGB32Float>(1, 1).unwrap();
            img.encoder()
                .write_tag(Tag::Unknown(34675), &p3[..])
                .unwrap();
            img.write_data(&light).unwrap();
        }
        let got = crate::decode(&bytes).unwrap();
        let srgb = |v: f32| (chitrakar_color::linear_to_srgb(v) * 255.0).round() as u8;
        let mut want = [srgb(light[0]), srgb(light[1]), srgb(light[2]), 255];
        assert!(chitrakar_color::cms::normalize_rgba8_to_srgb(
            &p3, &mut want
        ));
        assert_eq!(&got.rgba8[..3], &want[..3]);
        assert_ne!(
            &got.rgba8[..3],
            &[srgb(light[0]), srgb(light[1]), srgb(light[2])]
        );
    }

    #[test]
    fn a_floating_point_alpha_is_coverage_not_a_colour() {
        // Linear half grey at half coverage: the grey goes through the
        // screen's curve (188), the coverage does not (128).
        let mut out = Cursor::new(Vec::new());
        let mut tiff = TiffEncoder::new(&mut out).unwrap();
        tiff.write_image::<colortype::RGBA32Float>(1, 1, &[0.5, 0.5, 0.5, 0.5])
            .unwrap();
        let img = crate::decode(&out.into_inner()).unwrap();
        assert_eq!(&img.rgba8[..3], &[188, 188, 188]);
        assert_eq!(img.rgba8[3], 128);
    }

    #[test]
    fn a_premultiplied_floating_point_colour_is_taken_off_its_alpha_in_light() {
        // Linear 0.2 at half coverage, premultiplied: 0.1 stored. It is
        // the same colour as 0.2 straight, 124 on the screen's curve;
        // taken off its alpha after the curve, it was 177.
        let mut out = Cursor::new(Vec::new());
        let mut tiff = TiffEncoder::new(&mut out).unwrap();
        let mut img = tiff.new_image::<colortype::RGBA32Float>(1, 1).unwrap();
        img.encoder().write_tag(Tag::ExtraSamples, 1u16).unwrap();
        img.write_data(&[0.1, 0.1, 0.1, 0.5]).unwrap();
        let got = crate::decode(&out.into_inner()).unwrap();
        let want = (chitrakar_color::linear_to_srgb(0.2) * 255.0).round() as u8;
        assert!(
            (got.rgba8[0] as i32 - want as i32).abs() <= 1,
            "{} vs {want}",
            got.rgba8[0]
        );
        assert_eq!(got.rgba8[3], 128);
    }

    #[test]
    fn narrow_samples_spread_out_along_each_row() {
        // Two rows of three one-bit samples, each row starting on a byte.
        assert_eq!(
            unpack(&[0b1010_0000, 0b0110_0000], 3, 2, 1, 1),
            vec![1, 0, 1, 0, 1, 1]
        );
    }

    #[test]
    fn a_palette_tiff_reads_through_its_palette() {
        // Four pixels indexing a palette of 256 (16-bit per channel, all
        // reds, then all greens, then all blues): index 0 is black, 1 is
        // pure red, 2 pure green, 3 a mid grey.
        let mut map = vec![0u16; 768];
        for (i, rgb) in [[0, 0, 0], [255, 0, 0], [0, 255, 0], [128, 128, 128]]
            .iter()
            .enumerate()
        {
            for c in 0..3 {
                map[c * 256 + i] = rgb[c] * 257;
            }
        }
        let mut out = Cursor::new(Vec::new());
        let mut tiff = TiffEncoder::new(&mut out).unwrap();
        let mut img = tiff.new_image::<colortype::Gray8>(2, 2).unwrap();
        img.encoder()
            .write_tag(Tag::PhotometricInterpretation, 3u16)
            .unwrap();
        img.encoder().write_tag(Tag::ColorMap, &map[..]).unwrap();
        img.write_data(&[0u8, 1, 2, 3]).unwrap();
        let bytes = out.into_inner();
        // The crate alone refuses it, which is why it goes through grey.
        assert!(Decoder::new(Cursor::new(&bytes[..]))
            .unwrap()
            .colortype()
            .is_err());
        let got = decode_tiff(&bytes).expect("a palette TIFF reads");
        assert_eq!(
            got.rgba8,
            [0, 0, 0, 255, 255, 0, 0, 255, 0, 255, 0, 255, 128, 128, 128, 255]
        );
    }

    /// A TIFF of samples narrower than a byte: written as 8-bit grey of
    /// as many columns as a row has bytes, then its directory set to say
    /// what the bytes are.
    fn narrow(
        width: u32,
        rows: &[&[u8]],
        bits: u16,
        photometric: u16,
        map: Option<&[u16]>,
    ) -> Vec<u8> {
        let row_bytes = rows[0].len() as u32;
        let mut out = Cursor::new(Vec::new());
        let mut tiff = TiffEncoder::new(&mut out).unwrap();
        let mut img = tiff
            .new_image::<colortype::Gray8>(row_bytes, rows.len() as u32)
            .unwrap();
        img.encoder().write_tag(Tag::ImageWidth, width).unwrap();
        img.encoder().write_tag(Tag::BitsPerSample, bits).unwrap();
        img.encoder()
            .write_tag(Tag::PhotometricInterpretation, photometric)
            .unwrap();
        if let Some(map) = map {
            img.encoder().write_tag(Tag::ColorMap, map).unwrap();
        }
        img.write_data(&rows.concat()).unwrap();
        out.into_inner()
    }

    #[test]
    fn narrow_samples_read_whole() {
        // One bit, black is zero: 1 0 1 across ten pixels a row, so a
        // row runs into a second byte.
        let bytes = narrow(
            10,
            &[&[0b1010_1010, 0b1000_0000], &[0b0101_0101, 0b0100_0000]],
            1,
            1,
            None,
        );
        let got = decode_tiff(&bytes).expect("a one-bit TIFF reads");
        let grey: Vec<u8> = got.rgba8.chunks(4).map(|p| p[0]).collect();
        assert_eq!(&grey[..10], &[255, 0, 255, 0, 255, 0, 255, 0, 255, 0]);
        assert_eq!(&grey[10..], &[0, 255, 0, 255, 0, 255, 0, 255, 0, 255]);
        // White is zero: the same bits the other way up.
        let bytes = narrow(10, &[&[0b1010_1010, 0b1000_0000]], 1, 0, None);
        let got = decode_tiff(&bytes).expect("a white-is-zero TIFF reads");
        assert_eq!(got.rgba8[..8], [0, 0, 0, 255, 255, 255, 255, 255]);
        // Four bits through a palette of sixteen.
        let mut map = vec![0u16; 48];
        map[3] = 65535; // red of index 3
        map[16 + 5] = 65535; // green of index 5
        let bytes = narrow(3, &[&[0x35, 0x00]], 4, 3, Some(&map));
        let got = decode_tiff(&bytes).expect("a four-bit palette TIFF reads");
        assert_eq!(got.rgba8, [255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 0, 255]);
        // One bit through a palette of two.
        let map = [0u16, 65535, 0, 0, 0, 65535];
        let bytes = narrow(4, &[&[0b0110_0000]], 1, 3, Some(&map));
        let got = decode_tiff(&bytes).expect("a one-bit palette TIFF reads");
        let px: Vec<&[u8]> = got.rgba8.chunks(4).collect();
        assert_eq!(
            px,
            [
                &[0, 0, 0, 255][..],
                &[255, 0, 255, 255],
                &[255, 0, 255, 255],
                &[0, 0, 0, 255]
            ]
        );
    }

    #[test]
    fn grey_with_alpha_reads_as_both() {
        // Two pixels of grey and coverage, interleaved: written as plain
        // grey of four columns, then said to be two of grey and alpha.
        for (photometric, grey) in [(1u16, [40u8, 200]), (0, [215, 55])] {
            let mut out = Cursor::new(Vec::new());
            let mut tiff = TiffEncoder::new(&mut out).unwrap();
            let mut img = tiff.new_image::<colortype::Gray8>(4, 1).unwrap();
            img.encoder().write_tag(Tag::ImageWidth, 2u32).unwrap();
            img.encoder().write_tag(Tag::SamplesPerPixel, 2u16).unwrap();
            img.encoder()
                .write_tag(Tag::BitsPerSample, &[8u16, 8][..])
                .unwrap();
            img.encoder().write_tag(Tag::ExtraSamples, 2u16).unwrap();
            img.encoder()
                .write_tag(Tag::PhotometricInterpretation, photometric)
                .unwrap();
            img.write_data(&[grey[0], 255, grey[1], 128]).unwrap();
            let bytes = out.into_inner();
            let got = decode_tiff(&bytes).expect("grey and alpha read");
            assert_eq!((got.width, got.height), (2, 1));
            assert_eq!(
                got.rgba8,
                [40, 40, 40, 255, 200, 200, 200, 128],
                "photometric {photometric}"
            );
        }
        // Differenced (Predictor 2): each sample less the one of its own
        // kind before it, grey from grey and alpha from alpha.
        let mut out = Cursor::new(Vec::new());
        let mut tiff = TiffEncoder::new(&mut out).unwrap();
        let mut img = tiff.new_image::<colortype::Gray8>(4, 1).unwrap();
        img.encoder().write_tag(Tag::ImageWidth, 2u32).unwrap();
        img.encoder().write_tag(Tag::SamplesPerPixel, 2u16).unwrap();
        img.encoder()
            .write_tag(Tag::BitsPerSample, &[8u16, 8][..])
            .unwrap();
        img.encoder().write_tag(Tag::ExtraSamples, 2u16).unwrap();
        img.encoder().write_tag(Tag::Predictor, 2u16).unwrap();
        img.write_data(&[40, 255, 160, 129]).unwrap();
        let got = decode_tiff(&out.into_inner()).expect("differenced grey and alpha read");
        assert_eq!(got.rgba8, [40, 40, 40, 255, 200, 200, 200, 128]);
    }

    /// A fourth sample marked "unspecified" (ExtraSamples 0) is a saved
    /// selection, as Photoshop writes one, not transparency: the picture
    /// comes in whole, where everything outside the selection was cut.
    #[test]
    fn an_unspecified_extra_sample_is_not_transparency() {
        let mut out = Cursor::new(Vec::new());
        let mut tiff = TiffEncoder::new(&mut out).unwrap();
        let mut img = tiff.new_image::<colortype::RGBA8>(2, 1).unwrap();
        img.encoder().write_tag(Tag::ExtraSamples, 0u16).unwrap();
        img.write_data(&[220, 30, 30, 255, 30, 30, 220, 0]).unwrap();
        let got = decode_tiff(&out.into_inner()).expect("read");
        assert_eq!(got.rgba8, [220, 30, 30, 255, 30, 30, 220, 255]);
    }

    #[test]
    fn garbage_that_starts_like_a_tiff_is_refused_not_panicked_over() {
        let mut bytes = b"II*\0".to_vec();
        bytes.extend_from_slice(&[0xff; 32]);
        assert!(crate::decode(&bytes).is_err());
    }

    /// The pages of a TIFF are counted, smaller copies and masks aside.
    #[test]
    fn a_tiffs_pages_are_counted() {
        let made = |kinds: &[u32]| {
            let mut out = Cursor::new(Vec::new());
            let mut enc = tiff::encoder::TiffEncoder::new(&mut out).unwrap();
            for kind in kinds {
                let mut one = enc
                    .new_image::<tiff::encoder::colortype::Gray8>(4, 4)
                    .unwrap();
                one.encoder().write_tag(Tag::NewSubfileType, *kind).unwrap();
                one.write_data(&[128; 16]).unwrap();
            }
            out.into_inner()
        };
        assert_eq!(super::tiff_pages(&made(&[0])), 1);
        assert_eq!(super::tiff_pages(&made(&[2, 2, 2])), 3);
        assert_eq!(super::tiff_pages(&made(&[1, 0, 4])), 1);
        assert_eq!(super::tiff_pages(b"not one"), 0);
    }
}
