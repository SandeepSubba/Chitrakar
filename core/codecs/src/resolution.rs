//! The resolution a picture file says it was made at, so a picture
//! opened as a document keeps its printed size. Read for PNG (`pHYs`),
//! JPEG (JFIF's density), TIFF (`XResolution`) and Photoshop's own
//! (resource 1005). Left unread, the editor's own 300-dpi exports came
//! back at 72 and went out to a PDF four times too large.

/// Dots an inch, when the file says, within what a page may be set to.
pub fn picture_dpi(bytes: &[u8]) -> Option<f32> {
    let dpi = if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        png(bytes)
    } else if bytes.starts_with(&[0xff, 0xd8]) {
        jpeg(bytes)
    } else if crate::tiff_import::is_tiff(bytes) {
        tiff(bytes)
    } else if bytes.starts_with(b"8BPS") {
        psd(bytes)
    } else {
        None
    }?;
    if !dpi.is_finite() {
        return None;
    }
    // A metre's worth of pixels said whole is a hair off a round dpi —
    // and is rounded before it is judged: 9600 dpi written as pixels a
    // metre read back as 9600.006, past the most, and opened at 72.
    let near = dpi.round();
    let dpi = if (dpi - near).abs() < 0.05 {
        near
    } else {
        (dpi * 100.0).round() / 100.0
    };
    // Past the most a page can be (an @3x export of a 9600-dpi page), the
    // most: the nearest the page can say, where none opened it at 72.
    // Past ten times that, a number nothing was made at — a damaged or
    // hand-written file's — is none, as it was: read as the most, a
    // broken file opened as a 9600-dpi page.
    (1.0..=96_000.0).contains(&dpi).then_some(dpi.min(9600.0))
}

fn be32(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

fn be16(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes(b.get(at..at + 2)?.try_into().ok()?))
}

fn png(b: &[u8]) -> Option<f32> {
    let mut at = 8;
    while at + 8 <= b.len() {
        let len = be32(b, at)? as usize;
        let kind = b.get(at + 4..at + 8)?;
        if kind == b"IDAT" {
            return None;
        }
        if kind == b"pHYs" && len >= 9 {
            let x = be32(b, at + 8)?;
            // Unit 1 is the metre; 0 says only how wide a pixel is
            // against how tall.
            return (*b.get(at + 16)? == 1).then_some(x as f32 * 0.0254);
        }
        at = at.checked_add(12)?.checked_add(len)?;
    }
    None
}

fn jpeg(b: &[u8]) -> Option<f32> {
    // JFIF's when it says a unit; otherwise the camera's or the program's
    // own, in its EXIF. A JFIF header with no unit — libjpeg's and
    // Pillow's default — says nothing of the size, and a file marked 300
    // in its EXIF beside one opened at 72, where Photoshop and Pillow
    // read 300.
    let mut exif = None;
    let mut at = 2;
    while at + 4 <= b.len() {
        if b[at] != 0xff {
            break;
        }
        let marker = b[at + 1];
        // A fill byte before a marker, passed over (as in `exif`).
        if marker == 0xff {
            at += 1;
            continue;
        }
        // Where the picture begins, nothing more is said of its size.
        if marker == 0xda || marker == 0xd9 {
            break;
        }
        let len = be16(b, at + 2)? as usize;
        if marker == 0xe0 && b.get(at + 4..at + 9) == Some(b"JFIF\0") {
            let units = *b.get(at + 11)?;
            let x = be16(b, at + 12)? as f32;
            match units {
                1 => return Some(x),
                2 => return Some(x * 2.54),
                _ => {}
            }
        }
        if marker == 0xe1 && exif.is_none() && b.get(at + 4..at + 10) == Some(b"Exif\0\0") {
            let end = at.checked_add(2)?.checked_add(len)?.min(b.len());
            exif = b.get(at + 10..end).and_then(tiff);
        }
        at = at.checked_add(2)?.checked_add(len)?;
    }
    exif
}

fn tiff(b: &[u8]) -> Option<f32> {
    let little = b.starts_with(b"II");
    let u16_at = |at: usize| -> Option<u16> {
        let s: [u8; 2] = b.get(at..at.checked_add(2)?)?.try_into().ok()?;
        Some(if little {
            u16::from_le_bytes(s)
        } else {
            u16::from_be_bytes(s)
        })
    };
    let u32_at = |at: usize| -> Option<u32> {
        let s: [u8; 4] = b.get(at..at.checked_add(4)?)?.try_into().ok()?;
        Some(if little {
            u32::from_le_bytes(s)
        } else {
            u32::from_be_bytes(s)
        })
    };
    // A big one's offsets and counts are of eight bytes, and its entries
    // hold as many.
    let big = u16_at(2)? == 43;
    let long_at = |at: usize| -> Option<usize> {
        if !big {
            return Some(u32_at(at)? as usize);
        }
        let s: [u8; 8] = b.get(at..at.checked_add(8)?)?.try_into().ok()?;
        usize::try_from(if little {
            u64::from_le_bytes(s)
        } else {
            u64::from_be_bytes(s)
        })
        .ok()
    };
    // One directory: its resolution, whether it is a smaller copy of another
    // picture, and where the next is.
    let read = |ifd: usize| -> Option<(Option<f32>, bool, usize)> {
        let (count, first, wide, value) = if big {
            (long_at(ifd)?, ifd.checked_add(8)?, 20, 12)
        } else {
            (u16_at(ifd)? as usize, ifd.checked_add(2)?, 12, 8)
        };
        let (mut x, mut unit, mut small) = (None, 2u16, false);
        for k in 0..count.min(512) {
            let entry = first.checked_add(k * wide)?;
            let value = entry.checked_add(value)?;
            match u16_at(entry)? {
                // (Of two bytes in some, which come first.)
                254 if u16_at(entry.checked_add(2)?)? == 3 => small = u16_at(value)? & 1 == 1,
                254 => small = u32_at(value)? & 1 == 1,
                282 => {
                    let off = if big { value } else { long_at(value)? };
                    let (n, d) = (u32_at(off)?, u32_at(off.checked_add(4)?)?);
                    if d > 0 {
                        x = Some(n as f32 / d as f32);
                    }
                }
                296 => unit = u16_at(value)?,
                _ => {}
            }
        }
        let next = count
            .checked_mul(wide)
            .and_then(|n| first.checked_add(n))
            .and_then(long_at)
            .unwrap_or(0);
        let x = match unit {
            2 => x,
            3 => x.map(|v| v * 2.54),
            _ => None,
        };
        Some((x, small, next))
    };
    // Of the picture that is read (`tiff_import`): past those that say they
    // are a smaller copy, or the first where all of them do.
    let start = long_at(if big { 8 } else { 4 })?;
    let (first, mut small, mut next) = read(start)?;
    let mut x = first;
    for _ in 0..64 {
        if !small || next == 0 {
            break;
        }
        let Some(there) = read(next) else { break };
        (x, small, next) = there;
    }
    if small {
        first
    } else {
        x
    }
}

fn psd(b: &[u8]) -> Option<f32> {
    let colour = be32(b, 26)? as usize;
    let at = 30usize.checked_add(colour)?;
    let len = be32(b, at)? as usize;
    let (mut p, end) = (at + 4, at.checked_add(4)?.checked_add(len)?.min(b.len()));
    while p + 12 <= end {
        // (Another program's among them passed over, as `psd` does.)
        if !matches!(
            b.get(p..p + 4)?,
            b"8BIM" | b"MeSa" | b"AgHg" | b"PHUT" | b"DCSR"
        ) {
            return None;
        }
        let id = be16(b, p + 4)?;
        let name = *b.get(p + 6)? as usize;
        // The name's length byte and the name, made even.
        let named = (1 + name + 1) & !1;
        let size_at = p + 6 + named;
        let size = be32(b, size_at)? as usize;
        let data = size_at + 4;
        // Kept per inch whatever unit it is shown in: the unit only says
        // how Photoshop shows it. Read as centimetres, a file shown in
        // them opened at 762 dpi for 300.
        if id == 1005 && size >= 16 {
            return Some(be32(b, data)? as f32 / 65536.0);
        }
        p = data.checked_add((size + 1) & !1)?;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_png_says_its_resolution() {
        let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
        png.extend_from_slice(&9u32.to_be_bytes());
        png.extend_from_slice(b"pHYs");
        png.extend_from_slice(&11811u32.to_be_bytes());
        png.extend_from_slice(&11811u32.to_be_bytes());
        png.push(1);
        png.extend_from_slice(&[0; 4]);
        assert_eq!(picture_dpi(&png), Some(300.0));
        // The most a page can be, written as pixels a metre (377953), a
        // hair past it: read as the most, not as none.
        let at = 8 + 8;
        png[at..at + 4].copy_from_slice(&377953u32.to_be_bytes());
        png[at + 4..at + 8].copy_from_slice(&377953u32.to_be_bytes());
        assert_eq!(picture_dpi(&png), Some(9600.0));
    }

    #[test]
    fn a_jpeg_says_its_density() {
        let mut j = vec![0xff, 0xd8, 0xff, 0xe0, 0, 16];
        j.extend_from_slice(b"JFIF\0");
        j.extend_from_slice(&[1, 1, 1]);
        j.extend_from_slice(&240u16.to_be_bytes());
        j.extend_from_slice(&240u16.to_be_bytes());
        j.extend_from_slice(&[0, 0]);
        assert_eq!(picture_dpi(&j), Some(240.0));
        // Units of nothing: only the shape of a pixel.
        j[13] = 0;
        assert_eq!(picture_dpi(&j), None);
        // And then its EXIF says, as Photoshop and Pillow read it.
        let mut tiff = b"MM\0\x2a".to_vec();
        tiff.extend_from_slice(&8u32.to_be_bytes());
        tiff.extend_from_slice(&2u16.to_be_bytes());
        tiff.extend_from_slice(&282u16.to_be_bytes());
        tiff.extend_from_slice(&5u16.to_be_bytes());
        tiff.extend_from_slice(&1u32.to_be_bytes());
        tiff.extend_from_slice(&38u32.to_be_bytes());
        tiff.extend_from_slice(&296u16.to_be_bytes());
        tiff.extend_from_slice(&3u16.to_be_bytes());
        tiff.extend_from_slice(&1u32.to_be_bytes());
        tiff.extend_from_slice(&[0, 2, 0, 0]);
        tiff.extend_from_slice(&0u32.to_be_bytes());
        tiff.extend_from_slice(&300u32.to_be_bytes());
        tiff.extend_from_slice(&1u32.to_be_bytes());
        let mut app1 = vec![0xff, 0xe1];
        app1.extend_from_slice(&((2 + 6 + tiff.len()) as u16).to_be_bytes());
        app1.extend_from_slice(b"Exif\0\0");
        app1.extend(tiff);
        let mut with_exif = j.clone();
        let sos = with_exif.len();
        with_exif.splice(sos.., app1);
        with_exif.extend_from_slice(&[0xff, 0xda, 0, 2]);
        assert_eq!(picture_dpi(&with_exif), Some(300.0));
        // A fill byte before a marker, which JPEG allows, is passed over:
        // read as a marker it lost the density and the camera's data.
        let mut filled = with_exif.clone();
        filled.insert(2, 0xff);
        assert_eq!(picture_dpi(&filled), Some(300.0));
        let mut filled_late = with_exif.clone();
        filled_late.insert(j.len(), 0xff);
        assert_eq!(picture_dpi(&filled_late), Some(300.0));
        assert!(
            crate::exif::exif_of_jpeg(&filled_late).is_some(),
            "its EXIF is found"
        );
    }

    /// A thumbnail before the picture does not answer for it, and a big TIFF
    /// is asked as any other.
    #[test]
    fn a_tiff_says_the_resolution_of_its_picture() {
        let dir = |small: bool, dpi: u32, at: usize, last: bool| {
            let mut d = 4u16.to_le_bytes().to_vec();
            let tail = at + 2 + 4 * 12 + 4;
            for (tag, kind, value) in [
                (254u16, 4u16, u32::from(small)),
                (256, 4, 1),
                (282, 5, tail as u32),
                (296, 3, 2),
            ] {
                d.extend(tag.to_le_bytes());
                d.extend(kind.to_le_bytes());
                d.extend(1u32.to_le_bytes());
                d.extend(value.to_le_bytes());
            }
            d.extend((if last { 0 } else { tail as u32 + 8 }).to_le_bytes());
            d.extend(dpi.to_le_bytes());
            d.extend(1u32.to_le_bytes());
            d
        };
        let file = |second_small: bool| {
            let mut t = b"II*\0".to_vec();
            t.extend(8u32.to_le_bytes());
            t.extend(dir(true, 72, 8, false));
            let at = t.len();
            t.extend(dir(second_small, 300, at, true));
            t
        };
        assert_eq!(picture_dpi(&file(false)), Some(300.0));
        assert_eq!(picture_dpi(&file(true)), Some(72.0), "all small: the first");
        let mut big = b"II+\0".to_vec();
        big.extend(8u16.to_le_bytes());
        big.extend(0u16.to_le_bytes());
        big.extend(16u64.to_le_bytes());
        big.extend(1u64.to_le_bytes());
        big.extend(282u16.to_le_bytes());
        big.extend(5u16.to_le_bytes());
        big.extend(1u64.to_le_bytes());
        big.extend(240u32.to_le_bytes());
        big.extend(1u32.to_le_bytes());
        big.extend(0u64.to_le_bytes());
        assert_eq!(picture_dpi(&big), Some(240.0));
        for cut in 0..big.len() {
            picture_dpi(&big[..cut]);
        }
    }

    #[test]
    fn a_psd_keeps_its_resolution_per_inch_whatever_it_is_shown_in() {
        let psd = |unit: u16| {
            let mut b = b"8BPS".to_vec();
            b.extend_from_slice(&[0, 1, 0, 0, 0, 0, 0, 0, 0, 3]);
            b.extend_from_slice(&[0, 0, 0, 1, 0, 0, 0, 1, 0, 8, 0, 3]);
            b.extend_from_slice(&0u32.to_be_bytes());
            let mut res = b"8BIM".to_vec();
            res.extend_from_slice(&1005u16.to_be_bytes());
            res.extend_from_slice(&[0, 0]);
            res.extend_from_slice(&16u32.to_be_bytes());
            res.extend_from_slice(&(300u32 << 16).to_be_bytes());
            res.extend_from_slice(&unit.to_be_bytes());
            res.extend_from_slice(&[0, 1]);
            res.extend_from_slice(&(300u32 << 16).to_be_bytes());
            res.extend_from_slice(&unit.to_be_bytes());
            res.extend_from_slice(&[0, 1]);
            b.extend_from_slice(&(res.len() as u32).to_be_bytes());
            b.extend(res);
            b
        };
        assert_eq!(picture_dpi(&psd(1)), Some(300.0));
        // Shown in centimetres, kept per inch all the same.
        assert_eq!(picture_dpi(&psd(2)), Some(300.0));
    }

    #[test]
    fn nothing_is_made_of_junk() {
        for junk in [
            &b""[..],
            b"\x89PNG\r\n\x1a\n\xff\xff\xff\xff",
            b"8BPS",
            b"II*\0\xff\xff\xff\xff",
            &[0xff, 0xd8, 0xff],
        ] {
            assert_eq!(picture_dpi(junk), None);
        }
    }
}
