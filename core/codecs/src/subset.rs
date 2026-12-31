//! A TrueType subsetter for embedding: keep the glyphs a document uses
//! (and the components any of them are built from), empty the rest, and
//! drop the tables a PDF reader does not need. Glyph ids stay what they
//! were — the PDF addresses glyphs by id through an identity map — so
//! the glyph count is kept and unused slots simply have no outline.
//!
//! Hand-parsed: the sfnt directory and the six tables a `glyf` font
//! needs (`head`, `hhea`, `maxp`, `hmtx`, `loca`, `glyf`), plus the
//! hinting tables carried along unchanged when present.

use std::collections::BTreeSet;

pub(crate) fn u16_at(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes([*b.get(at)?, *b.get(at + 1)?]))
}

pub(crate) fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes([
        *b.get(at)?,
        *b.get(at + 1)?,
        *b.get(at + 2)?,
        *b.get(at + 3)?,
    ]))
}

/// Where the face drawn from a file has its table directory: the start
/// of a plain font, and the first face's of a collection (a `.ttc`),
/// which is the face the editor draws.
fn directory(font: &[u8]) -> Option<usize> {
    if font.starts_with(b"ttcf") {
        u32_at(font, 12).map(|at| at as usize)
    } else {
        Some(0)
    }
}

/// The tables of an sfnt file, by tag — of its first face, for a
/// collection, whose tables are addressed from the start of the file.
pub(crate) fn tables(font: &[u8]) -> Option<Vec<([u8; 4], &[u8])>> {
    let dir = directory(font)?;
    let count = u16_at(font, dir + 4)? as usize;
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let at = dir + 12 + i * 16;
        let tag: [u8; 4] = font.get(at..at + 4)?.try_into().ok()?;
        let offset = u32_at(font, at + 8)? as usize;
        let length = u32_at(font, at + 12)? as usize;
        out.push((tag, font.get(offset..offset + length)?));
    }
    Some(out)
}

/// The sum of a table's big-endian words, as sfnt checksums are.
fn checksum(data: &[u8]) -> u32 {
    data.chunks(4).fold(0u32, |acc, c| {
        let mut w = [0u8; 4];
        w[..c.len()].copy_from_slice(c);
        acc.wrapping_add(u32::from_be_bytes(w))
    })
}

/// A TrueType file holding only `glyphs` (and what they are composed
/// of), or `None` when the file is not a `glyf` font this can read — an
/// OpenType CFF face, say — in which case the whole file should travel.
pub fn subset_ttf(font: &[u8], glyphs: &BTreeSet<u16>) -> Option<Vec<u8>> {
    subset(font, glyphs, false)
}

/// [`subset_ttf`] for a page that names its characters rather than its
/// glyphs: the character map comes along, and the naming and metrics
/// tables a browser will not load a face without, with the glyphs'
/// names (`post` of version 3) left behind.
pub fn subset_ttf_for_web(font: &[u8], glyphs: &BTreeSet<u16>) -> Option<Vec<u8>> {
    subset(font, glyphs, true)
}

fn subset(font: &[u8], glyphs: &BTreeSet<u16>, web: bool) -> Option<Vec<u8>> {
    let tables = tables(font)?;
    let table = |tag: &[u8; 4]| tables.iter().find(|(t, _)| t == tag).map(|(_, d)| *d);
    let head = table(b"head")?;
    let maxp = table(b"maxp")?;
    let loca = table(b"loca")?;
    let glyf = table(b"glyf")?;
    let count = u16_at(maxp, 4)? as usize;
    let long_loca = u16_at(head, 50)? != 0;
    let offset = |g: usize| -> Option<usize> {
        if long_loca {
            u32_at(loca, g * 4).map(|v| v as usize)
        } else {
            u16_at(loca, g * 2).map(|v| v as usize * 2)
        }
    };
    let glyph_data = |g: usize| -> Option<&[u8]> {
        let (start, end) = (offset(g)?, offset(g + 1)?);
        glyf.get(start..end.max(start))
    };

    // Close over composites: a glyph drawn from others needs them too.
    let mut keep: BTreeSet<u16> = glyphs
        .iter()
        .copied()
        .filter(|&g| (g as usize) < count)
        .collect();
    let mut pending: Vec<u16> = keep.iter().copied().collect();
    while let Some(g) = pending.pop() {
        let data = glyph_data(g as usize)?;
        if data.len() < 10 || (u16_at(data, 0)? as i16) >= 0 {
            continue;
        }
        let mut at = 10;
        loop {
            let flags = u16_at(data, at)?;
            let component = u16_at(data, at + 2)?;
            if keep.insert(component) {
                pending.push(component);
            }
            at += 4 + if flags & 1 != 0 { 4 } else { 2 };
            if flags & 8 != 0 {
                at += 2;
            } else if flags & 0x40 != 0 {
                at += 4;
            } else if flags & 0x80 != 0 {
                at += 8;
            }
            if flags & 0x20 == 0 {
                break;
            }
        }
    }

    // New glyf and a long loca over it: kept glyphs as they were, four-
    // byte aligned; the rest empty.
    let mut new_glyf = Vec::new();
    let mut new_loca = Vec::with_capacity((count + 1) * 4);
    for g in 0..count {
        new_loca.extend_from_slice(&(new_glyf.len() as u32).to_be_bytes());
        if keep.contains(&(g as u16)) {
            new_glyf.extend_from_slice(glyph_data(g)?);
            while new_glyf.len() % 4 != 0 {
                new_glyf.push(0);
            }
        }
    }
    new_loca.extend_from_slice(&(new_glyf.len() as u32).to_be_bytes());
    let mut new_head = head.to_vec();
    new_head[8..12].copy_from_slice(&[0; 4]); // checksumAdjustment, set below
    new_head[50..52].copy_from_slice(&1u16.to_be_bytes()); // long loca

    let mut out_tables: Vec<([u8; 4], Vec<u8>)> = vec![
        (*b"head", new_head),
        (*b"hhea", table(b"hhea")?.to_vec()),
        (*b"maxp", maxp.to_vec()),
        (*b"hmtx", table(b"hmtx")?.to_vec()),
        (*b"loca", new_loca),
        (*b"glyf", new_glyf),
    ];
    for tag in [b"cvt ", b"fpgm", b"prep"] {
        if let Some(data) = table(tag) {
            out_tables.push((*tag, data.to_vec()));
        }
    }
    if web {
        for tag in [b"cmap", b"name", b"OS/2"] {
            out_tables.push((*tag, table(tag)?.to_vec()));
        }
        // How the face sets its glyphs side by side — kerning, ligatures
        // — which a page asks the browser to do, where the PDF is handed
        // each glyph where it stands. Left behind, a line was set wider
        // than the editor sets it and right-aligned text ran past its
        // edge. Ids stay put, so the tables hold as they are. Apple's own
        // too — morx, kerx, trak, and the feat and ankr they read — which
        // many macOS faces shape and kern by alone: dropped, the SVG drew
        // other letters at other widths than the page and the PDF.
        for tag in [
            b"GDEF", b"GPOS", b"GSUB", b"kern", b"morx", b"kerx", b"trak", b"feat", b"ankr",
        ] {
            if let Some(data) = table(tag) {
                out_tables.push((*tag, data.to_vec()));
            }
        }
        let post = table(b"post")?;
        let mut short = post.get(..32)?.to_vec();
        short[..4].copy_from_slice(&0x0003_0000u32.to_be_bytes());
        out_tables.push((*b"post", short));
    }
    Some(write_sfnt(0x0001_0000, out_tables))
}

/// A glyph's outline without its hints, which want tables a small face does
/// not carry, its parts under their new numbers. `None` where it cannot be
/// read.
fn unhinted(data: &[u8], renumbered: &dyn Fn(u16) -> Option<u16>) -> Option<Vec<u8>> {
    if data.len() < 10 {
        return Some(Vec::new());
    }
    let contours = u16_at(data, 0)? as i16;
    if contours >= 0 {
        let said = 10 + contours as usize * 2;
        let hints = u16_at(data, said)? as usize;
        let mut out = data[..said].to_vec();
        out.extend_from_slice(&[0, 0]);
        out.extend_from_slice(data.get(said + 2 + hints..)?);
        return Some(out);
    }
    let mut out = data[..10].to_vec();
    let mut at = 10;
    loop {
        let flags = u16_at(data, at)?;
        let part = renumbered(u16_at(data, at + 2)?)?;
        let mut long = if flags & 1 != 0 { 4 } else { 2 };
        long += match flags {
            f if f & 8 != 0 => 2,
            f if f & 0x40 != 0 => 4,
            f if f & 0x80 != 0 => 8,
            _ => 0,
        };
        // (0x100: hints follow the last part.)
        out.extend_from_slice(&(flags & !0x100).to_be_bytes());
        out.extend_from_slice(&part.to_be_bytes());
        out.extend_from_slice(data.get(at + 4..at + 4 + long)?);
        at += 4 + long;
        if flags & 0x20 == 0 {
            return Some(out);
        }
    }
}

/// The face's own names, in one language: what it is called and whose it
/// is, of a table that says it in a dozen.
fn own_names(name: &[u8]) -> Option<Vec<u8>> {
    let (count, texts) = (u16_at(name, 2)? as usize, u16_at(name, 4)? as usize);
    let (mut records, mut store) = (Vec::new(), Vec::new());
    for i in 0..count {
        let at = 6 + i * 12;
        let v = |k: usize| u16_at(name, at + k * 2);
        if (v(0)?, v(2)?) != (3, 0x409) || !(v(3)? <= 7 || v(3)? == 14) {
            continue;
        }
        let (long, from) = (v(4)? as usize, texts + v(5)? as usize);
        records.push(([v(0)?, v(1)?, v(2)?, v(3)?], store.len(), long));
        store.extend_from_slice(name.get(from..from + long)?);
    }
    if records.is_empty() {
        return None;
    }
    let mut out = Vec::new();
    for v in [0, records.len() as u16, 6 + records.len() as u16 * 12] {
        out.extend_from_slice(&v.to_be_bytes());
    }
    for (head, at, long) in records {
        for v in head.into_iter().chain([long as u16, at as u16]) {
            out.extend_from_slice(&v.to_be_bytes());
        }
    }
    out.extend_from_slice(&store);
    Some(out)
}

/// A small face for a page, of the letters of some plainly set text
/// (`chitrakar_render::text::set_plainly`): only their glyphs, numbered
/// anew, and only their kerning. A word of a logo in DejaVu carried a
/// hundred and eighty kilobytes of how the face sets everything else.
/// `None` where the face is of another kind, or there are more pairs than
/// its kerning table counts.
pub fn small_face(font: &[u8], plain: &chitrakar_render::text::PlainSetting) -> Option<Vec<u8>> {
    let tables = tables(font)?;
    let table = |tag: &[u8; 4]| tables.iter().find(|(t, _)| t == tag).map(|(_, d)| *d);
    let (head, maxp, hhea) = (table(b"head")?, table(b"maxp")?, table(b"hhea")?);
    let (loca, glyf, hmtx) = (table(b"loca")?, table(b"glyf")?, table(b"hmtx")?);
    let long_loca = u16_at(head, 50)? != 0;
    let glyph_data = |g: u16| -> Option<&[u8]> {
        let offset = |g: usize| {
            if long_loca {
                u32_at(loca, g * 4).map(|v| v as usize)
            } else {
                u16_at(loca, g * 2).map(|v| v as usize * 2)
            }
        };
        let (start, end) = (offset(g as usize)?, offset(g as usize + 1)?);
        glyf.get(start..end.max(start))
    };
    let mut keep: BTreeSet<u16> = plain.glyphs.values().copied().collect();
    keep.insert(0);
    let mut pending: Vec<u16> = keep.iter().copied().collect();
    while let Some(g) = pending.pop() {
        let parts = std::cell::RefCell::new(Vec::new());
        unhinted(glyph_data(g)?, &|part| {
            parts.borrow_mut().push(part);
            Some(part)
        })?;
        for part in parts.into_inner() {
            if keep.insert(part) {
                pending.push(part);
            }
        }
    }
    let olds: Vec<u16> = keep.into_iter().collect();
    let new = |g: u16| olds.binary_search(&g).ok().map(|i| i as u16);
    let wide = (u16_at(hhea, 34)? as usize).max(1);
    let (mut new_glyf, mut new_loca, mut new_hmtx) = (Vec::new(), Vec::new(), Vec::new());
    for &g in &olds {
        new_loca.extend_from_slice(&(new_glyf.len() as u32).to_be_bytes());
        new_glyf.extend(unhinted(glyph_data(g)?, &new)?);
        while new_glyf.len() % 4 != 0 {
            new_glyf.push(0);
        }
        let g = g as usize;
        new_hmtx.extend_from_slice(&u16_at(hmtx, g.min(wide - 1) * 4)?.to_be_bytes());
        let left = if g < wide {
            u16_at(hmtx, g * 4 + 2)?
        } else {
            u16_at(hmtx, wide * 4 + (g - wide) * 2)?
        };
        new_hmtx.extend_from_slice(&left.to_be_bytes());
    }
    new_loca.extend_from_slice(&(new_glyf.len() as u32).to_be_bytes());
    let mut new_head = head.to_vec();
    new_head[8..12].copy_from_slice(&[0; 4]);
    new_head[50..52].copy_from_slice(&1u16.to_be_bytes());
    let count = (olds.len() as u16).to_be_bytes();
    let (mut new_maxp, mut new_hhea) = (maxp.to_vec(), hhea.to_vec());
    new_maxp.get_mut(4..6)?.copy_from_slice(&count);
    new_hhea.get_mut(34..36)?.copy_from_slice(&count);
    let mut post = table(b"post")?.get(..32)?.to_vec();
    post[..4].copy_from_slice(&0x0003_0000u32.to_be_bytes());
    let mut out = vec![
        (*b"head", new_head),
        (*b"hhea", new_hhea),
        (*b"maxp", new_maxp),
        (*b"hmtx", new_hmtx),
        (*b"loca", new_loca),
        (*b"glyf", new_glyf),
        (*b"OS/2", table(b"OS/2")?.to_vec()),
        (
            *b"name",
            own_names(table(b"name")?).unwrap_or_else(|| table(b"name").unwrap().to_vec()),
        ),
        (*b"post", post),
    ];
    let pairs: Vec<(u16, u16, i16)> = plain
        .kerning
        .iter()
        .filter(|(_, by)| **by != 0)
        .map(|((a, b), by)| Some((new(*a)?, new(*b)?, *by)))
        .collect::<Option<_>>()?;
    if pairs.len() > 10_000 {
        return None;
    }
    if !pairs.is_empty() {
        let n = pairs.len() as u16;
        let step = n.ilog2() as u16;
        let range = (1u16 << step) * 6;
        let mut kern = Vec::new();
        // One table, across, of pairs in order and how to halve them.
        for v in [0, 1, 0, 14 + n * 6, 1, n, range, step, n * 6 - range] {
            kern.extend_from_slice(&v.to_be_bytes());
        }
        for (a, b, by) in pairs {
            for v in [a, b, by as u16] {
                kern.extend_from_slice(&v.to_be_bytes());
            }
        }
        out.push((*b"kern", kern));
    }
    let map = plain
        .glyphs
        .iter()
        .map(|(c, g)| Some((*c as u32, new(*g)?)))
        .collect::<Option<Vec<_>>>()?;
    let face = write_sfnt(0x0001_0000, {
        out.push((*b"cmap", Vec::new()));
        out
    });
    answering_only(&face, map)
}

/// The face with every glyph of no contours said in no bytes past its
/// header, or `None` where that cannot be said. Such a glyph with bytes
/// left over — a space written as sixteen zeros — is drawn as nothing by
/// every reader but the SVG reader's, which takes the first of them for a
/// point the glyph does not have and stops the engine. What is left over
/// is called instructions, which nothing here runs.
pub fn without_hollow_glyphs(mut font: Vec<u8>) -> Option<Vec<u8>> {
    // Where the glyphs are, and each glyph past its header that has none.
    fn hollow(font: &[u8]) -> Option<Vec<(usize, usize)>> {
        let tables = tables(font)?;
        let table = |tag: &[u8; 4]| tables.iter().find(|(t, _)| t == tag).map(|(_, d)| *d);
        let (Some(head), Some(loca), Some(glyf)) = (table(b"head"), table(b"loca"), table(b"glyf"))
        else {
            // Outlines of another kind.
            return Some(Vec::new());
        };
        let base = glyf.as_ptr() as usize - font.as_ptr() as usize;
        let long = u16_at(head, 50)? != 0;
        let offset = |g: usize| {
            if long {
                u32_at(loca, g * 4).map(|v| v as usize)
            } else {
                u16_at(loca, g * 2).map(|v| v as usize * 2)
            }
        };
        let count = loca.len() / if long { 4 } else { 2 };
        let mut out = Vec::new();
        for g in 0..count.saturating_sub(1) {
            let (Some(a), Some(b)) = (offset(g), offset(g + 1)) else {
                continue;
            };
            let Some(data) = glyf.get(a..b.max(a)) else {
                continue;
            };
            if data.len() > 12 && u16_at(data, 0) == Some(0) {
                let said = u16_at(data, 10)? as usize;
                if data.len() - 12 > said {
                    out.push((base + a, data.len()));
                }
            }
        }
        Some(out)
    }
    for (at, len) in hollow(&font)? {
        let rest = u16::try_from(len - 12).ok()?;
        font[at + 10..at + 12].copy_from_slice(&rest.to_be_bytes());
    }
    // Glyphs that lie over one another can undo each other's.
    hollow(&font)?.is_empty().then_some(font)
}

/// `font` answering only for these characters, each with its glyph: a
/// face to take a missing letter from and no other. `None` for none.
pub fn answering_only(font: &[u8], mut pairs: Vec<(u32, u16)>) -> Option<Vec<u8>> {
    pairs.sort_unstable();
    pairs.dedup();
    if pairs.is_empty() {
        return None;
    }
    // One map of the whole of Unicode (format 12), a group a character.
    let mut map = Vec::with_capacity(28 + pairs.len() * 12);
    for v in [0u16, 1, 3, 10] {
        map.extend_from_slice(&v.to_be_bytes());
    }
    map.extend_from_slice(&12u32.to_be_bytes());
    for v in [12u16, 0] {
        map.extend_from_slice(&v.to_be_bytes());
    }
    for v in [16 + pairs.len() as u32 * 12, 0, pairs.len() as u32] {
        map.extend_from_slice(&v.to_be_bytes());
    }
    for (c, g) in pairs {
        for v in [c, c, g as u32] {
            map.extend_from_slice(&v.to_be_bytes());
        }
    }
    let version = u32_at(font, directory(font)?)?;
    let tables = tables(font)?
        .into_iter()
        .map(|(tag, data)| {
            (
                tag,
                if &tag == b"cmap" {
                    std::mem::take(&mut map)
                } else {
                    data.to_vec()
                },
            )
        })
        .collect();
    Some(write_sfnt(version, tables))
}

/// A face that cannot be cut down, held where it stands: a collection's
/// first face, and of a face with axes the one it is with none of them
/// moved, which is what the editor draws. Left its axes, a browser moved
/// one whose lightest is its own to the regular weight.
pub fn as_it_stands(font: &[u8]) -> Option<Vec<u8>> {
    let alone = first_face(font);
    let face = alone.as_deref().unwrap_or(font);
    let all = tables(face)?;
    if !all.iter().any(|(tag, _)| tag == b"fvar") {
        return alone;
    }
    let version = u32_at(face, directory(face)?)?;
    let kept = all
        .into_iter()
        .filter(|(tag, _)| {
            ![
                b"fvar", b"avar", b"gvar", b"cvar", b"HVAR", b"VVAR", b"MVAR", b"STAT",
            ]
            .contains(&tag)
        })
        .map(|(tag, data)| (tag, data.to_vec()))
        .collect();
    Some(write_sfnt(version, kept))
}

/// A collection's first face as a font of its own: a PDF's embedded font
/// file holds one face, and a whole `.ttc` put there was nine megabytes
/// for two lines and not a file the format allows. `None` for a file
/// that is not a collection.
pub fn first_face(font: &[u8]) -> Option<Vec<u8>> {
    if !font.starts_with(b"ttcf") {
        return None;
    }
    let version = u32_at(font, directory(font)?)?;
    let tables = tables(font)?
        .into_iter()
        .map(|(tag, data)| (tag, data.to_vec()))
        .collect();
    Some(write_sfnt(version, tables))
}

/// An sfnt file of these tables: the directory, then the tables, each
/// padded to four bytes, and the whole file's checksum put in `head`.
pub(crate) fn write_sfnt(version: u32, mut out_tables: Vec<([u8; 4], Vec<u8>)>) -> Vec<u8> {
    out_tables.sort_by_key(|(tag, _)| *tag);
    let n = out_tables.len();
    let mut out = Vec::new();
    out.extend_from_slice(&version.to_be_bytes());
    let range = (1usize << (usize::BITS - 1 - n.leading_zeros())) * 16;
    out.extend_from_slice(&(n as u16).to_be_bytes());
    out.extend_from_slice(&(range as u16).to_be_bytes());
    out.extend_from_slice(&((range / 16).trailing_zeros() as u16).to_be_bytes());
    out.extend_from_slice(&((n * 16 - range) as u16).to_be_bytes());
    let mut at = 12 + n * 16;
    let mut head_at = 0;
    for (tag, data) in &out_tables {
        out.extend_from_slice(tag);
        out.extend_from_slice(&checksum(data).to_be_bytes());
        out.extend_from_slice(&(at as u32).to_be_bytes());
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        if tag == b"head" {
            head_at = at;
        }
        at += data.len().div_ceil(4) * 4;
    }
    for (_, data) in &out_tables {
        out.extend_from_slice(data);
        while out.len() % 4 != 0 {
            out.push(0);
        }
    }
    if head_at > 0 {
        let adjustment = 0xB1B0_AFBAu32.wrapping_sub(checksum(&out));
        out[head_at + 8..head_at + 12].copy_from_slice(&adjustment.to_be_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use ab_glyph::Font;

    const SANS: &[u8] = include_bytes!("../../render/assets/DejaVuSans.ttf");

    /// For a page that names characters, the character map travels and
    /// still finds the glyphs, and the tables a browser asks of a face
    /// are there.
    #[test]
    fn a_subset_for_a_page_keeps_its_characters() {
        let full = ab_glyph::FontRef::try_from_slice(SANS).unwrap();
        let used: BTreeSet<u16> = "Hé".chars().map(|c| full.glyph_id(c).0).collect();
        let web = subset_ttf_for_web(SANS, &used).expect("a glyf font subsets");
        let small = ab_glyph::FontRef::try_from_slice(&web).expect("the subset parses");
        for c in ['H', 'é'] {
            assert_eq!(
                small.glyph_id(c),
                full.glyph_id(c),
                "{c} is found by its character"
            );
        }
        let tags: Vec<[u8; 4]> = tables(&web).unwrap().into_iter().map(|(t, _)| t).collect();
        for tag in [b"cmap", b"name", b"OS/2", b"post", b"head", b"glyf"] {
            assert!(tags.contains(tag), "{}", String::from_utf8_lossy(tag));
        }
        let mut sorted = tags.clone();
        sorted.sort();
        assert_eq!(tags, sorted, "in order, as a reader checks");
        assert!(web.len() * 2 < SANS.len(), "{} bytes", web.len());
        for tag in [b"GPOS", b"GSUB"] {
            assert!(
                tags.contains(tag),
                "how glyphs are set travels: {}",
                String::from_utf8_lossy(tag)
            );
        }
    }

    /// A word set plainly takes a face of a few kilobytes, which sets it as
    /// the whole one does; one with a ligature has none.
    #[test]
    fn a_small_face_sets_its_words_as_the_whole_one() {
        use chitrakar_render::text::{set_plainly, PlainSetting};
        let mut plain = PlainSetting::default();
        let words = "Té AV, Wavy\nTo Yo";
        assert!(set_plainly(SANS, words, &mut plain));
        assert!(plain.kerning.values().any(|by| *by != 0));
        let small = small_face(SANS, &plain).expect("it is cut down");
        assert!(small.len() < 12_000, "{} bytes", small.len());
        let mut again = PlainSetting::default();
        assert!(set_plainly(&small, words, &mut again));
        let of = |p: &PlainSetting, face: &[u8]| {
            let face = ab_glyph::FontRef::try_from_slice(face)
                .map(|f| {
                    p.glyphs
                        .iter()
                        .map(|(c, g)| {
                            let id = ab_glyph::GlyphId(*g);
                            let curves = f.outline(id).map(|o| format!("{:?}", o.curves));
                            (*c, f.h_advance_unscaled(id), curves)
                        })
                        .collect::<Vec<_>>()
                })
                .unwrap();
            let named = |g: &u16| p.glyphs.iter().find(|(_, h)| *h == g).map(|(c, _)| *c);
            let kerning: std::collections::BTreeMap<_, _> = p
                .kerning
                .iter()
                .map(|((a, b), by)| ((named(a), named(b)), *by))
                .collect();
            (face, kerning)
        };
        assert_eq!(of(&plain, SANS), of(&again, &small));
        assert!(!set_plainly(SANS, "office ﬁ مرحبا", &mut plain));
    }

    /// A face from a collection (a `.ttc`) is cut down like any other —
    /// the first face, the one drawn — and where it cannot be, it goes as
    /// that face alone: the whole collection went into a PDF's font file,
    /// which holds one face, nine megabytes for two lines.
    #[test]
    fn a_collections_face_is_cut_down_on_its_own() {
        // DejaVu as the one face of a collection: its tables moved on by
        // the collection's header, and addressed from the file's start.
        let mut ttc = b"ttcf".to_vec();
        ttc.extend_from_slice(&0x0001_0000u32.to_be_bytes());
        ttc.extend_from_slice(&1u32.to_be_bytes());
        ttc.extend_from_slice(&16u32.to_be_bytes());
        ttc.extend_from_slice(SANS);
        let count = u16_at(SANS, 4).unwrap() as usize;
        for i in 0..count {
            let at = 16 + 12 + i * 16 + 8;
            let offset = u32_at(&ttc, at).unwrap() + 16;
            ttc[at..at + 4].copy_from_slice(&offset.to_be_bytes());
        }
        let full = ab_glyph::FontRef::try_from_slice(SANS).unwrap();
        let used: BTreeSet<u16> = "Hi".chars().map(|c| full.glyph_id(c).0).collect();
        let cut = subset_ttf(&ttc, &used).expect("a collection's face subsets");
        assert!(cut.len() * 10 < SANS.len() && cut.starts_with(&[0, 1, 0, 0]));
        let small = ab_glyph::FontRef::try_from_slice(&cut).expect("the subset parses");
        let id = full.glyph_id('H');
        assert_eq!(
            small.outline(id).unwrap().curves.len(),
            full.outline(id).unwrap().curves.len()
        );
        let alone = first_face(&ttc).expect("a collection's first face");
        let face = ab_glyph::FontRef::try_from_slice(&alone).expect("it parses on its own");
        assert_eq!(face.glyph_id('H'), id);
        assert!(alone.len() < ttc.len() && !alone.starts_with(b"ttcf"));
        assert!(first_face(SANS).is_none(), "a plain font is no collection");
    }

    #[test]
    fn a_subset_keeps_the_used_glyphs_as_they_were_and_nothing_else() {
        let full = ab_glyph::FontRef::try_from_slice(SANS).unwrap();
        // 'é' is composed of 'e' and an accent in DejaVu: the components
        // come along without being asked for.
        let used: BTreeSet<u16> = "Hé".chars().map(|c| full.glyph_id(c).0).collect();
        let subset = subset_ttf(SANS, &used).expect("a glyf font subsets");
        assert!(
            subset.len() * 10 < SANS.len(),
            "{} bytes from {}",
            subset.len(),
            SANS.len()
        );
        let small = ab_glyph::FontRef::try_from_slice(&subset).expect("the subset parses");
        assert_eq!(small.glyph_count(), full.glyph_count(), "ids stay put");
        assert_eq!(small.units_per_em(), full.units_per_em());
        for c in ['H', 'é', 'e'] {
            let id = full.glyph_id(c);
            assert_eq!(
                small.glyph_id(c).0,
                0,
                "no cmap travels; glyphs are addressed by id"
            );
            let (a, b) = (full.outline(id).unwrap(), small.outline(id).unwrap());
            assert_eq!(a.curves.len(), b.curves.len(), "{c:?} keeps its outline");
            assert_eq!(
                small.h_advance_unscaled(id),
                full.h_advance_unscaled(id),
                "and its advance"
            );
        }
        let unused = full.glyph_id('Z');
        assert!(full.outline(unused).is_some());
        assert!(small.outline(unused).is_none(), "an unused glyph is empty");
        assert!(subset_ttf(b"not a font", &used).is_none());
    }
}
