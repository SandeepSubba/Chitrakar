//! Reading a camera's raw file to the sensor's values, in a module of its
//! own. `rawler` reads the file; what comes out is the mosaic packed in
//! the form `chitrakar_codecs::raw::unpack` takes, for the engine to
//! develop. Developing is the engine's (`develop.rs`); this is only the
//! reading, which is the heavy and the fragile half: a megabyte of
//! decoders for every camera there is, and a reader that relies on
//! catching its own panics, which WebAssembly cannot do. So in the
//! browser it is fetched only when a raw file is opened, and runs in a
//! worker, where a damaged file can bring down nothing but the worker.
//!
//! In the browser it is built for WASI (`wasm32-wasip1`) rather than
//! with wasm-bindgen, and the worker (`app/src/rawWorker.ts`) gives it
//! the handful of host functions it asks for; see `mod wasi`.
//!
//! The packed form, little-endian: `CKRW`, a version (1), then width,
//! height, samples a site, orientation (u32 each); black, white, white
//! balance (four f32 each); the XYZ-to-camera matrix (twelve f32); the
//! crop (top, right, bottom, left, u32 each); the filter's colour at each
//! site of the 48 by 48 square from the sensor's corner (a byte each,
//! which every pattern repeats within); whether the samples are whole
//! numbers (0) or floats (1); and the samples, u16 or f32. Version 2
//! goes on with the lens corrections the file
//! carries: a count `n` (u32, nought for none), then `n` radii from the
//! middle as fractions of the half-diagonal, and at each the distortion
//! (per cent), red's and blue's scale against green (fractions), and the
//! light that reaches there (per cent of the middle's), `5n` f32 in all.
//! Version 3 goes on with what a DNG says should be done to it: where the
//! photograph's crop starts inside the DNG's active area, and that area's
//! width and height (four u32), then opcode list 2 and opcode list 3 as
//! the file has them, each a length (u32) and its bytes. Version 4 goes
//! on with how the photograph was taken, for finding its lens among lens
//! profiles: the camera's make and model and the lens's make and model,
//! each a length (u32) and UTF-8, then the focal length (mm), f-number
//! and distance focused at (m) as f32, each nought where not said.
//! Version 5 goes on with the rest of how it was taken, for a JPEG made
//! from it to carry: the shutter in seconds as a fraction (two u32), the
//! ISO (u32), the exposure compensation in stops as a fraction (two
//! i32), each nought where not said, and when it was taken as EXIF
//! writes it (a length, u32, and its bytes).

use rawler::rawimage::{RawImageData, RawPhotometricInterpretation};

/// The side of the square the filter's pattern is written for.
pub const PATTERN: usize = 48;

/// Read a raw file and pack its mosaic.
pub fn read(bytes: &[u8]) -> Result<Vec<u8>, String> {
    let alone = raw_picture_alone(bytes);
    let bytes = alone.as_deref().unwrap_or(bytes);
    beyond_reading(bytes)?;
    let linear = grey_as_linear(bytes);
    let bytes = linear.as_deref().unwrap_or(bytes);
    let source = rawler::rawsource::RawSource::new_from_slice(bytes);
    let mut raw = rawler::decode(&source, &rawler::decoders::RawDecodeParams::default())
        .map_err(|e| format!("camera raw: {e}"))?;
    correct(&mut raw, bytes);
    misread(&raw)?;
    let (list2, list3) = dng_opcodes(bytes);
    let active = raw.active_area.unwrap_or(rawler::imgop::Rect::new(
        rawler::imgop::Point::new(0, 0),
        rawler::imgop::Dim2::new(raw.width, raw.height),
    ));
    let kept = raw.crop_area.unwrap_or(active);
    let mut extras = Extras {
        lens: fuji_lens(bytes),
        frame: [
            kept.p.x.saturating_sub(active.p.x) as u32,
            kept.p.y.saturating_sub(active.p.y) as u32,
            active.d.w as u32,
            active.d.h as u32,
        ],
        list2,
        list3,
        shot: Shot::default(),
    };
    // The camera's colours from XYZ, measured under daylight where the file
    // (or rawler's tables) has it, otherwise under whatever light it was;
    // none at all for a camera nobody measured.
    let mut xyz_to_cam = [0f32; 12];
    // A DNG (or rawler's tables) may give two matrices, measured under
    // two lights; the DNG specification develops with them blended by
    // the light the photograph was taken under (`as_shot_matrix`). One
    // alone is used as it is. (rawler keeps them in a hash map, and
    // taking "whichever comes first" had a Xiaomi's daylight and
    // tungsten matrices swap from one run to the next.)
    // A matrix with a number in it that is no number (an entry n/0 or
    // 0/0) is as good as none: kept, it developed a black photograph.
    // Nor is one of noughts, which takes every colour to black.
    raw.color_matrix.retain(|_, m| {
        !m.is_empty() && m.iter().all(|v| v.is_finite()) && m.iter().any(|v| *v != 0.0)
    });
    let blended = as_shot_matrix(&raw.color_matrix, &raw.wb_coeffs);
    let matrix = blended.as_ref().or_else(|| {
        raw.color_matrix
            .iter()
            .min_by(|a, b| {
                let off = |i: &rawler::imgop::xyz::Illuminant| (kelvin_of(i) / 6504.0).ln().abs();
                off(a.0)
                    .total_cmp(&off(b.0))
                    .then((*a.0 as u16).cmp(&(*b.0 as u16)))
            })
            .map(|(_, m)| m)
    });
    if let Some(m) = matrix {
        for (slot, v) in xyz_to_cam.iter_mut().zip(m.iter()) {
            *slot = *v;
        }
    }
    if raw.wb_coeffs[..3]
        .iter()
        .any(|v| !v.is_finite() || *v <= 0.0)
    {
        if let Some(wb) = daylight(&xyz_to_cam) {
            raw.wb_coeffs = wb;
        }
    }
    let (filter, unusual) = match &raw.photometric {
        RawPhotometricInterpretation::Cfa(c) => (Some(c.cfa.clone()), !c.cfa.is_rgb()),
        _ => (None, false),
    };
    use rawler::Orientation as O;
    // rawler's decoder says "upright" for every Fuji file, whichever way
    // the camera was held; its own reading of the file's EXIF has it
    // (6 or 8 for a photograph taken upright). Asked only when the
    // decoder has nothing better to say.
    let params = rawler::decoders::RawDecodeParams::default();
    let meta = rawler::get_decoder(&source)
        .and_then(|d| d.raw_metadata(&source, &params))
        .ok();
    let from_exif = || {
        meta.as_ref()
            .and_then(|m| m.exif.orientation)
            .filter(|o| (2..=8).contains(o))
            .map_or(1, u32::from)
    };
    extras.shot = shot_of(&raw, meta.as_ref());
    let orientation = match raw.orientation {
        O::HorizontalFlip => 2,
        O::Rotate180 => 3,
        O::VerticalFlip => 4,
        O::Transpose => 5,
        O::Rotate90 => 6,
        O::Transverse => 7,
        O::Rotate270 => 8,
        O::Normal | O::Unknown => from_exif(),
    };
    // A filter of four colours (cyan, magenta, yellow and green; or red,
    // green, blue and emerald) has no red, green and blue of its own to
    // balance, and Fuji's SuperCCD lays its sites out turned by 45
    // degrees: both are developed by rawler as far as three colours on
    // a square grid, and come here as a raw already RGB.
    if unusual || raw.fuji_rotation_width.is_some() {
        use rawler::imgop::develop::{Intermediate, ProcessingStep as S, RawDevelop};
        let steps: &[S] = if unusual {
            // As far as linear sRGB under the camera's balance.
            &[
                S::Rescale,
                S::Demosaic,
                S::CropActiveArea,
                S::WhiteBalance,
                S::Calibrate,
                S::CropDefault,
            ]
        } else {
            &[S::Rescale, S::Demosaic, S::FujiRotate]
        };
        let rgb = match RawDevelop::new_with(steps).develop_intermediate(&raw) {
            Ok(Intermediate::ThreeColor(rgb)) => rgb,
            Ok(_) => return Err("camera raw: this sensor's layout is not read".into()),
            Err(e) => return Err(format!("camera raw: {e}")),
        };
        let (w, h) = (rgb.width, rgb.height);
        let crops = if unusual {
            [0; 4]
        } else {
            crops_of(raw.crop_area, w, h)
        };
        let (wb, xyz_to_cam) = if unusual {
            ([1.0, 1.0, 1.0, f32::NAN], [0f32; 12])
        } else {
            (raw.wb_coeffs, xyz_to_cam)
        };
        let floats: Vec<f32> = rgb.data.iter().flatten().copied().collect();
        return Ok(pack(
            [w as u32, h as u32, 3, orientation],
            [[0.0; 4], [1.0; 4], wb],
            &xyz_to_cam,
            crops,
            |_, _| 0,
            Samples::Float(&floats),
            &{
                // Developed by rawler's own steps: what a DNG says of
                // its raw picture no longer applies to it.
                extras.list2.clear();
                extras.list3.clear();
                extras
            },
        ));
    }
    let color_at = |row: usize, col: usize| filter.as_ref().map_or(0, |c| c.color_at(row, col));
    // Black is given as a small pattern laid over the sensor, one level a
    // site of it; the develop takes one a colour.
    let mut black = [0f32; 4];
    let levels = &raw.blacklevel;
    // A level that is no number (a rational over nought) is no level:
    // taken as it was, it blacked out the photograph without a word.
    let level_of = |l: &rawler::formats::tiff::Rational| {
        let v = l.as_f32();
        if v.is_finite() && v >= 0.0 {
            v
        } else {
            0.0
        }
    };
    if let Some(first) = levels.levels.first() {
        black = [level_of(first); 4];
        let (pw, ph, cpp) = (levels.width.max(1), levels.height.max(1), levels.cpp.max(1));
        // Each colour's black the mean of its sites': the last of them,
        // two greens set apart came out as one. And a photograph already
        // in colour (a linear DNG, no mosaic) takes each of its samples'
        // own: only the first was read, and a red black under all three
        // laid a teal veil over every shadow.
        let (mut sum, mut n) = ([0f32; 4], [0u32; 4]);
        for row in 0..ph {
            for col in 0..pw {
                let at = (row * pw + col) * cpp;
                if filter.is_none() && cpp > 1 {
                    for sample in 0..cpp.min(4) {
                        if let Some(level) = levels.levels.get(at + sample) {
                            sum[sample] += level_of(level);
                            n[sample] += 1;
                        }
                    }
                } else if let Some(level) = levels.levels.get(at) {
                    let c = color_at(row, col).min(3);
                    sum[c] += level_of(level);
                    n[c] += 1;
                }
            }
        }
        for ((b, sum), n) in black.iter_mut().zip(sum).zip(n) {
            if n > 0 {
                *b = sum / n as f32;
            }
        }
    }
    let whites = &raw.whitelevel.0;
    let white = [0, 1, 2, 3].map(|i| *whites.get(i).or(whites.first()).unwrap_or(&65535) as f32);
    // A black at or past white is no black: it left nothing between them,
    // and the photograph developed black without a word.
    for (b, w) in black.iter_mut().zip(white) {
        if *b >= w {
            *b = 0.0;
        }
    }
    // The area worth keeping: the camera's crop, else its active area.
    let crops = crops_of(raw.crop_area.or(raw.active_area), raw.width, raw.height);
    let samples = match &raw.data {
        RawImageData::Integer(v) => Samples::Int(v),
        RawImageData::Float(v) => Samples::Float(v),
    };
    Ok(pack(
        [
            raw.width as u32,
            raw.height as u32,
            raw.cpp as u32,
            orientation,
        ],
        [black, white, raw.wb_coeffs],
        &xyz_to_cam,
        crops,
        color_at,
        samples,
        &extras,
    ))
}

/// What rawler 0.8 has wrong about particular cameras, put right the way
/// dcraw and LibRaw have it, each found by a sample from raw.pixls.us
/// developing with a cast that its own maker's software does not have.
fn correct(raw: &mut rawler::RawImage, bytes: &[u8]) {
    // Filters laid the other way from rawler's table. Olympus's E-10 is
    // RGGB where rawler says BGGR: leaves come out cyan and skin blue.
    // Kodak's EasyShare Z981, as rawler reads it, has its greens on the
    // other diagonal from the BGGR it is given (they average the same
    // there, and the other two do not), and GRBG is the one layout that
    // makes white roses white — one sample, so a second would be worth
    // having; the Z990 beside it is BGGR as rawler says.
    // A DNG of either says its own.
    let dng = is_dng(bytes);
    let filter = match (raw.clean_make.as_str(), raw.clean_model.as_str()) {
        _ if dng => None,
        ("Olympus", "E-10") => Some("RGGB"),
        ("Kodak", "EasyShare Z981") => Some("GRBG"),
        _ => None,
    };
    if let (Some(name), RawPhotometricInterpretation::Cfa(c)) = (filter, &mut raw.photometric) {
        c.cfa = rawler::CFA::new(name);
    }
    // A DNG says its filter's pattern from the corner of its active area,
    // and rawler carries it to the sensor's corner the wrong way about. The
    // same either way for a pattern that comes round every two sites, and
    // not for an X-Trans, which comes round every six: one whose area began
    // five rows down (an X-T3's, an X100V's) had red for blue.
    if let (true, Some(area), RawPhotometricInterpretation::Cfa(c)) =
        (dng, raw.active_area, &mut raw.photometric)
    {
        let (w, h) = (c.cfa.width.max(1), c.cfa.height.max(1));
        let back = |far: usize, round: usize| (round - 2 * far % round) % round;
        let (x, y) = (back(area.p.x, w), back(area.p.y, h));
        if (x, y) != (0, 0) {
            c.cfa = c.cfa.shift(x, y);
        }
    }
    if dng {
        read_as_dng(raw, bytes);
    }
    // A Kodak's balance as shot is one of a table of presets in the
    // file's own directory (0xFE00), and which one the camera used is
    // tag 0xFA0D; rawler reads another table altogether, and gets
    // anything from a blue cast to a red one sixty times over.
    if raw.make.to_ascii_uppercase().contains("KODAK") {
        if let Some(wb) = kodak_balance(bytes) {
            raw.wb_coeffs = wb;
        }
    }
    // A Canon's small and medium raws (sRAW, mRAW) take their black off
    // when they are turned from brightness and colour to red, green and
    // blue — their darkest sites are nought — and then rawler gives them
    // the full-size raw's black as well (2047 on a 7D, 1023 on a 40D),
    // which takes it off again: most of the blue there is, and a
    // yellow-green cast on every one tried (40D, 7D's mRAW and sRAW).
    if raw.cpp == 3 && raw.clean_make == "Canon" && raw.camera.mode.starts_with("sRaw") {
        raw.blacklevel = rawler::rawimage::BlackLevel::new(&[0u16; 3], 1, 1, 3);
    }
}

/// Whether a file is a DNG: a TIFF whose first directory says its version.
fn is_dng(bytes: &[u8]) -> bool {
    let little = match bytes.get(..4) {
        Some([b'I', b'I', 42, 0]) => true,
        Some([b'M', b'M', 0, 42]) => false,
        _ => return false,
    };
    let read = |at: usize, n: usize| -> Option<usize> {
        let b = bytes.get(at..at.checked_add(n)?)?;
        Some(b.iter().enumerate().fold(0usize, |v, (i, &x)| {
            let shift = if little { i } else { n - 1 - i } * 8;
            v | (x as usize) << shift
        }))
    };
    let Some(dir) = read(4, 4) else { return false };
    let entries = read(dir, 2).unwrap_or(0);
    (0..entries).any(|i| read(dir + 2 + 12 * i, 2) == Some(0xC612))
}

/// The balance a Kodak was set to, from its own directory: dcraw's
/// `wbtag`, the preset tags in the order tag 0xFA0D numbers them.
fn kodak_balance(bytes: &[u8]) -> Option<[f32; 4]> {
    const PRESETS: [Option<u16>; 7] = [
        Some(0xFA25),
        Some(0xFA28),
        Some(0xFA27),
        Some(0xFA29),
        None,
        None,
        Some(0xFA2A),
    ];
    let little = match bytes.get(..4)? {
        [b'I', b'I', 42, 0] => true,
        [b'M', b'M', 0, 42] => false,
        _ => return None,
    };
    let u16_at = |at: usize| {
        let b: [u8; 2] = bytes.get(at..at + 2)?.try_into().ok()?;
        Some(if little {
            u16::from_le_bytes(b)
        } else {
            u16::from_be_bytes(b)
        })
    };
    let u32_at = |at: usize| {
        let b: [u8; 4] = bytes.get(at..at + 4)?.try_into().ok()?;
        Some(if little {
            u32::from_le_bytes(b)
        } else {
            u32::from_be_bytes(b)
        })
    };
    // Each entry of a directory: its tag, type, count and where its
    // value is (in the entry when it fits in four bytes).
    let entries = |dir: usize| -> Option<Vec<(u16, u16, u32, usize)>> {
        let n = u16_at(dir)? as usize;
        (0..n.min(1024))
            .map(|i| {
                let e = dir + 2 + 12 * i;
                let (ty, count) = (u16_at(e + 2)?, u32_at(e + 4)?);
                let size = match ty {
                    1 | 2 | 6 | 7 => 1,
                    3 | 8 => 2,
                    4 | 9 | 11 | 13 => 4,
                    _ => 8,
                } * count as usize;
                let at = if size <= 4 {
                    e + 8
                } else {
                    u32_at(e + 8)? as usize
                };
                Some((u16_at(e)?, ty, count, at))
            })
            .collect()
    };
    let first = entries(u32_at(4)? as usize)?;
    let &(_, _, _, at) = first.iter().find(|e| e.0 == 0xFE00)?;
    let kodak = entries(u32_at(at)? as usize)?;
    let &(_, _, _, at) = kodak.iter().find(|e| e.0 == 0xFA0D)?;
    let preset = PRESETS.get(*bytes.get(at)? as usize).copied().flatten()?;
    let &(_, ty, count, at) = kodak.iter().find(|e| e.0 == preset)?;
    if ty != 4 || count != 3 {
        return None;
    }
    let [r, g, b] = [0, 4, 8].map(|o| u32_at(at + o).map_or(0.0, |v| v as f32));
    (r > 0.0 && g > 0.0 && b > 0.0).then(|| [r / g, 1.0, b / g, f32::NAN])
}

/// A Fuji's crop mode (maker note tag 0x104D: 1 full frame on a GFX,
/// 2 the sports finder, 4 the electronic shutter's 1.25 crop, 8 the
/// digital teleconverter), read from the EXIF of the JPEG the RAF holds
/// (the header's words at 84 and 88 say where): IFD0, its EXIF
/// directory, the maker note ("FUJIFILM", then the offset of its own
/// directory, little-endian, from the note's start).
fn fuji_crop_mode(bytes: &[u8]) -> Option<u16> {
    if bytes.get(..8)? != b"FUJIFILM" {
        return None;
    }
    let be32 =
        |at: usize| Some(u32::from_be_bytes(bytes.get(at..at + 4)?.try_into().ok()?) as usize);
    let (at, len) = (be32(84)?, be32(88)?);
    let jpeg = bytes.get(at..at.checked_add(len)?)?;
    let exif = jpeg
        .windows(6)
        .take(1 << 16)
        .position(|w| w == b"Exif\0\0")?
        + 6;
    let tiff = jpeg.get(exif..)?;
    let little = match tiff.get(..4)? {
        [b'I', b'I', 42, 0] => true,
        [b'M', b'M', 0, 42] => false,
        _ => return None,
    };
    let read = |d: &[u8], at: usize, n: usize, little: bool| -> Option<u32> {
        let b = d.get(at..at + n)?;
        Some(b.iter().enumerate().fold(0u32, |v, (i, &x)| {
            let shift = if little { i } else { n - 1 - i } * 8;
            v | (x as u32) << shift
        }))
    };
    // The entries of a directory at `dir` in `d`: tag, count, value.
    let find = |d: &[u8], dir: usize, tag: u16, little: bool| -> Option<(u32, u32)> {
        let n = read(d, dir, 2, little)? as usize;
        (0..n.min(512)).find_map(|i| {
            let e = dir + 2 + 12 * i;
            (read(d, e, 2, little)? == tag as u32)
                .then(|| Some((read(d, e + 4, 4, little)?, read(d, e + 8, 4, little)?)))
                .flatten()
        })
    };
    let ifd0 = read(tiff, 4, 4, little)? as usize;
    let (_, exif_dir) = find(tiff, ifd0, 0x8769, little)?;
    let (len, at) = find(tiff, exif_dir as usize, 0x927C, little)?;
    let note = tiff.get(at as usize..(at as usize).checked_add(len as usize)?)?;
    if note.get(..8)? != b"FUJIFILM" {
        return None;
    }
    let dir = read(note, 8, 4, true)? as usize;
    let n = read(note, dir, 2, true)? as usize;
    (0..n.min(512)).find_map(|i| {
        let e = dir + 2 + 12 * i;
        (read(note, e, 2, true)? == 0x104D)
            .then(|| read(note, e + 8, 2, true).map(|v| v as u16))
            .flatten()
    })
}

/// The white balance that makes daylight (D65) neutral, from the camera's
/// matrix: what a file that does not say how it was balanced is given, as
/// dcraw does, rather than none at all, which is a green picture. Each
/// colour's gain is one over what it records of daylight, the least of
/// them one.
fn daylight(xyz_to_cam: &[f32; 12]) -> Option<[f32; 4]> {
    const D65: [f32; 3] = [0.950_47, 1.0, 1.088_83];
    let seen = |c: usize| (0..3).map(|k| xyz_to_cam[c * 3 + k] * D65[k]).sum::<f32>();
    let colours = if xyz_to_cam[9..].iter().any(|v| *v != 0.0) {
        4
    } else {
        3
    };
    let mut wb = [f32::NAN; 4];
    for (c, slot) in wb.iter_mut().enumerate().take(colours) {
        let v = seen(c);
        if !(v.is_finite() && v > 1e-6) {
            return None;
        }
        *slot = 1.0 / v;
    }
    let least = wb[..colours].iter().copied().fold(f32::MAX, f32::min);
    Some(wb.map(|v| v / least))
}

/// A rectangle inside a `w` by `h` image as what it takes off each side:
/// top, right, bottom, left.
fn crops_of(r: Option<rawler::imgop::Rect>, w: usize, h: usize) -> [u32; 4] {
    r.map_or([0; 4], |r| {
        [
            r.p.y,
            w.saturating_sub(r.p.x + r.d.w),
            h.saturating_sub(r.p.y + r.d.h),
            r.p.x,
        ]
        .map(|v| v as u32)
    })
}

enum Samples<'a> {
    Int(&'a [u16]),
    Float(&'a [f32]),
}

/// Write the packed form: `size` is width, height, samples a site and
/// orientation; `levels` black, white and white balance.
fn pack(
    size: [u32; 4],
    levels: [[f32; 4]; 3],
    xyz_to_cam: &[f32; 12],
    crops: [u32; 4],
    color_at: impl Fn(usize, usize) -> usize,
    samples: Samples,
    extras: &Extras,
) -> Vec<u8> {
    let bytes = match &samples {
        Samples::Int(v) => v.len() * 2,
        Samples::Float(v) => v.len() * 4,
    };
    let mut out = Vec::with_capacity(4 + 4 * 5 + 4 * 24 + 16 + PATTERN * PATTERN + 1 + bytes);
    out.extend_from_slice(b"CKRW");
    for v in std::iter::once(5u32).chain(size) {
        out.extend_from_slice(&v.to_le_bytes());
    }
    for v in levels.iter().flatten().chain(xyz_to_cam) {
        out.extend_from_slice(&v.to_le_bytes());
    }
    for v in crops {
        out.extend_from_slice(&v.to_le_bytes());
    }
    for row in 0..PATTERN {
        for col in 0..PATTERN {
            out.push(color_at(row, col).min(3) as u8);
        }
    }
    match samples {
        // Sized once and written in place: forty million two-byte
        // `extend`s were most of the time the packing took in WASM.
        Samples::Int(v) => {
            out.push(0);
            let at = out.len();
            out.resize(at + v.len() * 2, 0);
            for (to, s) in out[at..].chunks_exact_mut(2).zip(v) {
                to.copy_from_slice(&s.to_le_bytes());
            }
        }
        Samples::Float(v) => {
            out.push(1);
            let at = out.len();
            out.resize(at + v.len() * 4, 0);
            for (to, s) in out[at..].chunks_exact_mut(4).zip(v) {
                to.copy_from_slice(&s.to_le_bytes());
            }
        }
    }
    match &extras.lens {
        None => out.extend_from_slice(&0u32.to_le_bytes()),
        Some(l) => {
            out.extend_from_slice(&(l.radii.len() as u32).to_le_bytes());
            for v in [&l.radii, &l.distortion, &l.red, &l.blue, &l.light]
                .into_iter()
                .flatten()
            {
                out.extend_from_slice(&v.to_le_bytes());
            }
        }
    }
    for v in extras.frame {
        out.extend_from_slice(&v.to_le_bytes());
    }
    for list in [&extras.list2, &extras.list3] {
        out.extend_from_slice(&(list.len() as u32).to_le_bytes());
        out.extend_from_slice(list);
    }
    let shot = &extras.shot;
    for text in [
        &shot.camera_make,
        &shot.camera_model,
        &shot.lens_make,
        &shot.lens_model,
    ] {
        let text = &text.as_bytes()[..text.len().min(255)];
        out.extend_from_slice(&(text.len() as u32).to_le_bytes());
        out.extend_from_slice(text);
    }
    for v in [shot.focal, shot.aperture, shot.distance] {
        out.extend_from_slice(&v.to_le_bytes());
    }
    let [en, ed] = shot.exposure;
    let [bn, bd] = shot.bias;
    for v in [en, ed, shot.iso] {
        out.extend_from_slice(&v.to_le_bytes());
    }
    for v in [bn, bd] {
        out.extend_from_slice(&v.to_le_bytes());
    }
    let taken = &shot.taken.as_bytes()[..shot.taken.len().min(64)];
    out.extend_from_slice(&(taken.len() as u32).to_le_bytes());
    out.extend_from_slice(taken);
    out
}

/// How a photograph was taken, as far as finding its lens in a database
/// of lens profiles goes: the camera and lens by name, the focal length
/// (mm), the f-number and the distance focused at (m), each nought where
/// the file does not say.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Shot {
    pub camera_make: String,
    pub camera_model: String,
    pub lens_make: String,
    pub lens_model: String,
    pub focal: f32,
    pub aperture: f32,
    pub distance: f32,
    /// The shutter in seconds and the compensation in stops, as EXIF's
    /// fractions; the ISO; and when, as EXIF writes it. Nought or empty
    /// where the file does not say.
    pub exposure: [u32; 2],
    pub iso: u32,
    pub bias: [i32; 2],
    pub taken: String,
}

/// The camera, from rawler's own names for it (its make without "Co.,
/// Ltd" and the like); the lens and settings from the file's EXIF, or
/// rawler's table of lenses where the EXIF does not name it.
fn shot_of(raw: &rawler::RawImage, meta: Option<&rawler::decoders::RawMetadata>) -> Shot {
    let number = |r: Option<rawler::formats::tiff::Rational>| {
        r.filter(|r| r.d != 0)
            .map(|r| r.n as f32 / r.d as f32)
            .filter(|v| v.is_finite() && *v > 0.0)
            .unwrap_or(0.0)
    };
    let clean = |s: &str| {
        s.trim_matches(|c: char| c == '\0' || c.is_whitespace())
            .to_string()
    };
    let exif = meta.map(|m| &m.exif);
    let described = meta.and_then(|m| m.lens.as_ref());
    Shot {
        camera_make: clean(&raw.clean_make),
        camera_model: clean(&raw.clean_model),
        lens_make: exif
            .and_then(|e| e.lens_make.as_deref())
            .map(clean)
            .filter(|s| !s.is_empty())
            .or_else(|| described.map(|l| clean(&l.lens_make)))
            .unwrap_or_default(),
        lens_model: exif
            .and_then(|e| e.lens_model.as_deref())
            .map(clean)
            .filter(|s| !s.is_empty())
            .or_else(|| described.map(|l| clean(&l.lens_name)))
            .unwrap_or_default(),
        focal: number(exif.and_then(|e| e.focal_length)),
        aperture: number(exif.and_then(|e| e.fnumber)),
        distance: number(exif.and_then(|e| e.subject_distance)),
        exposure: exif
            .and_then(|e| e.exposure_time)
            .filter(|r| r.n > 0 && r.d > 0)
            .map_or([0, 0], |r| [r.n, r.d]),
        iso: exif
            .and_then(|e| e.iso_speed_ratings.map(u32::from).or(e.iso_speed))
            .unwrap_or(0),
        bias: exif
            .and_then(|e| e.exposure_bias)
            .filter(|r| r.d != 0)
            .map_or([0, 0], |r| [r.n, r.d]),
        taken: exif
            .and_then(|e| e.date_time_original.as_deref().or(e.create_date.as_deref()))
            .map(clean)
            .unwrap_or_default(),
    }
}

/// What goes after the samples: the lens's corrections a Fuji carries;
/// and a DNG's opcode lists, with where the crop sits in the active area
/// they are written for (left and top offset, then its width and height).
#[derive(Debug, Clone, Default)]
pub struct Extras {
    pub lens: Option<Lens>,
    pub frame: [u32; 4],
    pub list2: Vec<u8>,
    pub list3: Vec<u8>,
    pub shot: Shot,
}

/// One entry of a TIFF's directory: its type, how many values, and where
/// they are in the file (in the entry itself when they fit).
#[derive(Clone, Copy)]
struct Entry {
    tag: u32,
    ty: u32,
    count: usize,
    at: usize,
}

impl Entry {
    /// How long one of its values is, in bytes.
    fn size(&self) -> usize {
        match self.ty {
            1 | 2 | 6 | 7 => 1,
            3 | 8 => 2,
            4 | 9 | 11 | 13 => 4,
            _ => 8,
        }
    }
}

/// A TIFF's directories, as far as this reads one for itself.
struct Tiff<'a> {
    bytes: &'a [u8],
    little: bool,
}

impl<'a> Tiff<'a> {
    fn of(bytes: &'a [u8]) -> Option<Self> {
        let little = match bytes.get(..4)? {
            [b'I', b'I', 42, 0] => true,
            [b'M', b'M', 0, 42] => false,
            _ => return None,
        };
        Some(Self { bytes, little })
    }

    fn read(&self, at: usize, n: usize) -> Option<u32> {
        let b = self.bytes.get(at..at.checked_add(n)?)?;
        Some(b.iter().enumerate().fold(0u32, |v, (i, &x)| {
            let shift = if self.little { i } else { n - 1 - i } * 8;
            v | (x as u32) << shift
        }))
    }

    /// Every directory's entries: IFD0's chain, and those among SubIFDs.
    /// IFD0 is the first.
    fn dirs(&self) -> Vec<Vec<Entry>> {
        let mut out = Vec::new();
        let mut todo = vec![self.read(4, 4).unwrap_or(0) as usize];
        let mut seen = Vec::new();
        while let Some(dir) = todo.pop() {
            if dir == 0 || seen.contains(&dir) || seen.len() > 64 {
                continue;
            }
            seen.push(dir);
            let Some(n) = self.read(dir, 2) else { continue };
            let mut entries = Vec::new();
            for i in 0..(n as usize).min(1024) {
                let e = dir + 2 + 12 * i;
                let (Some(tag), Some(ty), Some(count), Some(value)) = (
                    self.read(e, 2),
                    self.read(e + 2, 2),
                    self.read(e + 4, 4),
                    self.read(e + 8, 4),
                ) else {
                    break;
                };
                let mut entry = Entry {
                    tag,
                    ty,
                    count: count as usize,
                    at: e + 8,
                };
                if entry.size().saturating_mul(entry.count) > 4 {
                    entry.at = value as usize;
                }
                if tag == 330 {
                    for k in 0..entry.count {
                        match self.read(entry.at.saturating_add(4 * k), 4) {
                            Some(sub) => todo.push(sub as usize),
                            None => break,
                        }
                    }
                }
                entries.push(entry);
            }
            if let Some(next) = self.read(dir + 2 + 12 * n as usize, 4) {
                todo.push(next as usize);
            }
            out.push(entries);
        }
        out
    }

    /// An entry's value `i` as a whole number, or as a fraction.
    fn fraction(&self, e: &Entry, i: usize) -> Option<(u32, u32)> {
        if i >= e.count {
            return None;
        }
        let at = e.at.checked_add(e.size().checked_mul(i)?)?;
        match e.ty {
            5 | 10 => Some((self.read(at, 4)?, self.read(at + 4, 4)?)),
            1 | 3 | 4 | 13 => Some((self.read(at, e.size())?, 1)),
            _ => None,
        }
    }

    /// An entry's first `N` values, where it has them and each is a number.
    fn numbers<const N: usize>(&self, e: &Entry) -> Option<[f32; N]> {
        let mut out = [0.0; N];
        for (i, slot) in out.iter_mut().enumerate() {
            *slot = match self.fraction(e, i)? {
                (n, d) if e.ty == 10 => n as i32 as f32 / d as i32 as f32,
                (n, d) => n as f32 / d as f32,
            };
            if !slot.is_finite() {
                return None;
            }
        }
        Some(out)
    }

    /// Whether a directory is a full-size picture's (NewSubFileType 0, or
    /// none) rather than a preview's.
    fn full_size(&self, dir: &[Entry]) -> bool {
        dir.iter()
            .find(|e| e.tag == 254)
            .is_none_or(|e| self.fraction(e, 0).is_some_and(|(v, _)| v == 0))
    }
}

/// A DNG's opcode lists 2 and 3 (tags 51009 and 51022) as its raw
/// picture's directory holds them: the full-size one (NewSubFileType 0),
/// in IFD0's chain or among its SubIFDs. Empty where there are none.
pub fn dng_opcodes(bytes: &[u8]) -> (Vec<u8>, Vec<u8>) {
    let Some(tiff) = Tiff::of(bytes) else {
        return Default::default();
    };
    let list = |dir: &[Entry], tag: u32| {
        dir.iter()
            .rfind(|e| e.tag == tag)
            .and_then(|e| bytes.get(e.at..e.at.checked_add(e.size().checked_mul(e.count)?)?))
            .unwrap_or_default()
            .to_vec()
    };
    tiff.dirs()
        .iter()
        .filter(|dir| tiff.full_size(dir))
        .map(|dir| (list(dir, 51009), list(dir, 51022)))
        .find(|(two, three)| !two.is_empty() || !three.is_empty())
        .unwrap_or_default()
}

/// A DNG with another picture of the photograph's size beside its raw one —
/// a transparency or a semantic mask, a depth map, one already enhanced —
/// each said to be a smaller copy, which is what rawler passes over: it takes
/// the first that is not, and a file that listed a mask before its raw was
/// refused, or the wrong picture developed. `None` where there are none, or
/// no raw picture beside them.
fn raw_picture_alone(bytes: &[u8]) -> Option<Vec<u8>> {
    if !is_dng(bytes) {
        return None;
    }
    let tiff = Tiff::of(bytes)?;
    let dirs = tiff.dirs();
    let compressed = |dir: &&Vec<Entry>| dir.iter().any(|e| e.tag == 259);
    if !dirs.iter().any(|dir| {
        compressed(&dir)
            && tiff.full_size(dir)
            && dir.iter().any(|e| {
                e.tag == 262 && matches!(tiff.fraction(e, 0), Some((32803 | 34892 | 1, 1)))
            })
    }) {
        return None;
    }
    let mut out: Option<Vec<u8>> = None;
    for dir in dirs.iter().filter(compressed) {
        let Some(kind) = dir.iter().find(|e| e.tag == 254) else {
            continue;
        };
        if !tiff
            .fraction(kind, 0)
            .is_some_and(|(v, _)| v != 0 && v & 1 == 0)
        {
            continue;
        }
        // The least byte of the value, whichever end that is at.
        let at = kind.at + if tiff.little { 0 } else { kind.size() - 1 };
        *out.get_or_insert_with(|| bytes.to_vec()).get_mut(at)? |= 1;
    }
    out
}

/// A DNG's raw picture kept in a way rawler reads as something else, refused
/// here in words: its colours plane by plane, which came out as nine small
/// grey copies of it, and lossless JPEG that starts again part way (restart
/// intervals), which came out as bands of flat colour.
fn beyond_reading(bytes: &[u8]) -> Result<(), String> {
    if !is_dng(bytes) {
        return Ok(());
    }
    let Some(tiff) = Tiff::of(bytes) else {
        return Ok(());
    };
    for dir in tiff.dirs().iter().filter(|dir| tiff.full_size(dir)) {
        let value = |tag: u32| {
            dir.iter()
                .find(|e| e.tag == tag)
                .and_then(|e| tiff.fraction(e, 0))
                .map(|(v, _)| v)
        };
        if !matches!(value(262), Some(32803 | 34892)) {
            continue;
        }
        if value(284) == Some(2) && value(277).unwrap_or(1) > 1 {
            return Err(
                "camera raw: this DNG keeps its colours plane by plane, which is not read here; saved again by another raw converter, it is".into(),
            );
        }
        let first = value(324).or(value(273));
        if value(259) == Some(7) && first.is_some_and(|at| starts_again(bytes, at as usize)) {
            return Err(
                "camera raw: this DNG's picture is compressed with restart intervals, which are not read here; saved again by another raw converter, it is read".into(),
            );
        }
    }
    Ok(())
}

/// Whether the JPEG at `at` starts again part way: a restart interval
/// (`DRI`) of more than nothing and less than the whole of it.
fn starts_again(bytes: &[u8], at: usize) -> bool {
    let word = |at: usize| {
        let b = bytes.get(at..at + 2)?;
        Some(u16::from_be_bytes([b[0], b[1]]) as usize)
    };
    if word(at) != Some(0xffd8) {
        return false;
    }
    let mut p = at + 2;
    let (mut every, mut all) = (0, usize::MAX);
    for _ in 0..64 {
        let (Some(marker), Some(len)) = (word(p), word(p + 2)) else {
            return false;
        };
        match marker {
            0xffdd => every = word(p + 4).unwrap_or(0),
            // The lossless picture's own size, a pixel of it a step.
            0xffc3 => {
                let side = |at| word(at).unwrap_or(0);
                all = side(p + 5).saturating_mul(side(p + 7));
            }
            0xffda => return every > 0 && every < all,
            m if m >> 8 != 0xff => return false,
            _ => {}
        }
        p += 2 + len.max(2);
    }
    false
}

/// A DNG whose sensor has no filter over it, and says so as a plain grey
/// picture does (BlackIsZero, no filter pattern), said as one already
/// linear, which is what it is: rawler asks such a file for its pattern
/// and gives up. `None` for any other.
fn grey_as_linear(bytes: &[u8]) -> Option<Vec<u8>> {
    if !is_dng(bytes) {
        return None;
    }
    let tiff = Tiff::of(bytes)?;
    let dirs = tiff.dirs();
    let photometric = dirs
        .iter()
        .filter(|dir| tiff.full_size(dir) && !dir.iter().any(|e| e.tag == 33422))
        .find_map(|dir| {
            let is = |tag: u32, v: u32| {
                dir.iter()
                    .any(|e| e.tag == tag && tiff.fraction(e, 0) == Some((v, 1)))
            };
            // One sample a site, more than eight bits of it: an eight-bit
            // grey is somebody's preview.
            (is(262, 1) && !is(258, 8) && !is(277, 3))
                .then(|| dir.iter().find(|e| e.tag == 262 && e.ty == 3))
                .flatten()
        })?;
    // Only where nothing in the file is a raw picture as rawler knows one.
    if dirs
        .iter()
        .flatten()
        .any(|e| e.tag == 262 && matches!(tiff.fraction(e, 0), Some((32803 | 34892, 1))))
    {
        return None;
    }
    let v = 34892u16;
    let mut out = bytes.to_vec();
    out.get_mut(photometric.at..photometric.at + 2)?
        .copy_from_slice(&if tiff.little {
            v.to_le_bytes()
        } else {
            v.to_be_bytes()
        });
    Some(out)
}

/// What a DNG says that rawler leaves out or loses: how this one camera was
/// found to differ from its kind (its calibration) and its analogue balance,
/// laid on the matrices as the specification has them; the white it was
/// taken under where that is given as a chromaticity, which rawler makes
/// a balance of only for a matrix measured under D65; and the black level
/// of a camera whose own files' black is not to be believed (a Canon
/// 1000D's), which its DNGs' was thrown away with.
fn read_as_dng(raw: &mut rawler::RawImage, bytes: &[u8]) {
    let Some(tiff) = Tiff::of(bytes) else { return };
    let dirs = tiff.dirs();
    let Some(first) = dirs.first() else { return };
    let entry = |tag: u32| first.iter().find(|e| e.tag == tag);
    // Only where the calibration was made for the matrices there are, which
    // the two signatures say by being the same (none of either is).
    let signed = |tag: u32| {
        entry(tag)
            .and_then(|e| bytes.get(e.at..e.at.checked_add(e.count)?))
            .map(|s| s.split(|b| *b == 0).next().unwrap_or_default())
            .unwrap_or_default()
    };
    if signed(50931) == signed(50932) {
        // Each light's own: the calibration's tag, and the light's.
        // (And the matrix it is of, one alone being given two.)
        for (tag, light, of) in [(50723, 50778, 50721), (50724, 50779, 50722)] {
            let Some(c) = entry(tag)
                .filter(|e| e.count == 9 && entry(of).is_some())
                .and_then(|e| tiff.numbers::<9>(e))
                .filter(|c| c.chunks(3).all(|row| row.iter().any(|v| *v != 0.0)))
            else {
                continue;
            };
            let light = entry(light)
                .and_then(|e| tiff.fraction(e, 0))
                .and_then(|(v, _)| rawler::imgop::xyz::Illuminant::try_from(v as u16).ok())
                .unwrap_or(rawler::imgop::xyz::Illuminant::D65);
            let Some(m) = raw.color_matrix.get_mut(&light).filter(|m| m.len() == 9) else {
                continue;
            };
            let was = m.clone();
            for row in 0..3 {
                for col in 0..3 {
                    m[row * 3 + col] = (0..3).map(|k| c[row * 3 + k] * was[k * 3 + col]).sum();
                }
            }
        }
    }
    if let Some(gains) = entry(50727).and_then(|e| tiff.numbers::<3>(e)) {
        if gains.iter().all(|g| *g > 0.0) {
            for m in raw.color_matrix.values_mut() {
                for (row, g) in m.chunks_mut(3).zip(gains) {
                    row.iter_mut().for_each(|v| *v *= g);
                }
            }
        }
    }
    if entry(50728).is_none() {
        if let Some(wb) = entry(50729)
            .and_then(|e| tiff.numbers::<2>(e))
            .and_then(|xy| balance_under(&raw.color_matrix, xy))
        {
            raw.wb_coeffs = wb;
        }
    }
    if raw.camera.find_hint("invalid_blacklevel") {
        let black = dirs
            .iter()
            .filter(|dir| tiff.full_size(dir))
            .find_map(|dir| {
                let entry = |tag: u32| dir.iter().find(|e| e.tag == tag);
                let e = entry(50714)?;
                let [rows, cols] = entry(50713)
                    .and_then(|e| tiff.numbers::<2>(e))
                    .unwrap_or([1.0; 2])
                    .map(|v| v as usize);
                let count = rows.checked_mul(cols)?.checked_mul(raw.cpp)?;
                if count == 0 || count != e.count || count > 4096 {
                    return None;
                }
                let levels = (0..count)
                    .map(|i| tiff.fraction(e, i))
                    .map(|v| v.map(|(n, d)| rawler::formats::tiff::Rational { n, d }))
                    .collect::<Option<Vec<_>>>()?;
                Some(rawler::rawimage::BlackLevel::new(
                    &levels, cols, rows, raw.cpp,
                ))
            });
        if let Some(black) = black {
            raw.blacklevel = black;
        }
    }
}

/// The balance that makes a light of chromaticity `xy` neutral, through a
/// camera's matrices blended for that light.
fn balance_under(
    matrices: &std::collections::HashMap<rawler::imgop::xyz::Illuminant, Vec<f32>>,
    [x, y]: [f32; 2],
) -> Option<[f32; 4]> {
    if !(x > 0.0 && y > 0.0 && x + y <= 1.0) {
        return None;
    }
    let (lights, blend) = blender(matrices)?;
    let m = blend(kelvin_at(x, y).unwrap_or(lights[1]));
    let xyz = [x / y, 1.0, (1.0 - x - y) / y];
    let mut wb = [f32::NAN; 4];
    for (c, slot) in wb.iter_mut().enumerate().take(3) {
        let v: f32 = (0..3).map(|k| m[c * 3 + k] * xyz[k]).sum();
        if !(v.is_finite() && v > 1e-6) {
            return None;
        }
        *slot = 1.0 / v;
    }
    let green = wb[1];
    Some(wb.map(|v| v / green))
}

/// The temperature of a light from its chromaticity (McCamy's).
fn kelvin_at(x: f32, y: f32) -> Option<f32> {
    let n = (x - 0.3320) / (0.1858 - y);
    let t = (449.0 * n * n * n + 3525.0 * n * n + 6823.3 * n + 5520.33).clamp(2000.0, 25_000.0);
    t.is_finite().then_some(t)
}

/// The warmest and coolest lights a camera was measured under, and its
/// matrix for a light between them: the two blended by the reciprocal of
/// the temperature. One alone is itself whatever the light.
#[allow(clippy::type_complexity)]
fn blender(
    matrices: &std::collections::HashMap<rawler::imgop::xyz::Illuminant, Vec<f32>>,
) -> Option<([f32; 2], impl Fn(f32) -> Vec<f32> + '_)> {
    let mut lights: Vec<(f32, &Vec<f32>)> = matrices
        .iter()
        .filter(|(_, m)| m.len() >= 9)
        .map(|(l, m)| (kelvin_of(l), m))
        .collect();
    lights.sort_by(|a, b| a.0.total_cmp(&b.0));
    let (&(warm, mw), &(cool, mc)) = (lights.first()?, lights.last()?);
    Some(([warm, cool], move |t: f32| {
        let g = if cool - warm < 100.0 {
            0.0
        } else {
            ((1.0 / t - 1.0 / cool) / (1.0 / warm - 1.0 / cool)).clamp(0.0, 1.0)
        };
        mw.iter()
            .zip(mc.iter())
            .map(|(a, b)| g * a + (1.0 - g) * b)
            .collect()
    }))
}

/// A lens's corrections, as the camera wrote them for this photograph:
/// at each radius from the middle (a fraction of the half-diagonal), the
/// distortion in per cent, red's and blue's scale against green as
/// fractions, and the light there in per cent of the middle's.
#[derive(Debug, Clone, PartialEq)]
pub struct Lens {
    pub radii: Vec<f32>,
    pub distortion: Vec<f32>,
    pub red: Vec<f32>,
    pub blue: Vec<f32>,
    pub light: Vec<f32>,
}

/// The XYZ-to-camera matrix for the light a photograph was taken under,
/// from the two a camera was measured with (the coolest and the warmest
/// light given), blended by the reciprocal of the temperature as the DNG
/// specification has it — and that temperature found from the camera's
/// as-shot white through the blend itself, a few rounds until it holds.
/// `None` where there are not two lights to blend, or nothing to find.
fn as_shot_matrix(
    matrices: &std::collections::HashMap<rawler::imgop::xyz::Illuminant, Vec<f32>>,
    wb: &[f32; 4],
) -> Option<Vec<f32>> {
    let ([warm, cool], blend) = blender(matrices)?;
    if cool - warm < 100.0 || !wb[..3].iter().all(|v| v.is_finite() && *v > 0.0) {
        return None;
    }
    // What a grey reads as, in the camera's colours.
    let neutral = [wb[1] / wb[0], 1.0, wb[1] / wb[2]];
    let mut t = 5000.0f32;
    for _ in 0..24 {
        let m = blend(t);
        let inv = invert3(&[[m[0], m[1], m[2]], [m[3], m[4], m[5]], [m[6], m[7], m[8]]])?;
        let xyz: Vec<f32> = (0..3)
            .map(|i| (0..3).map(|j| inv[i][j] * neutral[j]).sum())
            .collect();
        let sum = xyz[0] + xyz[1] + xyz[2];
        if !(sum.is_finite() && sum > 0.0) {
            return None;
        }
        let (x, y) = (xyz[0] / sum, xyz[1] / sum);
        let next = kelvin_at(x, y)?;
        if (next - t).abs() < 1.0 {
            t = next;
            break;
        }
        t = next;
    }
    Some(blend(t))
}

/// A 3×3 matrix's inverse, if it has one.
fn invert3(m: &[[f32; 3]; 3]) -> Option<[[f32; 3]; 3]> {
    let [[a, b, c], [d, e, f], [g, h, i]] = *m;
    let det = a * (e * i - f * h) - b * (d * i - f * g) + c * (d * h - e * g);
    if det.abs() < 1e-9 || !det.is_finite() {
        return None;
    }
    let k = 1.0 / det;
    Some([
        [
            (e * i - f * h) * k,
            (c * h - b * i) * k,
            (b * f - c * e) * k,
        ],
        [
            (f * g - d * i) * k,
            (a * i - c * g) * k,
            (c * d - a * f) * k,
        ],
        [
            (d * h - e * g) * k,
            (b * g - a * h) * k,
            (a * e - b * d) * k,
        ],
    ])
}

/// The colour temperature of a light a camera's matrix was measured
/// under (EXIF's LightSource), nearly enough to say which is nearest
/// daylight.
fn kelvin_of(light: &rawler::imgop::xyz::Illuminant) -> f32 {
    use rawler::imgop::xyz::Illuminant as L;
    match light {
        L::D65 => 6504.0,
        L::D55 => 5503.0,
        L::D75 => 7504.0,
        L::D50 => 5003.0,
        L::C => 6774.0,
        L::B => 4874.0,
        L::Daylight | L::FineWeather | L::Flash => 5500.0,
        L::CloudyWeather => 6500.0,
        L::Shade => 7500.0,
        L::DaylightFluorescent => 6430.0,
        L::DaylightWhiteFluorescent => 5000.0,
        L::CoolWhiteFluorescent => 4150.0,
        L::Fluorescent => 4200.0,
        L::WhiteFluorescent => 3450.0,
        L::IsoStudioTungsten => 3200.0,
        L::A | L::Tungsten => 2856.0,
        L::Unknown => 5000.0,
    }
}

/// A sensor's values cannot stand far past its own white: where more
/// than one in a hundred do, rawler has read the file wrong (a Galaxy
/// S23's linear DNG comes out red at full scale and green and blue at
/// nothing), and what it read is said to be unreadable rather than
/// developed into a field of one colour.
fn misread(raw: &rawler::RawImage) -> Result<(), String> {
    let whites = &raw.whitelevel.0;
    let Some(&white) = whites.iter().max() else {
        return Ok(());
    };
    // Nor past the sensor's own top: a DNG may say white stands below it
    // (14893 of fourteen bits' 16383), and its blown skies are above.
    let top = (white as u64 + 1).next_power_of_two() as f32 - 1.0;
    let past = (white as f32 * 1.1).max(top);
    let (mut over, mut seen) = (0usize, 0usize);
    let mut count = |v: f32| {
        seen += 1;
        if v > past {
            over += 1;
        }
    };
    match &raw.data {
        RawImageData::Integer(v) => v.iter().step_by(97).for_each(|&x| count(x as f32)),
        RawImageData::Float(v) => v.iter().step_by(97).for_each(|&x| count(x)),
    }
    if seen > 0 && over * 100 > seen {
        return Err(format!(
            "camera raw: this file's pictures were not read as they are ({} {}), so it cannot be developed here",
            raw.clean_make, raw.clean_model
        ));
    }
    Ok(())
}

/// The lens corrections in a Fuji RAF: tags 0xF00B (distortion), 0xF00F
/// (chromatic aberration) and 0xF010 (vignetting) of the RAF's own
/// directory (0xF000, in the TIFF the header's word at 100 points at),
/// signed rationals. Two layouts, read as darktable reads them: X-Trans
/// IV and V write nine radii (19, 29 and 19 values), the cameras before
/// eleven (23, 31 and 23), with chromatic aberration's first radius left
/// out as nought. `None` for anything else, or radii that do not agree.
pub fn fuji_lens(bytes: &[u8]) -> Option<Lens> {
    if bytes.get(..8)? != b"FUJIFILM" {
        return None;
    }
    let be32 = |at: usize| Some(u32::from_be_bytes(bytes.get(at..at + 4)?.try_into().ok()?));
    let base = be32(100)? as usize;
    let little = match bytes.get(base..base + 4)? {
        [b'I', b'I', 42, 0] => true,
        [b'M', b'M', 0, 42] => false,
        _ => return None,
    };
    let u16_at = |at: usize| {
        let b: [u8; 2] = bytes.get(at..at + 2)?.try_into().ok()?;
        Some(if little {
            u16::from_le_bytes(b)
        } else {
            u16::from_be_bytes(b)
        })
    };
    let u32_at = |at: usize| {
        let b: [u8; 4] = bytes.get(at..at + 4)?.try_into().ok()?;
        Some(if little {
            u32::from_le_bytes(b)
        } else {
            u32::from_be_bytes(b)
        })
    };
    // A directory's entries: tag, type, count, and the value's offset
    // from `base` (or the entry's own place, where it fits).
    let entries = |dir: usize| -> Option<Vec<(u16, u16, u32, usize)>> {
        let at = base.checked_add(dir)?;
        let n = u16_at(at)? as usize;
        (0..n.min(512))
            .map(|i| {
                let e = at + 2 + 12 * i;
                let (tag, ty, count) = (u16_at(e)?, u16_at(e + 2)?, u32_at(e + 4)?);
                let value = u32_at(e + 8)? as usize;
                Some((tag, ty, count, value))
            })
            .collect()
    };
    let first = entries(u32_at(base + 4)? as usize)?;
    let &(_, _, _, fuji) = first.iter().find(|e| e.0 == 0xF000)?;
    let fuji = entries(fuji)?;
    let rationals = |tag: u16| -> Option<Vec<f32>> {
        let &(_, ty, count, at) = fuji.iter().find(|e| e.0 == tag)?;
        if ty != 10 || count > 64 {
            return None;
        }
        (0..count as usize)
            .map(|i| {
                let at = base.checked_add(at)?.checked_add(i * 8)?;
                let (n, d) = (u32_at(at)? as i32, u32_at(at + 4)? as i32);
                (d != 0).then(|| n as f32 / d as f32)
            })
            .collect()
    };
    let (d, c, v) = (rationals(0xF00B)?, rationals(0xF00F)?, rationals(0xF010)?);
    let lens = match (d.len(), c.len(), v.len()) {
        (19, 29, 19) => {
            let n = 9;
            if (0..n).any(|i| c[i + 1] != d[i + 1] || v[i + 1] != d[i + 1]) {
                return None;
            }
            Lens {
                radii: d[1..=n].to_vec(),
                distortion: d[10..10 + n].to_vec(),
                red: c[10..10 + n].to_vec(),
                blue: c[19..19 + n].to_vec(),
                light: v[10..10 + n].to_vec(),
            }
        }
        (23, 31, 23) => {
            let n = 11;
            if (1..n).any(|i| c[i] != d[i + 1]) || (0..n).any(|i| v[i + 1] != d[i + 1]) {
                return None;
            }
            let ca = |from: usize| {
                (0..n)
                    .map(|i| if i == 0 { 0.0 } else { c[i + from] })
                    .collect()
            };
            Lens {
                radii: d[1..=n].to_vec(),
                distortion: d[12..12 + n].to_vec(),
                red: ca(10),
                blue: ca(20),
                light: v[12..12 + n].to_vec(),
            }
        }
        _ => return None,
    };
    // Taken through a 1.25 crop (the sports finder, or the electronic
    // shutter's), the radii the lens was described at are the full
    // frame's: a point at one of them is 1.25 times as far out in the
    // picture the crop made.
    let mut lens = lens;
    if matches!(fuji_crop_mode(bytes), Some(2 | 4)) {
        for r in &mut lens.radii {
            *r *= 1.25;
        }
    }
    let sane = lens.radii.windows(2).all(|w| w[0] < w[1])
        && lens.radii.iter().all(|r| (0.0..2.0).contains(r))
        && lens.distortion.iter().all(|d| d.abs() < 50.0)
        && lens.red.iter().chain(&lens.blue).all(|c| c.abs() < 0.1)
        && lens.light.iter().all(|l| (10.0..=200.0).contains(l));
    sane.then_some(lens)
}

/// The module the page's worker loads, built for WASI rather than with
/// wasm-bindgen: the reader's CR3 decoder times itself with
/// `Instant::now()`, which on `wasm32-unknown-unknown` panics and on WASI
/// asks the host for the clock — one function the worker gives it. A
/// file goes in and the packing comes out through memory the worker
/// borrows from the module: `ck_alloc` a buffer, write the file into it,
/// `read_raw` it, and read back what `result` says, `ck_free`ing both.
#[cfg(target_os = "wasi")]
mod wasi {
    use std::cell::RefCell;

    thread_local! {
        static RESULT: RefCell<(Vec<u8>, bool)> = const { RefCell::new((Vec::new(), false)) };
    }

    #[no_mangle]
    pub extern "C" fn ck_alloc(len: usize) -> *mut u8 {
        let mut v = Vec::<u8>::with_capacity(len.max(1));
        let p = v.as_mut_ptr();
        std::mem::forget(v);
        p
    }

    /// # Safety
    /// `p` and `len` are what `ck_alloc` gave and was asked for.
    #[no_mangle]
    pub unsafe extern "C" fn ck_free(p: *mut u8, len: usize) {
        drop(Vec::from_raw_parts(p, 0, len.max(1)));
    }

    /// Read the file at `p`; 1 when it read, 0 when it did not, and either
    /// way `result_ptr`/`result_len` are the packing or the reason.
    ///
    /// # Safety
    /// `p` and `len` are a buffer `ck_alloc` gave, holding the file.
    #[no_mangle]
    pub unsafe extern "C" fn read_raw(p: *const u8, len: usize) -> u32 {
        let bytes = std::slice::from_raw_parts(p, len);
        let (out, ok) = match super::read(bytes) {
            Ok(packed) => (packed, true),
            Err(e) => (e.into_bytes(), false),
        };
        RESULT.with(|r| *r.borrow_mut() = (out, ok));
        ok as u32
    }

    #[no_mangle]
    pub extern "C" fn result_ptr() -> *const u8 {
        RESULT.with(|r| r.borrow().0.as_ptr())
    }

    #[no_mangle]
    pub extern "C" fn result_len() -> usize {
        RESULT.with(|r| r.borrow().0.len())
    }

    /// Let the last result go.
    #[no_mangle]
    pub extern "C" fn result_free() {
        RESULT.with(|r| *r.borrow_mut() = (Vec::new(), false));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chitrakar_codecs::develop::sample;

    /// A DNG of a Fuji's sensor whose picture begins five rows down says its
    /// filter's pattern from there: red is red, and blue blue.
    #[test]
    fn an_x_trans_dng_is_read_from_its_active_area() {
        const X: [&[u8; 6]; 6] = [
            b"GBGGRG", b"RGRBGB", b"GBGGRG", b"GRGGBG", b"BGBRGR", b"GRGGBG",
        ];
        const TOP: u32 = 5;
        let site = |x: u32, y: u32| match X[(y % 6) as usize][(x % 6) as usize] {
            b'R' => 0u8,
            b'G' => 1,
            _ => 2,
        };
        let (w, h) = (48u32, 48 + TOP);
        let dng = sample::dng(w, h, 4095, [1.0; 3], |x, y| {
            let colour = if x < w / 2 {
                [0.7, 0.2, 0.05]
            } else {
                [0.05, 0.2, 0.7]
            };
            [colour[site(x, (y + 6 - TOP) % 6) as usize]; 3]
        });
        // The same directory, written again at the end with the pattern and
        // the area an X-Trans has.
        let at = |i: usize, n: usize| -> usize {
            (0..n).fold(0, |v, k| v | (dng[i + k] as usize) << (8 * k))
        };
        let dir = at(4, 4);
        let mut entries: Vec<[u8; 12]> = (0..at(dir, 2))
            .map(|i| dng[dir + 2 + 12 * i..][..12].try_into().unwrap())
            .collect();
        let mut out = dng.clone();
        let mut put = |tag: u16, kind: u16, count: u32, value: Vec<u8>| {
            let mut e = [0u8; 12];
            e[..2].copy_from_slice(&tag.to_le_bytes());
            e[2..4].copy_from_slice(&kind.to_le_bytes());
            e[4..8].copy_from_slice(&count.to_le_bytes());
            if value.len() <= 4 {
                e[8..8 + value.len()].copy_from_slice(&value);
            } else {
                e[8..].copy_from_slice(&(out.len() as u32).to_le_bytes());
                out.extend_from_slice(&value);
            }
            entries.retain(|x| x[..2] != tag.to_le_bytes());
            entries.push(e);
        };
        put(33421, 3, 2, vec![6, 0, 6, 0]);
        let pattern = (0..6).flat_map(|y| (0..6).map(move |x| site(x, y)));
        put(33422, 1, 36, pattern.collect());
        let area = [TOP, 0, h, w].into_iter().flat_map(|v| v.to_le_bytes());
        put(50829, 4, 4, area.collect());
        entries.sort_by_key(|e| u16::from_le_bytes([e[0], e[1]]));
        let new_dir = out.len() as u32;
        out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        out.extend(entries.iter().flatten());
        out.extend_from_slice(&[0; 4]);
        out[4..8].copy_from_slice(&new_dir.to_le_bytes());
        assert!(is_dng(&out));
        let photo = chitrakar_codecs::raw::unpack(&read(&out).unwrap()).unwrap();
        assert_eq!(photo.size(), (48, 48));
        let img = photo.develop(&chitrakar_doc::RawDevelop::default());
        let px = |x: usize| &img.rgba8[(24 * 48 + x) * 4..][..3];
        let (left, right) = (px(12), px(36));
        assert!(
            left[0] > left[2].saturating_add(60) && right[2] > right[0].saturating_add(60),
            "red {left:?}, blue {right:?}"
        );
    }

    #[test]
    fn a_dng_read_here_unpacks_to_the_photograph_the_codecs_wrote() {
        let dng = sample::dng(32, 16, 4095, [0.8, 1.0, 0.6], |x, _| {
            if x < 16 {
                [0.18; 3]
            } else {
                [0.6; 3]
            }
        });
        let packed = read(&dng).unwrap();
        let photo = chitrakar_codecs::raw::unpack(&packed).unwrap();
        assert_eq!(photo.size(), (32, 16));
        let img = photo.develop(&chitrakar_doc::RawDevelop::default());
        let p = &img.rgba8[(8 * 32 + 8) * 4..(8 * 32 + 8) * 4 + 3];
        assert!(
            p[0].abs_diff(p[1]) <= 2 && p[1].abs_diff(p[2]) <= 2,
            "grey as the camera balanced it: {p:?}"
        );
    }

    /// A linear DNG (no mosaic) whose black is set apart for each sample
    /// develops neutral: only the first sample's was read, and a red
    /// black under all three laid a teal veil over every shadow. Made by
    /// this project's own audit script: black on the left, grey 0.18.
    #[test]
    fn a_linear_dng_takes_each_sample_s_own_black() {
        let b64: String = [
            "SUkqABAKAABkANAHoA9kANAHoA9kANAHoA9kANAHoA9kANAHoA9kANAHoA9kANAHoA9kANAHoA9lF3w06S1lF3w06S",
            "1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1l",
            "F3w06S1lF3w06S1lF3w06S1kANAHoA9kANAHoA9kANAHoA9kANAHoA9kANAHoA9kANAHoA9kANAHoA9kANAHoA9lF3",
            "w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w0",
            "6S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1kANAHoA9kANAHoA9kANAHoA9kANAHoA9kANAHoA9kANAHoA9kANAHoA",
            "9kANAHoA9lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1l",
            "F3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1kANAHoA9kANAHoA9kANAHoA9kANAHoA9kANAHoA9kAN",
            "AHoA9kANAHoA9kANAHoA9lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w0",
            "6S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1kANAHoA9kANAHoA9kANAHoA9kANAHoA",
            "9kANAHoA9kANAHoA9kANAHoA9kANAHoA9lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1l",
            "F3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1kANAHoA9kANAHoA9kAN",
            "AHoA9kANAHoA9kANAHoA9kANAHoA9kANAHoA9kANAHoA9lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w0",
            "6S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1kANAHoA",
            "9kANAHoA9kANAHoA9kANAHoA9kANAHoA9kANAHoA9kANAHoA9kANAHoA9lF3w06S1lF3w06S1lF3w06S1lF3w06S1l",
            "F3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3",
            "w06S1kANAHoA9kANAHoA9kANAHoA9kANAHoA9kANAHoA9kANAHoA9kANAHoA9kANAHoA9lF3w06S1lF3w06S1lF3w0",
            "6S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S",
            "1lF3w06S1lF3w06S1kANAHoA9kANAHoA9kANAHoA9kANAHoA9kANAHoA9kANAHoA9kANAHoA9kANAHoA9lF3w06S1l",
            "F3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3",
            "w06S1lF3w06S1lF3w06S1lF3w06S1kANAHoA9kANAHoA9kANAHoA9kANAHoA9kANAHoA9kANAHoA9kANAHoA9kANAH",
            "oA9lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S",
            "1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1kANAHoA9kANAHoA9kANAHoA9kANAHoA9kANAHoA9kANAHoA9k",
            "ANAHoA9kANAHoA9lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3",
            "w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1kANAHoA9kANAHoA9kANAHoA9kANAHoA9kANAH",
            "oA9kANAHoA9kANAHoA9kANAHoA9lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S",
            "1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1kANAHoA9kANAHoA9kANAHoA9k",
            "ANAHoA9kANAHoA9kANAHoA9kANAHoA9kANAHoA9lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3",
            "w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1kANAHoA9kANAH",
            "oA9kANAHoA9kANAHoA9kANAHoA9kANAHoA9kANAHoA9kANAHoA9lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S",
            "1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1k",
            "ANAHoA9kANAHoA9kANAHoA9kANAHoA9kANAHoA9kANAHoA9kANAHoA9kANAHoA9lF3w06S1lF3w06S1lF3w06S1lF3",
            "w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w0",
            "6S1lF3w06S1kANAHoA9kANAHoA9kANAHoA9kANAHoA9kANAHoA9kANAHoA9kANAHoA9kANAHoA9lF3w06S1lF3w06S",
            "1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1lF3w06S1l",
            "F3w06S1lF3w06S1lF3w06S0BAAAA+gAAADgAAAAKAAAAMjAyNjoxMTozMCAxMDoxMToxMgAyAAAAAQAAAAUAmoIFAA",
            "EAAAAICQAAnYIFAAEAAAAQCQAAJ4gDAAEAAACQAQAAA5ACABQAAAAYCQAACpIFAAEAAAAsCQAAAAAAABAAEAAQAENo",
            "aXRyYWthcgBBdWRpdCBDYW0AQ2hpdHJha2FyIEF1ZGl0IENhbQBkAAAA0AcAAKAPAACVfgAAECcAAPXD//8QJwAAh+",
            "z//xAnAAAj2v//ECcAAEhJAAAQJwAAoAEAABAnAAAsAgAAECcAAAj4//8QJwAATCkAABAnAAAgoQcAQEIPAEBCDwBA",
            "Qg8AYK4KAEBCDwAYAP4ABAABAAAAAAAAAAABBAABAAAAGAAAAAEBBAABAAAAEAAAAAIBAwADAAAAdgkAAAMBAwABAA",
            "AAAQAAAAYBAwABAAAATIgAAA8BAgAKAAAAfAkAABABAgAKAAAAhgkAABEBBAABAAAACAAAABIBAwABAAAAAQAAABUB",
            "AwABAAAAAwAAABYBBAABAAAAEAAAABcBBAABAAAAAAkAABwBAwABAAAAAQAAAGmHBAABAAAANAkAABLGAQAEAAAAAQ",
            "QAABPGAQAEAAAAAQEAABTGAgAUAAAAkAkAABnGAwACAAAAAQABABrGBAADAAAApAkAAB3GBAABAAAA//8AACHGCgAJ",
            "AAAAsAkAACjGBQADAAAA+AkAAFrGAwABAAAAFQAAAAAAAAA=",
        ]
        .concat();
        let dng = decode64(&b64);
        let packed = read(&dng).unwrap();
        let photo = chitrakar_codecs::raw::unpack(&packed).unwrap();
        let img = photo.develop(&chitrakar_doc::RawDevelop::default());
        let w = photo.size().0 as usize;
        for x in [3usize, 16] {
            let i = (8 * w + x) * 4;
            let p = &img.rgba8[i..i + 3];
            assert!(
                p[0].abs_diff(p[1]) <= 4 && p[1].abs_diff(p[2]) <= 4,
                "neutral at {x}: {p:?}"
            );
        }
    }

    fn decode64(s: &str) -> Vec<u8> {
        let table = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let (mut out, mut acc, mut bits) = (Vec::new(), 0u32, 0);
        for c in s.bytes().filter(|c| *c != b'=') {
            acc = acc << 6 | table.iter().position(|t| *t == c).unwrap() as u32;
            bits += 6;
            if bits >= 8 {
                bits -= 8;
                out.push((acc >> bits) as u8);
            }
        }
        out
    }

    #[test]
    fn what_is_not_a_raw_file_is_said_so() {
        assert!(read(b"not a raw file at all").is_err());
        let mut cr3 = vec![0, 0, 0, 24];
        cr3.extend_from_slice(b"ftypcrx ");
        cr3.resize(64, 0);
        assert!(read(&cr3).is_err(), "a CR3 that is only its first bytes");
    }

    #[test]
    fn a_file_that_does_not_say_its_balance_is_balanced_for_daylight() {
        // A camera that sees in sRGB's own primaries sees daylight as
        // white already: no gain on any colour.
        let srgb = [
            3.240_454,
            -1.537_139,
            -0.498_531_4,
            -0.969_266,
            1.876_010_8,
            0.041_556,
            0.055_643_4,
            -0.204_025_9,
            1.057_225_2,
            0.0,
            0.0,
            0.0,
        ];
        let wb = daylight(&srgb).unwrap();
        for v in &wb[..3] {
            assert!((v - 1.0).abs() < 0.01, "{wb:?}");
        }
        assert!(wb[3].is_nan(), "three colours, not four");
        // Kodak's DCS760C, whose files say nothing of it: blue wants most.
        let dcs = [
            1.6623, -0.6309, -0.1411, -0.4344, 1.3923, 0.0323, 0.2285, 0.0274, 0.2926, 0.0, 0.0,
            0.0,
        ];
        let wb = daylight(&dcs).unwrap();
        assert!(
            wb[2] > wb[0] && wb[0] > wb[1] && (wb[1] - 1.0).abs() < 1e-6,
            "{wb:?}"
        );
        // A fourth colour is given its gain too; no matrix, no guess.
        let mut four = srgb;
        four[9..].copy_from_slice(&[0.5, 0.5, 0.0]);
        assert!(daylight(&four).unwrap()[3].is_finite());
        assert!(daylight(&[0.0; 12]).is_none());
    }

    /// Real files, when `CHITRAKAR_TEST_RAW` names a folder of them: each
    /// reads, unpacks and develops to a photograph of its own size.
    /// A TIFF of two directories, the first pointing at a Kodak's own
    /// (0xFE00) holding its preset number and the presets.
    fn kodak_tiff(little: bool, preset: u8, tables: &[(u16, [u32; 3])]) -> Vec<u8> {
        let u16b = |v: u16| {
            if little {
                v.to_le_bytes()
            } else {
                v.to_be_bytes()
            }
        };
        let u32b = |v: u32| {
            if little {
                v.to_le_bytes()
            } else {
                v.to_be_bytes()
            }
        };
        let mut out = if little {
            b"II*\0".to_vec()
        } else {
            b"MM\0*".to_vec()
        };
        out.extend(u32b(8));
        // The first directory: one entry, then no next.
        out.extend(u16b(1));
        let kodak_at = 8 + 2 + 12 + 4;
        out.extend(u16b(0xFE00));
        out.extend(u16b(4));
        out.extend(u32b(1));
        out.extend(u32b(kodak_at));
        out.extend(u32b(0));
        // The Kodak directory, its values after it.
        let n = 1 + tables.len() as u32;
        let mut values_at = kodak_at + 2 + 12 * n + 4;
        out.extend(u16b(n as u16));
        out.extend(u16b(0xFA0D));
        out.extend(u16b(1));
        out.extend(u32b(1));
        out.extend([preset, 0, 0, 0]);
        for (tag, _) in tables {
            out.extend(u16b(*tag));
            out.extend(u16b(4));
            out.extend(u32b(3));
            out.extend(u32b(values_at));
            values_at += 12;
        }
        out.extend(u32b(0));
        for (_, v) in tables {
            for x in v {
                out.extend(u32b(*x));
            }
        }
        out
    }

    /// A RAF as far as its lens corrections: the header's pointer at
    /// 100 to a TIFF whose one directory points at the RAF's own (0xF000),
    /// which holds the three tags as signed rationals.
    fn raf_with(tags: &[(u16, Vec<(i32, i32)>)]) -> Vec<u8> {
        raf_cropped(tags, None)
    }

    /// The same, holding a JPEG whose EXIF maker note says the crop mode.
    fn raf_cropped(tags: &[(u16, Vec<(i32, i32)>)], crop: Option<u16>) -> Vec<u8> {
        let mut out = b"FUJIFILMCCD-RAW 0201FF383501".to_vec();
        out.resize(104, 0);
        let base = 128u32;
        out[100..104].copy_from_slice(&base.to_be_bytes());
        out.resize(base as usize, 0);
        let le = |v: u32| v.to_le_bytes();
        let mut tiff = b"II*\0".to_vec();
        tiff.extend(le(8));
        // The first directory: one entry, the RAF's own.
        tiff.extend(1u16.to_le_bytes());
        let fuji_at = 8 + 2 + 12 + 4;
        tiff.extend(0xF000u16.to_le_bytes());
        tiff.extend(4u16.to_le_bytes());
        tiff.extend(le(1));
        tiff.extend(le(fuji_at));
        tiff.extend(le(0));
        let n = tags.len() as u32;
        let mut values_at = fuji_at + 2 + 12 * n + 4;
        tiff.extend((n as u16).to_le_bytes());
        for (tag, values) in tags {
            tiff.extend(tag.to_le_bytes());
            tiff.extend(10u16.to_le_bytes());
            tiff.extend(le(values.len() as u32));
            tiff.extend(le(values_at));
            values_at += 8 * values.len() as u32;
        }
        tiff.extend(le(0));
        for (_, values) in tags {
            for (n, d) in values {
                tiff.extend(n.to_le_bytes());
                tiff.extend(d.to_le_bytes());
            }
        }
        out.extend(tiff);
        if let Some(mode) = crop {
            // A JPEG that is only its EXIF: big-endian TIFF, IFD0 with an
            // EXIF directory, which holds the maker note.
            let be16 = |v: u16| v.to_be_bytes();
            let be32 = |v: u32| v.to_be_bytes();
            let mut note = b"FUJIFILM".to_vec();
            note.extend(12u32.to_le_bytes());
            note.extend(1u16.to_le_bytes());
            note.extend(0x104Du16.to_le_bytes());
            note.extend(3u16.to_le_bytes());
            note.extend(1u32.to_le_bytes());
            note.extend([mode.to_le_bytes()[0], mode.to_le_bytes()[1], 0, 0]);
            note.extend(0u32.to_le_bytes());
            let mut t = b"MM\0*".to_vec();
            t.extend(be32(8));
            t.extend(be16(1));
            t.extend(be16(0x8769));
            t.extend(be16(4));
            t.extend(be32(1));
            t.extend(be32(8 + 18));
            t.extend(be32(0));
            t.extend(be16(1));
            t.extend(be16(0x927C));
            t.extend(be16(7));
            t.extend(be32(note.len() as u32));
            t.extend(be32(8 + 18 + 18));
            t.extend(be32(0));
            t.extend(note);
            let mut jpeg = vec![0xFF, 0xD8, 0xFF, 0xE1, 0, 0];
            jpeg.extend(b"Exif\0\0");
            jpeg.extend(t);
            let at = out.len() as u32;
            out[84..88].copy_from_slice(&at.to_be_bytes());
            out[88..92].copy_from_slice(&(jpeg.len() as u32).to_be_bytes());
            out.extend(jpeg);
        }
        out
    }

    #[test]
    fn a_fujis_lens_corrections_are_read_in_either_layout() {
        // X-Trans IV and V: nine radii.
        let radii: Vec<(i32, i32)> = (1..=9).map(|k| (k * 100, 900)).collect();
        let head = |n: usize| vec![(4000, n as i32)];
        let d: Vec<(i32, i32)> = [
            head(9),
            radii.clone(),
            (1..=9).map(|k| (-k * 6553, 65536)).collect(),
        ]
        .concat();
        let c: Vec<(i32, i32)> = [
            head(9),
            radii.clone(),
            (1..=9).map(|k| (k * 3, 65536)).collect(),
            (1..=9).map(|k| (-k * 2, 65536)).collect(),
            // A twenty-ninth value the files carry and nothing reads.
            vec![(0, 1)],
        ]
        .concat();
        let v: Vec<(i32, i32)> = [
            head(9),
            radii.clone(),
            (1..=9).map(|k| (204800 - k * 4096, 2048)).collect(),
        ]
        .concat();
        let file = raf_with(&[
            (0xF00B, d.clone()),
            (0xF00F, c.clone()),
            (0xF010, v.clone()),
        ]);
        let lens = fuji_lens(&file).unwrap();
        assert_eq!(lens.radii.len(), 9);
        assert!((lens.radii[8] - 1.0).abs() < 1e-6);
        assert!(
            (lens.distortion[0] + 0.1).abs() < 1e-3,
            "{:?}",
            lens.distortion
        );
        assert!((lens.red[2] - 9.0 / 65536.0).abs() < 1e-7);
        assert!((lens.blue[2] + 6.0 / 65536.0).abs() < 1e-7);
        assert!((lens.light[0] - 98.0).abs() < 1e-3, "{:?}", lens.light);
        // Earlier cameras: eleven radii from nought, chromatic
        // aberration's first left out.
        let radii: Vec<(i32, i32)> = (0..=10).map(|k| (k, 10)).collect();
        let d: Vec<(i32, i32)> = [
            head(11),
            radii.clone(),
            (0..=10).map(|k| (k * 15, 1000)).collect(),
        ]
        .concat();
        let c: Vec<(i32, i32)> = [
            head(10),
            radii[1..].to_vec(),
            (1..=10).map(|k| (k * 100, 1_000_000)).collect(),
            (1..=10).map(|k| (-k * 50, 1_000_000)).collect(),
        ]
        .concat();
        let v: Vec<(i32, i32)> = [
            head(11),
            radii.clone(),
            (0..=10).map(|k| (10000 - k * 60, 100)).collect(),
        ]
        .concat();
        let file = raf_with(&[
            (0xF00B, d.clone()),
            (0xF00F, c.clone()),
            (0xF010, v.clone()),
        ]);
        let lens = fuji_lens(&file).unwrap();
        assert_eq!(lens.radii.len(), 11);
        assert_eq!((lens.red[0], lens.blue[0]), (0.0, 0.0));
        assert!((lens.red[1] - 0.0001).abs() < 1e-7 && (lens.blue[10] + 0.0005).abs() < 1e-7);
        assert!((lens.distortion[10] - 0.15).abs() < 1e-6 && (lens.light[10] - 94.0).abs() < 1e-4);
        // Cut short anywhere, nothing rather than a panic; and radii that
        // disagree between the tags are nothing too.
        for end in 0..file.len() {
            let _ = fuji_lens(&file[..end]);
        }
        let mut wrong = c.clone();
        wrong[3] = (1, 3);
        let mismatched = raf_with(&[(0xF00B, d.clone()), (0xF00F, wrong), (0xF010, v.clone())]);
        assert_eq!(fuji_lens(&mismatched), None);
        assert_eq!(fuji_lens(b"FUJIFILM"), None);
        // Through the 1.25 crop (2, 4) the radii are the crop's; at full
        // frame (0) and the teleconverter (8), as written.
        let tags = [(0xF00B, d), (0xF00F, c), (0xF010, v)];
        let full = fuji_lens(&raf_cropped(&tags, Some(0))).unwrap();
        assert_eq!(full, lens);
        for (mode, k) in [(2u16, 1.25f32), (4, 1.25), (8, 1.0)] {
            let file = raf_cropped(&tags, Some(mode));
            assert_eq!(fuji_crop_mode(&file), Some(mode));
            let got = fuji_lens(&file).unwrap();
            for (a, b) in got.radii.iter().zip(&lens.radii) {
                assert!((a - b * k).abs() < 1e-6, "mode {mode}: {a} against {b}");
            }
            assert_eq!(got.distortion, lens.distortion);
        }
        let file = raf_cropped(&tags, Some(2));
        for end in 0..file.len() {
            let _ = fuji_crop_mode(&file[..end]);
        }
    }

    #[test]
    fn how_a_photograph_was_taken_is_packed_for_its_lens_to_be_found() {
        let file = chitrakar_codecs::develop::sample::dng(8, 8, 4095, [1.0; 3], |_, _| [0.5; 3]);
        let photo = chitrakar_codecs::raw::unpack(&read(&file).unwrap()).unwrap();
        let shot = photo.shot().expect("version 4 says how it was taken");
        assert_eq!(shot.lens_model, "Test 35mm f/2");
        assert_eq!(shot.lens_make, "Chitrakar");
        assert_eq!((shot.focal, shot.aperture, shot.distance), (35.0, 4.0, 0.0));
        assert!(!shot.camera_model.is_empty());
        // And version 5 the rest, for a JPEG made from it to carry.
        assert_eq!(shot.exposure, [1, 250]);
        assert_eq!(shot.iso, 400);
        assert_eq!(shot.bias, [-2, 3]);
        assert_eq!(shot.taken, "2026:10:31 16:42:07");
        let c = shot.capture();
        assert_eq!(
            (c.exposure, c.aperture, c.focal, c.iso),
            (Some([1, 250]), Some([40, 10]), Some([350, 10]), 400)
        );
    }

    #[test]
    fn a_dngs_opcode_lists_are_found_with_its_raw_picture() {
        // IFD0 a preview (NewSubFileType 1) pointing at one SubIFD, the
        // full-size picture (0), which holds lists 2 and 3.
        let le16 = |v: u16| v.to_le_bytes();
        let le32 = |v: u32| v.to_le_bytes();
        let (two, three) = (b"list two".to_vec(), b"the third list".to_vec());
        let mut f = b"II*\0".to_vec();
        f.extend(le32(8));
        let entry = |f: &mut Vec<u8>, tag: u16, ty: u16, count: u32, value: u32| {
            f.extend(le16(tag));
            f.extend(le16(ty));
            f.extend(le32(count));
            f.extend(le32(value));
        };
        let sub = 8 + 2 + 2 * 12 + 4;
        f.extend(le16(2));
        entry(&mut f, 254, 4, 1, 1);
        entry(&mut f, 330, 4, 1, sub);
        f.extend(le32(0));
        let data = sub + 2 + 3 * 12 + 4;
        f.extend(le16(3));
        entry(&mut f, 254, 4, 1, 0);
        entry(&mut f, 51009, 7, two.len() as u32, data);
        entry(
            &mut f,
            51022,
            7,
            three.len() as u32,
            data + two.len() as u32,
        );
        f.extend(le32(0));
        f.extend(&two);
        f.extend(&three);
        assert_eq!(dng_opcodes(&f), (two, three));
        for end in 0..f.len() {
            let _ = dng_opcodes(&f[..end]);
        }
        assert_eq!(dng_opcodes(b"not a tiff"), (vec![], vec![]));
    }

    /// A sample DNG with entries of its first directory taken out and
    /// others put in, the directory written afresh at the file's end.
    fn retagged(dng: &[u8], out: &[u16], put: &[(u16, u16, u32, Vec<u8>)]) -> Vec<u8> {
        let mut f = dng.to_vec();
        let word = |at: usize| u16::from_le_bytes([dng[at], dng[at + 1]]);
        let mut entries: Vec<(u16, Vec<u8>)> = (0..word(8) as usize)
            .map(|i| dng[10 + 12 * i..22 + 12 * i].to_vec())
            .map(|e| (u16::from_le_bytes([e[0], e[1]]), e))
            .filter(|(tag, _)| !out.contains(tag) && !put.iter().any(|p| p.0 == *tag))
            .collect();
        for (tag, ty, count, value) in put {
            let mut e = [tag.to_le_bytes(), ty.to_le_bytes()].concat();
            e.extend(count.to_le_bytes());
            if value.len() <= 4 {
                e.extend(value);
                e.resize(12, 0);
            } else {
                e.extend((f.len() as u32).to_le_bytes());
                f.extend(value);
            }
            entries.push((*tag, e));
        }
        entries.sort_by_key(|(tag, _)| *tag);
        let at = f.len() as u32;
        f[4..8].copy_from_slice(&at.to_le_bytes());
        f.extend((entries.len() as u16).to_le_bytes());
        entries.iter().for_each(|(_, e)| f.extend(e));
        f.extend([0; 4]);
        f
    }

    fn rationals(v: &[f32]) -> Vec<u8> {
        v.iter()
            .flat_map(|v| [(v * 1e6) as u32, 1_000_000].map(u32::to_le_bytes).concat())
            .collect()
    }

    /// The middle of a photograph, as it is developed.
    fn middle(dng: &[u8]) -> [u8; 3] {
        let photo = chitrakar_codecs::raw::unpack(&read(dng).unwrap()).unwrap();
        let img = photo.develop(&chitrakar_doc::RawDevelop::default());
        let at = (img.height / 2 * img.width + img.width / 2) as usize * 4;
        img.rgba8[at..at + 3].try_into().unwrap()
    }

    /// A white given as a chromaticity is the light's, whatever light the
    /// matrix was measured under, and through the analogue balance where
    /// there is one: a grey card under tungsten is grey.
    #[test]
    fn a_dng_s_white_may_be_a_chromaticity() {
        let (x, y) = (0.4476f32, 0.4074);
        let xyz = [x / y, 1.0, (1.0 - x - y) / y];
        let m = [
            [3.2405, -1.5371, -0.4985],
            [-0.9693, 1.876, 0.0416],
            [0.0556, -0.204, 1.0572],
        ];
        let seen = m.map(|r: [f32; 3]| (0..3).map(|k| r[k] * xyz[k]).sum::<f32>());
        for (light, gains) in [
            (21u16, [1.0f32; 3]),
            (20, [1.0; 3]),
            (17, [1.0; 3]),
            (17, [0.8, 1.0, 1.6]),
        ] {
            let seen = [0, 1, 2].map(|i| seen[i] * gains[i]);
            let most = seen.iter().copied().fold(0.0, f32::max);
            let dng = sample::dng(32, 16, 4095, seen.map(|v| v / most), |_, _| [0.4; 3]);
            let dng = retagged(
                &dng,
                &[50728],
                &[
                    (50729, 5, 2, rationals(&[x, y])),
                    (50727, 5, 3, rationals(&gains)),
                    (50778, 3, 1, light.to_le_bytes().to_vec()),
                ],
            );
            let p = middle(&dng);
            assert!(
                p[0].abs_diff(p[1]) <= 3 && p[1].abs_diff(p[2]) <= 3,
                "a light of {light}: {p:?}"
            );
        }
    }

    /// How this one camera differs from its kind is laid on the matrix it
    /// is given with, where the two say they were made for each other.
    #[test]
    fn a_dng_s_own_calibration_is_laid_on_its_matrix() {
        let light = (50778u16, 3u16, 1u32, 21u16.to_le_bytes().to_vec());
        let plain = sample::dng(32, 16, 4095, [1.0; 3], |_, _| [0.5, 0.3, 0.2]);
        let plain = retagged(&plain, &[], &[light]);
        let own = rationals(&[1.3, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.8]);
        let calibrated = retagged(&plain, &[], &[(50723, 5, 9, own.clone())]);
        let matrix = |dng: &[u8]| {
            let source = rawler::rawsource::RawSource::new_from_slice(dng);
            let mut raw = rawler::decode(&source, &Default::default()).unwrap();
            correct(&mut raw, dng);
            raw.color_matrix.values().next().unwrap().clone()
        };
        let (was, now) = (matrix(&plain), matrix(&calibrated));
        for (i, (was, now)) in was.iter().zip(&now).enumerate() {
            let by = [1.3, 1.0, 0.8][i / 3];
            assert!((was * by - now).abs() < 1e-4, "{i}: {was} by {by} is {now}");
        }
        // One made for another profile's matrices is not laid on these.
        let other = retagged(
            &plain,
            &[],
            &[(50723, 5, 9, own), (50931, 2, 4, b"abc\0".to_vec())],
        );
        assert_eq!(matrix(&other), was);
    }

    /// The raw picture is the one that is read, whatever is listed before
    /// it: a mask of its size, a depth map, one already enhanced.
    #[test]
    fn a_dng_with_a_mask_before_its_raw_picture_is_read() {
        let plain = sample::dng(32, 16, 4095, [1.0; 3], |_, _| [0.5, 0.3, 0.2]);
        for kind in [4u32, 8, 16, 65540] {
            // The raw picture's directory second, after one of a mask.
            let mut dng = plain.clone();
            let raw_at = dng[4..8].to_vec();
            let pixels = dng.len() as u32;
            dng.extend(vec![255u8; 32 * 16]);
            let at = dng.len() as u32;
            let long = |v: u32| (4u16, v);
            let entries = [
                (254u16, long(kind)),
                (256, long(32)),
                (257, long(16)),
                (258, long(8)),
                (259, long(1)),
                (262, long(4)),
                (273, long(pixels)),
                (277, long(1)),
                (278, long(16)),
                (279, long(32 * 16)),
                (50706, (1, u32::from_le_bytes([1, 4, 0, 0]))),
            ];
            dng.extend((entries.len() as u16).to_le_bytes());
            for (tag, (ty, v)) in entries {
                dng.extend(tag.to_le_bytes());
                dng.extend(ty.to_le_bytes());
                dng.extend(if ty == 1 { 4u32 } else { 1 }.to_le_bytes());
                dng.extend(v.to_le_bytes());
            }
            dng.extend(&raw_at);
            dng[4..8].copy_from_slice(&at.to_le_bytes());
            let alone = raw_picture_alone(&dng).expect("the mask passed over");
            assert_eq!(alone.len(), dng.len());
            assert_eq!(alone[at as usize + 10], kind as u8 | 1);
        }
        assert!(raw_picture_alone(&plain).is_none());
    }

    /// What rawler would read as another picture is said not to be read.
    #[test]
    fn a_dng_kept_in_a_way_not_read_is_refused_in_words() {
        let plain = sample::dng(32, 16, 4095, [1.0; 3], |_, _| [0.5, 0.3, 0.2]);
        assert!(beyond_reading(&plain).is_ok());
        let planes = retagged(
            &plain,
            &[],
            &[
                (262, 3, 1, 34892u16.to_le_bytes().to_vec()),
                (277, 3, 1, vec![3, 0]),
                (284, 3, 1, vec![2, 0]),
            ],
        );
        let said = read(&planes).unwrap_err();
        assert!(said.contains("plane by plane"), "{said}");
        for (every, refused) in [(16u8, true), (0, false)] {
            let mut dng = plain.clone();
            let at = dng.len() as u32;
            dng.extend([0xff, 0xd8, 0xff, 0xdd, 0, 4, 0, every, 0xff, 0xda, 0, 2]);
            let dng = retagged(
                &dng,
                &[],
                &[
                    (259, 3, 1, vec![7, 0]),
                    (273, 4, 1, at.to_le_bytes().to_vec()),
                ],
            );
            let said = beyond_reading(&dng);
            assert_eq!(said.is_err(), refused, "{said:?}");
        }
        // One said to start again only once it is over never does.
        for (side, refused) in [(4u8, false), (5, true)] {
            let head = [0xff, 0xd8, 0xff, 0xdd, 0, 4, 0, 16, 0xff, 0xc3, 0, 11, 14];
            let size = [0, side, 0, 4, 1, 1, 0x11, 0, 0xff, 0xda, 0, 2];
            let jpeg = [&head[..], &size[..]].concat();
            assert_eq!(starts_again(&jpeg, 0), refused, "{side} rows");
        }
    }

    /// A DNG says its own filter and black, whichever camera it is of:
    /// what is put right for a camera's own files is not for its DNGs.
    #[test]
    fn a_known_camera_s_dng_is_read_as_it_says() {
        let card = |_: u32, _: u32| [0.6, 0.2, 0.2];
        let plain = sample::dng(32, 16, 4095, [1.0; 3], card);
        let want = middle(&plain);
        assert!(want[0] > want[1] + 40, "{want:?}");
        for (make, model) in [
            (
                "EASTMAN KODAK COMPANY",
                "KODAK EASYSHARE Z981 DIGITAL CAMERA",
            ),
            ("Kodak", "EasyShare Z981"),
            ("OLYMPUS CORPORATION", "E-10"),
            ("Olympus", "E-10"),
        ] {
            let text = |s: &str| [s.as_bytes(), b"\0"].concat();
            let (make, model) = (text(make), text(model));
            let named = retagged(
                &plain,
                &[],
                &[
                    (271, 2, make.len() as u32, make.clone()),
                    (272, 2, model.len() as u32, model.clone()),
                ],
            );
            assert_eq!(middle(&named), want, "{model:?}");
        }
        // A black of its own on a Canon 1000D's: said to be nought by its
        // white alone, it was kept as nought.
        let canon = |s: &str| [s.as_bytes(), b"\0"].concat();
        let (make, model) = (canon("Canon"), canon("Canon EOS 1000D"));
        let dark = retagged(
            &plain,
            &[],
            &[
                (271, 2, make.len() as u32, make),
                (272, 2, model.len() as u32, model),
                (50714, 3, 1, 700u16.to_le_bytes().to_vec()),
            ],
        );
        let same = retagged(&plain, &[], &[(50714, 3, 1, 700u16.to_le_bytes().to_vec())]);
        assert_eq!(middle(&dark), middle(&same));
        assert!(middle(&dark)[1] < want[1]);
    }

    /// A sensor with no filter over it, its DNG saying BlackIsZero.
    #[test]
    fn a_grey_sensor_s_dng_is_read() {
        let dng = sample::dng(32, 16, 4095, [1.0; 3], |_, _| [0.4; 3]);
        let grey = retagged(&dng, &[33421, 33422], &[(262, 3, 1, vec![1, 0])]);
        assert_eq!(middle(&grey), middle(&dng));
        // Its white said below the sensor's top, a blown sky above it.
        let high = retagged(&dng, &[], &[(50717, 4, 1, 1200u32.to_le_bytes().to_vec())]);
        assert!(read(&high).is_ok());
    }

    #[test]
    fn a_file_whose_values_pass_its_white_is_refused() {
        let mut dng =
            chitrakar_codecs::develop::sample::dng(40, 20, 4095, [1.0; 3], |_, _| [0.8; 3]);
        assert!(read(&dng).is_ok());
        // Its white level (50717, a long) said to be a quarter of what it is.
        let at = dng
            .windows(4)
            .position(|w| w == [0x1D, 0xC6, 4, 0])
            .expect("the white level's entry");
        dng[at + 8..at + 12].copy_from_slice(&1000u32.to_le_bytes());
        let said = read(&dng).unwrap_err();
        assert!(said.contains("not read as they are"), "{said}");
    }

    #[test]
    fn two_matrices_are_blended_by_the_light_the_photograph_was_taken_under() {
        use rawler::imgop::xyz::Illuminant;
        let daylight = vec![0.70, -0.20, -0.05, -0.30, 1.10, 0.20, -0.05, 0.15, 0.60];
        let tungsten = vec![0.90, -0.35, -0.10, -0.40, 1.25, 0.15, -0.10, 0.25, 0.45];
        let matrices = std::collections::HashMap::from([
            (Illuminant::D65, daylight.clone()),
            (Illuminant::A, tungsten.clone()),
        ]);
        // What a grey reads as under a light of white `xyz`, through
        // `m`, as a white balance (green as one).
        let wb_under = |m: &[f32], xyz: [f32; 3]| {
            let n: Vec<f32> = (0..3)
                .map(|i| (0..3).map(|j| m[i * 3 + j] * xyz[j]).sum())
                .collect();
            [n[1] / n[0], 1.0, n[1] / n[2], f32::NAN]
        };
        for (m, white) in [
            (&daylight, [0.9505, 1.0, 1.089]),
            (&tungsten, [1.0985, 1.0, 0.3558]),
        ] {
            let got = as_shot_matrix(&matrices, &wb_under(m, white)).unwrap();
            for (a, b) in got.iter().zip(m.iter()) {
                assert!((a - b).abs() < 0.02, "{got:?} against {m:?}");
            }
        }
        // One matrix is not blended.
        let one = std::collections::HashMap::from([(Illuminant::D65, daylight.clone())]);
        assert_eq!(as_shot_matrix(&one, &[2.0, 1.0, 1.5, f32::NAN]), None);
    }

    #[test]
    fn a_kodaks_balance_is_the_preset_it_says_it_used() {
        let tables = [
            (0xFA25, [120576, 65536, 125184]),
            (0xFA29, [101376, 65536, 128256]),
            (0xFA2A, [169984, 65536, 86784]),
        ];
        for little in [true, false] {
            let wb = kodak_balance(&kodak_tiff(little, 0, &tables)).unwrap();
            assert_eq!(wb[..3], [120576.0 / 65536.0, 1.0, 125184.0 / 65536.0]);
            let wb = kodak_balance(&kodak_tiff(little, 3, &tables)).unwrap();
            assert_eq!(wb[..3], [101376.0 / 65536.0, 1.0, 128256.0 / 65536.0]);
            let wb = kodak_balance(&kodak_tiff(little, 6, &tables)).unwrap();
            assert_eq!(wb[..3], [169984.0 / 65536.0, 1.0, 86784.0 / 65536.0]);
            // A preset with no table, one the file does not have, and a
            // number past the end are no balance, not somebody else's.
            assert_eq!(kodak_balance(&kodak_tiff(little, 4, &tables)), None);
            assert_eq!(kodak_balance(&kodak_tiff(little, 1, &tables)), None);
            assert_eq!(kodak_balance(&kodak_tiff(little, 9, &tables)), None);
        }
        // Cut short anywhere before the preset's own values end, it is
        // nothing rather than a panic; past there, the preset.
        let whole = kodak_tiff(true, 0, &tables);
        let needed = whole.len() - 24;
        for end in 0..whole.len() {
            let got = kodak_balance(&whole[..end]);
            if end < needed {
                assert_eq!(got, None, "cut at {end}");
            } else {
                assert!(got.is_some(), "cut at {end}");
            }
        }
        assert_eq!(kodak_balance(b"not a tiff at all"), None);
    }

    #[test]
    fn real_cameras_files_read_when_there_are_some() {
        let Ok(dir) = std::env::var("CHITRAKAR_TEST_RAW") else {
            return;
        };
        for entry in std::fs::read_dir(dir).unwrap().flatten() {
            let path = entry.path();
            let name = path.to_string_lossy().to_string();
            if !chitrakar_codecs::raw::is_raw_name(&name) {
                continue;
            }
            let packed =
                read(&std::fs::read(&path).unwrap()).unwrap_or_else(|e| panic!("{name}: {e}"));
            let photo = chitrakar_codecs::raw::unpack(&packed).unwrap();
            let [k, _] = photo.as_shot_white();
            assert!((2500.0..12000.0).contains(&k), "{name}: as shot at {k} K");
        }
    }
}
