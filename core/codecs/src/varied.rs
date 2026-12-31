//! A variable font's cuts, each made a font of its own.
//!
//! One file says every weight of such a family as how its points move from
//! those of one of them, and everything here draws a face as its points stand:
//! the one weight it is drawn at was the only one to be had, and that was a
//! hairline for a family whose first is its thinnest. So a cut asked for is
//! written out as the plain font it is, and the page, an SVG, a PDF and the
//! document's own file all have it as they have any other.

use crate::subset::{tables, u16_at, u32_at, write_sfnt};
use chitrakar_render::text::ttf_parser::{Face, GlyphId, OutlineBuilder, Tag};
use serde::Serialize;

/// One cut a variable font names, or would.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Cut {
    /// What it is called in its family: "SemiBold", "Light Italic".
    pub name: String,
    pub weight: f32,
    pub italic: bool,
    /// Whether it is as wide, and all else but its weight, as the font is
    /// where nothing is moved.
    pub plain: bool,
    /// Where on each axis it is.
    pub at: Vec<(String, f32)>,
}

const WEIGHTS: [(f32, &str); 9] = [
    (100.0, "Thin"),
    (200.0, "ExtraLight"),
    (300.0, "Light"),
    (400.0, "Regular"),
    (500.0, "Medium"),
    (600.0, "SemiBold"),
    (700.0, "Bold"),
    (800.0, "ExtraBold"),
    (900.0, "Black"),
];

/// The cuts of a variable font, those it names and else its weights by the
/// hundred; none for a font that is not one, or whose letters are not of the
/// kind this can write out.
pub fn cuts(font: &[u8]) -> Vec<Cut> {
    let Ok(face) = Face::parse(font, 0) else {
        return Vec::new();
    };
    let all = tables(font).unwrap_or_default();
    let table = |tag: &[u8; 4]| all.iter().find(|(t, _)| t == tag).map(|(_, d)| *d);
    let (Some(fvar), true) = (
        table(b"fvar"),
        face.is_variable() && table(b"gvar").is_some(),
    ) else {
        return Vec::new();
    };
    let axes: Vec<_> = face.variation_axes().into_iter().collect();
    let named = |id: u16| {
        face.names()
            .into_iter()
            .filter(|n| n.name_id == id && n.is_unicode())
            .find_map(|n| n.to_string())
    };
    let weight_of = |at: &[(String, f32)]| {
        at.iter()
            .find(|(t, _)| t == "wght")
            .map_or(f32::from(face.weight().to_number()), |a| a.1)
    };
    let slants = |at: &[(String, f32)]| {
        at.iter()
            .any(|(t, v)| (t == "ital" && *v > 0.5) || (t == "slnt" && v.abs() > 3.0))
    };
    let plain = |at: &[(String, f32)]| {
        axes.iter().zip(at).all(|(a, (tag, v))| {
            matches!(tag.as_str(), "wght" | "ital" | "slnt") || (v - a.def_value).abs() < 0.01
        })
    };
    let read = || -> Option<Vec<Cut>> {
        let (from, each) = (u16_at(fvar, 4)? as usize, u16_at(fvar, 10)? as usize);
        let (count, long) = (u16_at(fvar, 12)? as usize, u16_at(fvar, 14)? as usize);
        let from = from + axes.len() * each;
        let mut out = Vec::new();
        for i in 0..count.min(200) {
            let at = from + i * long;
            let mut place = Vec::with_capacity(axes.len());
            for (k, a) in axes.iter().enumerate() {
                let v = u32_at(fvar, at + 4 + k * 4)? as i32 as f32 / 65536.0;
                place.push((a.tag.to_string(), v));
            }
            out.push(Cut {
                name: named(u16_at(fvar, at)?)?,
                weight: weight_of(&place),
                italic: face.is_italic() || slants(&place),
                plain: plain(&place),
                at: place,
            });
        }
        Some(out)
    };
    let mut out = read().unwrap_or_default();
    if out.is_empty() {
        let still: Vec<_> = axes
            .iter()
            .map(|a| (a.tag.to_string(), a.def_value))
            .collect();
        if let Some(k) = axes.iter().position(|a| a.tag == Tag::from_bytes(b"wght")) {
            for (weight, name) in WEIGHTS {
                if weight < axes[k].min_value || weight > axes[k].max_value {
                    continue;
                }
                let mut at = still.clone();
                at[k].1 = weight;
                out.push(Cut {
                    name: name.to_string(),
                    weight,
                    italic: face.is_italic(),
                    plain: true,
                    at,
                });
            }
        }
    }
    out
}

/// A glyph's outline as a font writes it: contours of points, each on the
/// outline or a bend's.
#[derive(Default)]
struct Points {
    contours: Vec<Vec<(i32, i32, bool)>>,
    /// A bend of the kind this kind of font has none of.
    cubic: bool,
}

impl Points {
    fn put(&mut self, x: f32, y: f32, on: bool) {
        if let Some(c) = self.contours.last_mut() {
            c.push((x.round() as i32, y.round() as i32, on));
        }
    }
}

impl OutlineBuilder for Points {
    fn move_to(&mut self, x: f32, y: f32) {
        self.contours.push(Vec::new());
        self.put(x, y, true);
    }
    fn line_to(&mut self, x: f32, y: f32) {
        self.put(x, y, true);
    }
    fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
        self.put(x1, y1, false);
        self.put(x, y, true);
    }
    fn curve_to(&mut self, _: f32, _: f32, _: f32, _: f32, _: f32, _: f32) {
        self.cubic = true;
    }
    fn close(&mut self) {
        if let Some(c) = self.contours.last_mut() {
            // (It ends where it began, which is not said twice.)
            if c.len() > 1 && c.first() == c.last() {
                c.pop();
            }
            if c.len() < 2 {
                self.contours.pop();
            }
        }
    }
}

/// The font as it is at a place on its axes, one of `cuts`, as a font that
/// does not vary. `None` where it cannot be written.
pub fn cut_out(font: &[u8], at: &[(String, f32)]) -> Option<Vec<u8>> {
    let mut face = Face::parse(font, 0).ok()?;
    for (tag, v) in at {
        let tag = Tag::from_bytes_lossy(tag.as_bytes());
        face.set_variation(tag, *v)?;
    }
    let all = tables(font)?;
    let table = |tag: &[u8; 4]| all.iter().find(|(t, _)| t == tag).map(|(_, d)| *d);
    table(b"gvar")?;
    let count = face.number_of_glyphs();
    let (mut glyf, mut loca, mut hmtx) = (Vec::new(), Vec::new(), Vec::new());
    let (mut most_points, mut most_contours) = (0usize, 0usize);
    for g in 0..count {
        loca.extend_from_slice(&(glyf.len() as u32).to_be_bytes());
        let mut points = Points::default();
        face.outline_glyph(GlyphId(g), &mut points);
        if points.cubic {
            return None;
        }
        let wide = face.glyph_hor_advance(GlyphId(g)).unwrap_or(0);
        let each: Vec<(i32, i32, bool)> = points.contours.iter().flatten().copied().collect();
        let side = each.iter().map(|p| p.0).min().unwrap_or(0);
        hmtx.extend_from_slice(&wide.to_be_bytes());
        hmtx.extend_from_slice(&(side as i16).to_be_bytes());
        if each.is_empty() {
            continue;
        }
        most_points = most_points.max(each.len());
        most_contours = most_contours.max(points.contours.len());
        let span = |of: &dyn Fn(&(i32, i32, bool)) -> i32| {
            let v = each.iter().map(of);
            (v.clone().min().unwrap_or(0), v.max().unwrap_or(0))
        };
        let ((x0, x1), (y0, y1)) = (span(&|p| p.0), span(&|p| p.1));
        for v in [points.contours.len() as i32, x0, y0, x1, y1] {
            glyf.extend_from_slice(&i16::try_from(v).ok()?.to_be_bytes());
        }
        let mut last = 0usize;
        for c in &points.contours {
            last += c.len();
            glyf.extend_from_slice(&((last - 1) as u16).to_be_bytes());
        }
        glyf.extend_from_slice(&[0, 0]); // no hints
        for (i, p) in each.iter().enumerate() {
            // (0x40 on the first: contours may lie over one another, as a
            // variable font's do.)
            glyf.push(u8::from(p.2) | if i == 0 { 0x40 } else { 0 });
        }
        for of in [|p: &(i32, i32, bool)| p.0, |p: &(i32, i32, bool)| p.1] {
            let mut was = 0;
            for p in &each {
                let v = of(p);
                glyf.extend_from_slice(&i16::try_from(v - was).ok()?.to_be_bytes());
                was = v;
            }
        }
        while glyf.len() % 4 != 0 {
            glyf.push(0);
        }
    }
    loca.extend_from_slice(&(glyf.len() as u32).to_be_bytes());
    let weight = at.iter().find(|(t, _)| t == "wght").map(|a| a.1);
    let mut out = Vec::new();
    for (tag, data) in &all {
        let mut data = data.to_vec();
        match tag {
            // How it varied, and hints that said where points stood before.
            b"fvar" | b"avar" | b"gvar" | b"cvar" | b"HVAR" | b"VVAR" | b"MVAR" | b"STAT"
            | b"cvt " | b"fpgm" | b"prep" | b"hdmx" | b"VDMX" | b"LTSH" | b"DSIG" => continue,
            b"glyf" => data = std::mem::take(&mut glyf),
            b"loca" => data = std::mem::take(&mut loca),
            b"hmtx" => data = std::mem::take(&mut hmtx),
            b"head" => {
                data.get_mut(8..12)?.copy_from_slice(&[0; 4]);
                data.get_mut(50..52)?.copy_from_slice(&1u16.to_be_bytes());
            }
            b"hhea" => data.get_mut(34..36)?.copy_from_slice(&count.to_be_bytes()),
            b"maxp" => {
                for (at, v) in [(6, most_points), (8, most_contours), (10, 0), (12, 0)] {
                    data.get_mut(at..at + 2)?
                        .copy_from_slice(&(v as u16).to_be_bytes());
                }
                // Nothing of hints, nor of parts.
                data.get_mut(14..32)?.fill(0);
                data[15] = 1;
            }
            b"OS/2" => {
                if let Some(w) = weight {
                    data.get_mut(4..6)?
                        .copy_from_slice(&(w.round().clamp(1.0, 1000.0) as u16).to_be_bytes());
                }
            }
            _ => {}
        }
        out.push((*tag, data));
    }
    Some(write_sfnt(0x0001_0000, out))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SANS: &[u8] = include_bytes!("../../render/assets/DejaVuSans.ttf");

    /// The editor's own face made to vary: from 400 to 800, over which every
    /// point of the H goes a hundred to the right and its end two hundred.
    fn varying(instances: &[(f32, u16)]) -> Vec<u8> {
        let plain = Face::parse(SANS, 0).unwrap();
        let h = plain.glyph_index('H').unwrap().0;
        let all = tables(SANS).unwrap();
        let get = |tag: &[u8; 4]| all.iter().find(|(t, _)| t == tag).unwrap().1;
        let fixed = |v: f32| ((v * 65536.0) as i32).to_be_bytes();
        let mut fvar = Vec::new();
        for v in [1u16, 0, 16, 2, 1, 20, instances.len() as u16, 8] {
            fvar.extend(v.to_be_bytes());
        }
        fvar.extend(b"wght");
        for v in [400.0, 400.0, 800.0] {
            fvar.extend(fixed(v));
        }
        fvar.extend([0, 0, 0, 1]);
        for (at, name) in instances {
            fvar.extend(name.to_be_bytes());
            fvar.extend([0, 0]);
            fvar.extend(fixed(*at));
        }
        // The H's points, and the four that stand for its sides.
        let loca = get(b"loca");
        let start = u32_at(loca, h as usize * 4).unwrap() as usize;
        let glyph = &get(b"glyf")[start..];
        let contours = u16_at(glyph, 0).unwrap() as usize;
        let n = u16_at(glyph, 8 + contours * 2).unwrap() as usize + 1;
        let mut deltas = vec![0u8]; // every point
        let xs: Vec<i16> = (0..n + 4)
            .map(|i| {
                if i < n {
                    100
                } else if i == n + 1 {
                    200
                } else {
                    0
                }
            })
            .collect();
        for run in xs.chunks(64) {
            deltas.push(0x40 | (run.len() - 1) as u8);
            run.iter().for_each(|v| deltas.extend(v.to_be_bytes()));
        }
        for run in xs.chunks(64) {
            deltas.push(0x80 | (run.len() - 1) as u8);
        }
        let mut said = Vec::new();
        for v in [1u16, 8, deltas.len() as u16, 0x2000] {
            said.extend(v.to_be_bytes());
        }
        said.extend(deltas);
        if said.len() % 2 == 1 {
            said.push(0);
        }
        let count = plain.number_of_glyphs();
        let mut gvar = Vec::new();
        let offsets = (u32::from(count) + 1) * 4;
        for v in [1u16, 0, 1, 1] {
            gvar.extend(v.to_be_bytes());
        }
        gvar.extend((20 + offsets).to_be_bytes());
        gvar.extend(count.to_be_bytes());
        gvar.extend(1u16.to_be_bytes());
        gvar.extend((22 + offsets).to_be_bytes());
        for g in 0..=count {
            gvar.extend((if g > h { said.len() as u32 } else { 0 }).to_be_bytes());
        }
        gvar.extend(0x4000u16.to_be_bytes());
        gvar.extend(said);
        let mut out: Vec<_> = all.iter().map(|(t, d)| (*t, d.to_vec())).collect();
        out.push((*b"fvar", fvar));
        out.push((*b"gvar", gvar));
        write_sfnt(0x0001_0000, out)
    }

    /// A cut of a variable font is a font by itself: its letters moved as
    /// the font says, its widths with them, the rest as they were, and
    /// nothing in it that varies.
    #[test]
    fn a_cut_of_a_variable_font_is_a_font_of_its_own() {
        assert!(cuts(SANS).is_empty());
        // Named by the family's own words (2 is "Book" in this face).
        let font = varying(&[(400.0, 2), (800.0, 1)]);
        let named = cuts(&font);
        assert_eq!(named.len(), 2, "{named:?}");
        assert_eq!((named[0].weight, named[1].weight), (400.0, 800.0));
        assert!(named
            .iter()
            .all(|c| c.plain && !c.italic && !c.name.is_empty()));
        // With none named, the weights it has by the hundred.
        let font = varying(&[]);
        let by: Vec<_> = cuts(&font).iter().map(|c| c.name.clone()).collect();
        assert_eq!(by, ["Regular", "Medium", "SemiBold", "Bold", "ExtraBold"]);
        let plain = Face::parse(SANS, 0).unwrap();
        for (weight, moved, wider) in [(400.0, 0.0, 0), (600.0, 50.0, 100), (800.0, 100.0, 200)] {
            let cut = cut_out(&font, &[("wght".into(), weight)]).unwrap();
            assert!(cuts(&cut).is_empty(), "it varies no more");
            let face = Face::parse(&cut, 0).unwrap();
            assert_eq!(face.weight().to_number(), weight as u16);
            for (c, by, more) in [('H', moved, wider), ('e', 0.0, 0), ('\u{e9}', 0.0, 0)] {
                let (a, b) = (plain.glyph_index(c).unwrap(), face.glyph_index(c).unwrap());
                let (mut p, mut q) = (Points::default(), Points::default());
                plain.outline_glyph(a, &mut p);
                face.outline_glyph(b, &mut q);
                let was: Vec<_> = p.contours.iter().flatten().copied().collect();
                let now: Vec<_> = q.contours.iter().flatten().copied().collect();
                assert_eq!(was.len(), now.len(), "{c} at {weight}");
                for (w, n) in was.iter().zip(&now) {
                    assert!((n.0 - w.0 - by as i32).abs() <= 1 && (n.1 - w.1).abs() <= 1);
                }
                assert_eq!(
                    face.glyph_hor_advance(b).unwrap(),
                    plain.glyph_hor_advance(a).unwrap() + more
                );
            }
            chitrakar_render::text::register_font(&format!("Varied {weight}"), cut).unwrap();
        }
    }
}
