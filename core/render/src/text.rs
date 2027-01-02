//! Text rasterization: live [`TextSpec`] objects render to a coverage
//! bitmap at their natural size, then blit through the node transform like
//! any raster. A bundled DejaVu Sans (Bitstream Vera license — see
//! assets/DejaVuSans-LICENSE.txt) is shaped by rustybuzz — so the font's
//! own kerning, ligatures and mark positioning apply, and a script that
//! reorders or joins will work the day a font for it is bundled — and its
//! glyphs are rasterized by ab_glyph. Lines break on `\n`, and a block
//! given a width wraps words to it.

use ab_glyph::{Font, FontRef, ScaleFont};
use chitrakar_color::AuthoredColor;
use chitrakar_doc::{TextSpec, VectorShape};
pub use rustybuzz::ttf_parser;
use std::collections::HashMap;
use std::sync::{OnceLock, RwLock};

const FONT_BYTES: &[u8] = include_bytes!("../assets/DejaVuSans.ttf");

/// The bundled face's name, and what any name nothing answers to means.
pub const DEFAULT_FONT: &str = "DejaVu Sans";

/// One face, as both of its readers see it: ab_glyph for the outlines,
/// rustybuzz for the shaping. Both borrow the same bytes for the life of
/// the process — a font, once registered, is never taken away, which is
/// what lets the readers be handed out as plain references.
pub struct Fonts {
    bytes: &'static [u8],
    font: FontRef<'static>,
    face: rustybuzz::Face<'static>,
}

fn parse(bytes: &'static [u8]) -> Result<Fonts, String> {
    Ok(Fonts {
        bytes,
        font: FontRef::try_from_slice(bytes).map_err(|e| e.to_string())?,
        face: rustybuzz::Face::from_slice(bytes, 0).ok_or("not a font the shaper can read")?,
    })
}

fn bundled() -> &'static Fonts {
    static BUNDLED: OnceLock<Fonts> = OnceLock::new();
    BUNDLED.get_or_init(|| parse(FONT_BYTES).expect("bundled font must parse"))
}

fn registry() -> &'static RwLock<HashMap<String, &'static Fonts>> {
    static REGISTRY: OnceLock<RwLock<HashMap<String, &'static Fonts>>> = OnceLock::new();
    REGISTRY.get_or_init(|| RwLock::new(HashMap::new()))
}

/// Every glyph a reader setting `text` in this face may ask for, on top
/// of the ones this engine set: each character's own (a browser setting
/// tracked text leaves the face's ligatures off and asks for the plain
/// letters), and those the face makes of the whole text shaped as one
/// (a browser shapes across a run of colour, where this stops at it, and
/// so makes a ligature this never did). Cut to only what was set here, an
/// SVG's embedded face drew those letters as nothing.
pub fn glyphs_a_reader_may_ask(face_bytes: &[u8], text: &str) -> std::collections::BTreeSet<u16> {
    let mut out = std::collections::BTreeSet::new();
    let Some(face) = rustybuzz::Face::from_slice(face_bytes, 0) else {
        return out;
    };
    for c in text.chars() {
        if let Some(id) = face.glyph_index(c) {
            out.insert(id.0);
        }
    }
    for line in text.split('\n') {
        if line.is_empty() {
            continue;
        }
        // Whole, and each script of it apart, as a browser shapes them: of
        // a line that began in Cyrillic, the English word's ligatures were
        // never found, and it was drawn without them.
        let line = line.replace('\t', " ");
        let scripts = script_runs(&line);
        let whole = (scripts.len() > 1).then_some((0, line.len()));
        for (from, to) in scripts.iter().copied().chain(whole) {
            let mut buffer = rustybuzz::UnicodeBuffer::new();
            buffer.push_str(&line[from..to]);
            let shaped = rustybuzz::shape(&face, &[], buffer);
            out.extend(shaped.glyph_infos().iter().map(|g| g.glyph_id as u16));
        }
    }
    out
}

/// How a face sets some text where all it does is to stand each letter's
/// own glyph beside the last, a little nearer or farther by the two of them.
#[derive(Debug, Clone, Default)]
pub struct PlainSetting {
    /// Each character's glyph.
    pub glyphs: std::collections::BTreeMap<char, u16>,
    /// What two glyphs together add to the first one's advance, in the
    /// face's units; nought for a pair met and not moved.
    pub kerning: std::collections::BTreeMap<(u16, u16), i16>,
}

/// Lay `text` to what `plain` holds of a face, and say whether it is set
/// as plainly as that: no ligature, no mark, no letter shaped by those
/// beside it. A face for such text needs its kerning said and nothing more.
pub fn set_plainly(face_bytes: &[u8], text: &str, plain: &mut PlainSetting) -> bool {
    let Some(face) = rustybuzz::Face::from_slice(face_bytes, 0) else {
        return false;
    };
    for line in text.split('\n').filter(|l| !l.is_empty()) {
        let line = line.replace('\t', " ");
        let scripts = script_runs(&line);
        let whole = (scripts.len() > 1).then_some((0, line.len()));
        for (from, to) in scripts.iter().copied().chain(whole) {
            let part = &line[from..to];
            let mut buffer = rustybuzz::UnicodeBuffer::new();
            buffer.push_str(part);
            let shaped = rustybuzz::shape(&face, &[], buffer);
            let (infos, at) = (shaped.glyph_infos(), shaped.glyph_positions());
            if infos.len() != part.chars().count() {
                return false;
            }
            // Where each begins: a face may move a letter by its own place or
            // by the width of the one before it, or half by each.
            let mut pen = 0;
            for (i, (k, c)) in part.char_indices().enumerate() {
                let Some(own) = face.glyph_index(c) else {
                    return false;
                };
                let (g, p) = (&infos[i], &at[i]);
                if g.glyph_id != u32::from(own.0)
                    || g.cluster as usize != k
                    || (p.y_offset, p.y_advance) != (0, 0)
                    || (i == 0 && p.x_offset != 0)
                {
                    return false;
                }
                plain.glyphs.insert(c, own.0);
                let wide = i32::from(face.glyph_hor_advance(own).unwrap_or(0));
                let begins = pen + p.x_offset;
                pen += p.x_advance;
                let next = pen + at.get(i + 1).map_or(0, |n| n.x_offset);
                let Ok(by) = i16::try_from(next - begins - wide) else {
                    return false;
                };
                match infos.get(i + 1) {
                    Some(next) => {
                        let pair = (own.0, next.glyph_id as u16);
                        if *plain.kerning.entry(pair).or_insert(by) != by {
                            return false;
                        }
                    }
                    None if by != 0 => return false,
                    None => {}
                }
            }
        }
    }
    true
}

/// The same for each stretch of a block a reader shapes on its own: a
/// browser stops at a change of face or size, and may at one of colour,
/// where [`glyphs_a_reader_may_ask`] runs on. "office" with its "off" in
/// italic asked the italic for an "ff" nothing here had set, and the
/// letters were drawn as nothing. By the face's name.
pub fn glyphs_by_stretch(spec: &TextSpec) -> HashMap<String, std::collections::BTreeSet<u16>> {
    let mut out: HashMap<String, std::collections::BTreeSet<u16>> = HashMap::new();
    if spec.runs.is_empty() {
        return out;
    }
    let l = layout(spec, 1.0);
    for (line, at) in &l.lines {
        // Each piece as it is styled, and each run of pieces set in one
        // face at one size.
        let mut stretches: Vec<(usize, usize, TextSpec)> = Vec::new();
        let mut joined: Option<(usize, usize, TextSpec)> = None;
        // (Offsets into the line, as `pieces_in` gives them.)
        for (from, to, run) in pieces_in(spec, *at, line.len()) {
            let look = spec.styling_under(run.map(|i| &spec.runs[i]));
            stretches.push((from, to, look.clone()));
            joined = match joined.take() {
                Some((a, b, was))
                    if b == from
                        && was.font == look.font
                        && was.bold == look.bold
                        && was.italic == look.italic
                        && was.size == look.size =>
                {
                    Some((a, to, was))
                }
                other => {
                    stretches.extend(other);
                    Some((from, to, look))
                }
            };
        }
        stretches.extend(joined);
        for (from, to, look) in stretches {
            let fonts = fonts_for(&look);
            let asked = out.entry(face_name(&look)).or_default();
            let piece = &line[from..to];
            for (a, b) in script_runs(piece) {
                // Alone, and knowing what stands either side: a letter that
                // joins its neighbour takes its joined shape across a
                // change of face too.
                for among in [false, true] {
                    let mut buffer = rustybuzz::UnicodeBuffer::new();
                    if among {
                        buffer.set_pre_context(&line[..from + a]);
                    }
                    buffer.push_str(&piece[a..b]);
                    if among {
                        buffer.set_post_context(&line[from + b..]);
                    }
                    let shaped = rustybuzz::shape(&fonts.face, &[], buffer);
                    asked.extend(shaped.glyph_infos().iter().map(|g| g.glyph_id as u16));
                }
            }
        }
    }
    out
}

/// The least and the most a wrapped block could be wide and still break
/// its lines where it does, in document pixels: its widest line that
/// fits, and the narrowest of its lines with what the next begins with.
/// Between them a browser given the words breaks them the same, though it
/// measures them a hair differently — which is what the box typed in over
/// the block is set to. A browser counts the tracking after a line's last
/// letter as part of the line, which the page does not, so it is counted
/// in both. None for a block with no wrap. And the widest line of all: a
/// word too long for the wrap, which centred and right-set lines are set to.
pub fn wrap_room(spec: &TextSpec) -> Option<(f32, f32, f32)> {
    if spec.width <= 0.0 {
        return None;
    }
    let lines = lines_of(spec, 1.0);
    let (mut least, mut most) = (0.0f32, f32::MAX);
    let mut widest = 0.0f32;
    for (k, (line, at)) in lines.iter().enumerate() {
        let w = line_width(line, *at, spec, 1.0)
            + hyphen_set(spec, line, *at, 1.0).map_or(0.0, |(_, wide)| wide);
        widest = widest.max(w);
        if w <= spec.width {
            least = least.max(w);
        }
        let Some((next, next_at)) = lines.get(k + 1) else {
            continue;
        };
        if ends_paragraph(spec, line, *at) {
            continue;
        }
        // To the first place the next line could itself end.
        let word = next
            .char_indices()
            .skip(1)
            .find(|(i, c)| *c == ' ' || may_end_between(&next[..*i], &next[*i..]))
            .map_or(next.len(), |(i, _)| i);
        let over = line_width(&spec.text[*at..next_at + word], *at, spec, 1.0);
        if over > spec.width {
            most = most.min(over);
        }
    }
    let after = tracking(spec, 1.0);
    let least = (least + after).max(0.0);
    let most = if most == f32::MAX {
        // Nothing after to come up a line: however wide.
        f32::MAX
    } else {
        most + after
    };
    Some((least, most, widest))
}

/// The stretches of a string each in one script, in order, as byte
/// ranges: what a shaper is to be asked of one at a time, since a face's
/// rules are kept by script and it takes them for one. What belongs to no
/// script of its own — a space, a digit, a mark — goes with the letters
/// before it, or at the start with those after. Chinese and the Japanese
/// kana, written together, are one.
fn script_runs(text: &str) -> Vec<(usize, usize)> {
    use unicode_script::{Script, UnicodeScript};
    if text.is_ascii() {
        return vec![(0, text.len())];
    }
    let mut runs = Vec::new();
    let (mut from, mut now) = (0usize, None);
    for (at, c) in text.char_indices() {
        let script = match c.script() {
            Script::Common | Script::Inherited | Script::Unknown => continue,
            Script::Hiragana | Script::Katakana | Script::Bopomofo => Script::Han,
            other => other,
        };
        if now.is_some_and(|n| n != script) {
            runs.push((from, at));
            from = at;
        }
        now = Some(script);
    }
    runs.push((from, text.len()));
    runs
}

/// Make a face available under `name` for the rest of the process. The
/// bytes are kept for good: a registered font is referenced from every
/// text block that names it, so there is no moment it could be dropped.
/// No face is larger than this: the biggest families there are, every
/// script of them in one collection, are well under it. Said here so a
/// face that can be added is one a saved file can bring back.
pub const FACE_MOST: usize = 64 << 20;

pub fn register_font(name: &str, bytes: Vec<u8>) -> Result<(), String> {
    if bytes.len() > FACE_MOST {
        return Err(format!(
            "this face is {} MB, past the {} MB a face may be",
            bytes.len() >> 20,
            FACE_MOST >> 20
        ));
    }
    // The bundled face answers to its own name and to none: a face
    // registered under either would be listed and never drawn.
    if name.trim().is_empty() || name == DEFAULT_FONT {
        return Err(format!(
            "\"{name}\" is the bundled face's name; register the file under another"
        ));
    }
    // The same face offered again under the same name, which is what
    // happens when two documents carry it or somebody loads the file
    // twice. Answered from what is already registered rather than by
    // parsing and keeping a second copy.
    //
    // Replacing a name with *different* bytes still keeps the old face
    // for good, and that is the design rather than an oversight: what
    // the registry hands out is a `&'static Fonts`, and a render in
    // flight may be holding one, so there is no moment the old face
    // could be freed without a borrow outliving it. The cost is a face's
    // worth of memory per genuine replacement — three quarters of a
    // megabyte for the bundled one — and it is written down here because
    // it is the sort of thing that is otherwise found by wondering where
    // the memory went.
    let read = FontRef::try_from_slice(&bytes).map_err(|e| e.to_string())?;
    // Type is sized by the height a face gives its lines, so a face that
    // gives them none sizes every letter at infinity: taken, it drew
    // nothing, wrote `inf` into SVG and PDF, and stopped the editor at
    // its next zoom.
    let height = read.height_unscaled();
    if !(height.is_finite() && height.abs() > 0.0) {
        return Err(
            "this face gives its lines no height (its ascent and descent are both 0), \
             so there is nothing to size its letters by"
                .to_string(),
        );
    }
    // Nor one whose lines go downward (its ascent below its descent),
    // which drew nothing and wrote a negative size into an SVG, nor one
    // whose lines are a sliver of its letters' square, which set a
    // 40-pixel word two hundred thousand pixels wide.
    let em = read.units_per_em().unwrap_or(1000.0);
    if height < em / 50.0 {
        return Err(format!(
            "this face gives its lines a height of {height} where its letters are {em} tall, \
             so its letters cannot be sized by it"
        ));
    }
    if let Some(why) = outlines_missing(&bytes) {
        return Err(why);
    }
    if let Some(why) = rules_past_reason(&bytes) {
        return Err(why);
    }
    rustybuzz::Face::from_slice(&bytes, 0).ok_or("not a font the shaper can read")?;
    if let Some(why) = composites_past_reason(&bytes) {
        return Err(why);
    }
    if let Ok(map) = registry().read() {
        if map.get(name).is_some_and(|f| f.bytes == bytes) {
            return Ok(());
        }
    }
    // Read once while the bytes are still owned, and given away only
    // once they are known to be a face.
    //
    // A registered face lives for the process — the shaper and the
    // rasterizer both hold borrows of it, so the bytes are leaked on
    // purpose to give them the `'static` they need. The leak used to
    // come *first*, though, with the refusal after it, so a file
    // carrying a face that would not parse handed over its bytes and
    // never got them back: twenty megabytes of not-a-font offered is
    // twenty megabytes still held, and the document opens cleanly so
    // nothing says otherwise. A `.chitra` can carry as many faces as it
    // likes.
    let fonts: &'static Fonts = Box::leak(Box::new(parse(Box::leak(bytes.into_boxed_slice()))?));
    registry()
        .write()
        .map_err(|_| "font registry poisoned")?
        .insert(name.to_string(), fonts);
    FACES_CHANGED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    Ok(())
}

/// One face out of a collection (a `.ttc`, which is how a Mac keeps most of
/// its own fonts, and Windows some): the one of this PostScript name, or the
/// first, as a file of its own. Anything else as it is.
pub fn face_of_collection(bytes: Vec<u8>, postscript: &str) -> Vec<u8> {
    let be32 = |at: usize| -> Option<usize> {
        let b = bytes.get(at..at.checked_add(4)?)?;
        Some(u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as usize)
    };
    if !bytes.starts_with(b"ttcf") {
        return bytes;
    }
    // (One that claims more faces than it has room to name stops the parser.)
    let count = be32(8).unwrap_or(0);
    if count == 0 || count > bytes.len().saturating_sub(12) / 4 {
        return bytes;
    }
    let count = count.min(256);
    let index = (0..count)
        .find(|i| {
            rustybuzz::ttf_parser::Face::parse(&bytes, *i as u32).is_ok_and(|f| {
                f.names().into_iter().any(|n| {
                    n.name_id == rustybuzz::ttf_parser::name_id::POST_SCRIPT_NAME
                        && n.to_string().is_some_and(|s| s == postscript)
                })
            })
        })
        .unwrap_or(0);
    let made = (|| -> Option<Vec<u8>> {
        let from = be32(12 + 4 * index)?;
        let head = bytes.get(from..from.checked_add(12)?)?;
        let tables = usize::from(u16::from_be_bytes([head[4], head[5]]));
        let mut out = head.to_vec();
        let mut body: Vec<u8> = Vec::new();
        let start = 12 + 16 * tables;
        for t in 0..tables {
            let at = from + 12 + 16 * t;
            let entry = bytes.get(at..at.checked_add(16)?)?;
            let (offset, length) = (be32(at + 8)?, be32(at + 12)?);
            let table = bytes.get(offset..offset.checked_add(length)?)?;
            // (Two tables may be one and the same; no face is so large that
            // it matters, but a file made to grow is not let.)
            if body.len() + length > FACE_MOST {
                return None;
            }
            out.extend_from_slice(&entry[..8]);
            out.extend_from_slice(&((start + body.len()) as u32).to_be_bytes());
            out.extend_from_slice(&entry[12..16]);
            body.extend_from_slice(table);
            body.resize(body.len().next_multiple_of(4), 0);
        }
        out.extend_from_slice(&body);
        Some(out)
    })();
    made.unwrap_or(bytes)
}

/// The family a face says it is of.
pub fn family_of(bytes: &[u8]) -> Option<String> {
    use rustybuzz::ttf_parser::{name_id, Face};
    let face = Face::parse(bytes, 0).ok()?;
    [name_id::TYPOGRAPHIC_FAMILY, name_id::FAMILY]
        .into_iter()
        .find_map(|id| {
            face.names()
                .into_iter()
                .filter(|n| n.name_id == id && n.is_unicode())
                .find_map(|n| n.to_string())
        })
}

/// Every face registered, by the name it goes by here.
pub fn registered() -> Vec<(String, &'static [u8])> {
    let mut all: Vec<_> = registry()
        .read()
        .map(|r| r.iter().map(|(n, f)| (n.clone(), f.bytes)).collect())
        .unwrap_or_default();
    all.sort_by(|a: &(String, _), b| a.0.cmp(&b.0));
    all
}

/// Why a face has no letters to draw, if it has none: a file cut short,
/// whose tables say they go on past its end, or one that holds pictures of
/// letters alone. Taken, all the text set in it was gone without a word.
fn outlines_missing(bytes: &[u8]) -> Option<String> {
    let be = |at: usize, n: usize| -> Option<usize> {
        let b = bytes.get(at..at.checked_add(n)?)?;
        Some(b.iter().fold(0, |v, b| v << 8 | *b as usize))
    };
    let dir = if bytes.starts_with(b"ttcf") {
        be(12, 4)?
    } else {
        0
    };
    let (mut outlines, mut short) = (false, false);
    for i in 0..be(dir + 4, 2)? {
        let entry = dir + 12 + 16 * i;
        let (Some(tag), Some(from), Some(long)) = (
            bytes.get(entry..entry + 4),
            be(entry + 8, 4),
            be(entry + 12, 4),
        ) else {
            short = true;
            break;
        };
        let drawn = matches!(tag, b"glyf" | b"CFF " | b"CFF2");
        outlines |= drawn && long > 0;
        // (The others a letter needs; one with a layout table cut off still
        // draws, unshaped.)
        if drawn
            || matches!(
                tag,
                b"loca" | b"head" | b"hhea" | b"hmtx" | b"maxp" | b"cmap"
            )
        {
            short |= from.checked_add(long).is_none_or(|end| end > bytes.len());
        }
    }
    if short {
        Some("this font file is cut short: part of its letters is missing".into())
    } else if !outlines {
        Some("this face has no outlines to draw its letters from".into())
    } else {
        None
    }
}

/// The most pieces one glyph may be drawn from, all its composites
/// opened out. A real face's most elaborate letter is a few dozen.
const GLYPH_PIECES_MOST: u64 = 4096;

/// The most points one glyph's outline may have, all its composites
/// opened out: a simple glyph can say 65,535 of its own, and a real
/// face's heaviest letter is a few thousand. Half a million let seven
/// copies of the heaviest glyph through, and with the substitutions a
/// shaper allows each letter (`shaped`) twenty of them held the page for
/// seconds a frame.
const GLYPH_POINTS_MOST: u64 = 100_000;

/// Why a face's substitutions open a letter out past what a letter is,
/// if they do: what the shaper's own guard catches as text is set, said
/// of a face that is shaped where that guard is not (an SVG's carried
/// face, set by the SVG reader's own shaper). A face of 15 KB turned each
/// H into sixteen thousand glyphs there, and held the page eighteen
/// seconds a zoom.
pub fn substitutes_past_reason(bytes: &[u8]) -> Option<String> {
    if let Some(why) = rules_past_reason(bytes) {
        return Some(why);
    }
    let face = rustybuzz::Face::from_slice(bytes, 0)?;
    // The characters it maps, a few thousand at most: each shaped alone
    // must come out a handful of glyphs, as the shaper's own guard holds
    // (eight a letter and eight more).
    let mut chars = Vec::new();
    if let Some(cmap) = face.tables().cmap {
        for sub in cmap.subtables {
            if !sub.is_unicode() {
                continue;
            }
            sub.codepoints(|c| {
                if chars.len() < 4096 {
                    if let Some(c) = char::from_u32(c) {
                        chars.push(c);
                    }
                }
            });
        }
    }
    chars.sort_unstable();
    chars.dedup();
    for c in chars {
        let mut buffer = rustybuzz::UnicodeBuffer::new();
        buffer.push_str(&c.to_string());
        if rustybuzz::shape(&face, &[], buffer).len() > 16 {
            return Some(format!(
                "its substitutions make {} into more glyphs than a letter has",
                c.escape_unicode()
            ));
        }
    }
    None
}

/// Why a face's substitution or placing rules are past reading, if they
/// are. The shaper reads every table of every rule as the face is opened,
/// and a face can list one table under many: 75 KB of ten thousand rules
/// sharing ten thousand tables ran the engine out of memory before
/// anything had been asked of it. A real face's come to a few thousand.
pub fn rules_past_reason(bytes: &[u8]) -> Option<String> {
    const RULES_MOST: usize = 5_000_000;
    let be16 = |at: usize| -> Option<usize> {
        bytes
            .get(at..at.checked_add(2)?)
            .map(|b| u16::from_be_bytes([b[0], b[1]]) as usize)
    };
    let be32 = |at: usize| -> Option<usize> { Some(be16(at)? << 16 | be16(at + 2)?) };
    // What reading one table costs: itself, and the glyphs its coverage
    // lists.
    let cost = |at: usize| -> usize {
        let covered = || {
            let coverage = at.checked_add(be16(at + 2)?)?;
            matches!(be16(coverage)?, 1 | 2).then(|| be16(coverage + 2))?
        };
        1 + covered().unwrap_or(0)
    };
    // Whether every glyph list a rule that looks at its neighbours names is
    // there: the shaper takes each to be, and one that pointed nowhere
    // stopped the engine at the first letter it was asked about.
    let points_nowhere = |sub: usize, kind: usize, placing: bool| -> bool {
        let list = |at: usize| -> Option<()> {
            let of = be16(at)?;
            let on = sub.checked_add(of)?;
            let each = match (of, be16(on)?) {
                (0, _) => return None,
                (_, 1) => 2,
                (_, 2) => 6,
                _ => return None,
            };
            let end = on + 4 + be16(on + 2)? * each;
            (end <= bytes.len()).then_some(())
        };
        // `n` lists from `at`: where they end, or nothing where one is not
        // there.
        let lists = |at: usize, n: usize| -> Option<usize> {
            for i in 0..n {
                list(at + i * 2)?;
            }
            Some(at + n * 2)
        };
        let counted = |at: usize| lists(at + 2, be16(at)?);
        let kind = if placing {
            kind.saturating_sub(2)
        } else {
            kind
        };
        let read = || -> Option<()> {
            match (kind, be16(sub)?) {
                (5, 3) => lists(sub + 6, be16(sub + 2)?).map(|_| ()),
                (6, 3) => counted(counted(counted(sub + 2)?)?).map(|_| ()),
                (8, 1) if !placing => counted(counted(sub + 4)?).map(|_| ()),
                _ => Some(()),
            }
        };
        sub < bytes.len() && read().is_none()
    };
    let dir = if bytes.starts_with(b"ttcf") {
        be32(12)?
    } else {
        0
    };
    for i in 0..be16(dir.checked_add(4)?)? {
        let record = dir + 12 + i * 16;
        let placing = bytes.get(record..record + 4) == Some(b"GPOS");
        let extension = match bytes.get(record..record + 4)? {
            b"GSUB" => 7,
            b"GPOS" => 9,
            _ => continue,
        };
        let mut read = 0usize;
        let mut nowhere = false;
        let mut table = || -> Option<()> {
            let at = be32(record + 8)?;
            let rules = at.checked_add(be16(at + 8)?)?;
            for r in 0..be16(rules)? {
                let Some(rule) = be16(rules + 2 + r * 2).map(|o| rules + o) else {
                    break;
                };
                let (Some(kind), Some(tables)) = (be16(rule), be16(rule + 4)) else {
                    continue;
                };
                for t in 0..tables {
                    let Some(mut sub) = be16(rule + 6 + t * 2).map(|o| rule + o) else {
                        break;
                    };
                    let mut kind = kind;
                    if kind == extension {
                        if let (Some(of), Some(far)) = (be16(sub + 2), be32(sub + 4)) {
                            kind = of;
                            sub = sub.saturating_add(far);
                        }
                    }
                    if points_nowhere(sub, kind, placing) {
                        nowhere = true;
                        return None;
                    }
                    read += if sub < bytes.len() { cost(sub) } else { 1 };
                    if read > RULES_MOST {
                        return None;
                    }
                }
            }
            Some(())
        };
        table();
        if nowhere {
            return Some("a rule for its letters points at a list that is not there".to_string());
        }
        if read > RULES_MOST {
            return Some("this face has more rules for its letters than can be read".to_string());
        }
    }
    None
}

/// Why a face's composite glyphs are past drawing, if they are: a glyph
/// made of another glyph twice, that one of the next twice and so on is
/// two to the power of the chain's length in outlines — a face changed
/// in fifty bytes a glyph stopped the engine at its first letter, or
/// held the page for minutes turning one letter to outlines. A glyph
/// that is made of itself is refused too, and one made of more pieces
/// than any letter is. A face that lists a table it needs twice is
/// refused: the renderer and this could each have read a different one.
/// A face of CFF outlines is asked the same of its subroutines
/// (`cff_past_reason`).
///
/// Of a collection (.ttc), the face that is drawn: the first, which is
/// the only one the renderer and the shaper read. Every face was asked,
/// and four thousand faces over one shared table of 65,535 glyphs held
/// the engine for thirteen seconds asking the same table again each time.
pub fn composites_past_reason(bytes: &[u8]) -> Option<String> {
    let be32 = |at: usize| -> Option<usize> {
        bytes
            .get(at..at + 4)
            .map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as usize)
    };
    if bytes.starts_with(b"ttcf") {
        return face_composites_past(bytes, be32(12)?);
    }
    face_composites_past(bytes, 0)
}

/// `composites_past_reason` for the one face whose table directory starts
/// at `dir`.
fn face_composites_past(bytes: &[u8], dir: usize) -> Option<String> {
    let be16 = |at: usize| -> Option<u16> {
        bytes
            .get(at..at + 2)
            .map(|b| u16::from_be_bytes([b[0], b[1]]))
    };
    let be32 = |at: usize| -> Option<u32> {
        bytes
            .get(at..at + 4)
            .map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    };
    let tables = be16(dir + 4)? as usize;
    let record = |i: usize| dir + 12 + i * 16;
    // The outlines' own tables too: listed twice, the outliner drew from
    // the last and the count was asked of the first.
    for tag in [b"glyf", b"loca", b"head", b"maxp", b"CFF ", b"CFF2"] {
        let listed = (0..tables)
            .filter(|&i| bytes.get(record(i)..record(i) + 4) == Some(&tag[..]))
            .count();
        if listed > 1 {
            return Some("this face lists one of its tables twice".to_string());
        }
    }
    let find = |tag: &[u8; 4]| -> Option<(usize, usize)> {
        (0..tables).find_map(|i| {
            let at = record(i);
            (bytes.get(at..at + 4)? == tag)
                .then(|| Some((be32(at + 8)? as usize, be32(at + 12)? as usize)))
                .flatten()
        })
    };
    for (tag, cff2) in [(b"CFF ", false), (b"CFF2", true)] {
        if let Some((at, len)) = find(tag) {
            if let Some(why) = bytes
                .get(at..at.checked_add(len)?)
                .and_then(|table| cff_past_reason(table, cff2))
            {
                return Some(why);
            }
        }
    }
    let (glyf, glyf_len) = find(b"glyf")?;
    let (loca, _) = find(b"loca")?;
    let (head, _) = find(b"head")?;
    let (maxp, _) = find(b"maxp")?;
    let long = be16(head + 50)? != 0;
    let count = be16(maxp + 4)? as usize;
    let span = |g: usize| -> Option<(usize, usize)> {
        let (a, b) = if long {
            (
                be32(loca + g * 4)? as usize,
                be32(loca + g * 4 + 4)? as usize,
            )
        } else {
            (
                be16(loca + g * 2)? as usize * 2,
                be16(loca + g * 2 + 2)? as usize * 2,
            )
        };
        (a <= b && b <= glyf_len).then_some((glyf + a, glyf + b))
    };
    // The glyphs a composite is drawn from, in its own order; `None` for
    // one of more pieces than any letter is drawn from.
    let parts = |g: usize| -> Option<Vec<usize>> {
        let mut out = Vec::new();
        let Some((a, b)) = span(g) else {
            return Some(out);
        };
        if b - a < 10 || be16(a).is_none_or(|n| (n as i16) >= 0) {
            return Some(out);
        }
        let mut at = a + 10;
        while let (Some(flags), Some(child)) = (be16(at), be16(at + 2)) {
            out.push(child as usize);
            if out.len() as u64 > GLYPH_PIECES_MOST {
                return None;
            }
            at += 4 + if flags & 0x0001 != 0 { 4 } else { 2 };
            at += if flags & 0x0008 != 0 {
                2
            } else if flags & 0x0040 != 0 {
                4
            } else if flags & 0x0080 != 0 {
                8
            } else {
                0
            };
            if flags & 0x0020 == 0 || at >= b {
                break;
            }
        }
        Some(out)
    };
    let too_many = || {
        Some(format!(
            "a glyph in this face is drawn from more than {GLYPH_PIECES_MOST} pieces, past what is drawn"
        ))
    };
    // The points a simple glyph's outline has: what a piece of a
    // composite costs to draw. Counted as one each, four thousand copies
    // of one glyph of 65,535 points passed as four thousand pieces, and
    // the letter they made stopped the engine at its first frame.
    let points = |g: usize| -> u64 {
        let Some((a, b)) = span(g) else {
            return 1;
        };
        match be16(a) {
            Some(n) if b - a >= 10 && (n as i16) > 0 => {
                be16(a + 10 + 2 * (n as usize - 1)).map_or(1, |last| u64::from(last) + 1)
            }
            _ => 1,
        }
    };
    let too_heavy = || {
        Some(format!(
            "a glyph in this face is drawn from more than {GLYPH_POINTS_MOST} points, past what is drawn"
        ))
    };
    // Pieces and points each glyph opens out to, worked out once each;
    // `None` while a glyph is being worked out, so one reached again is a
    // loop.
    let add = |(a, b): (u64, u64), (c, d): (u64, u64)| (a.saturating_add(c), b.saturating_add(d));
    let mut pieces: Vec<Option<Option<(u64, u64)>>> = vec![None; count];
    for start in 0..count {
        if pieces[start].is_some() {
            continue;
        }
        let Some(first) = parts(start) else {
            return too_many();
        };
        let mut stack: Vec<(usize, Vec<usize>, (u64, u64))> = vec![(start, first, (0, 0))];
        pieces[start] = Some(None);
        while let Some((g, mut left, sum)) = stack.pop() {
            match left.pop() {
                None => {
                    let total = if sum.0 == 0 { (1, points(g)) } else { sum };
                    if total.0 > GLYPH_PIECES_MOST {
                        return too_many();
                    }
                    if total.1 > GLYPH_POINTS_MOST {
                        return too_heavy();
                    }
                    pieces[g] = Some(Some(total));
                    if let Some(up) = stack.last_mut() {
                        up.2 = add(up.2, total);
                    }
                }
                Some(child) if child >= count => {
                    stack.push((g, left, sum));
                }
                Some(child) => match pieces[child] {
                    Some(Some(n)) => stack.push((g, left, add(sum, n))),
                    Some(None) => {
                        return Some("a glyph in this face is drawn from itself".to_string())
                    }
                    None => {
                        if stack.len() > 64 {
                            return Some(
                                "a glyph in this face is nested past what is drawn".to_string(),
                            );
                        }
                        let Some(next) = parts(child) else {
                            return too_many();
                        };
                        stack.push((g, left, sum));
                        pieces[child] = Some(None);
                        stack.push((child, next, (0, 0)));
                    }
                },
            }
        }
    }
    None
}

/// The most steps one glyph's charstring may take, its subroutines run
/// out: a real face's most elaborate letter is a few thousand.
const CHARSTRING_STEPS_MOST: u64 = 200_000;

/// The most steps asking a whole face may take, every glyph together.
const CFF_CHECK_STEPS_MOST: u64 = 50_000_000;

/// How deep subroutines call one another before the outliner stops,
/// as ttf-parser's does (its `STACK_LIMIT`).
const CFF_NESTING_MOST: u8 = 10;

/// Why a CFF or CFF2 table's glyphs are past drawing, if they are: a
/// glyph whose subroutines each call the next twenty times, eight deep,
/// is twenty to the eighth steps — a face of a thousand bytes held the
/// engine for twenty seconds drawing its first letter, and another took
/// a gigabyte. The outliner limits how deep calls go, not how many there
/// are, so they are counted here: each subroutine's steps worked out
/// once for the state it is called in, and a glyph past
/// `CHARSTRING_STEPS_MOST` refused. A subroutine is named by the number
/// pushed just before the call; the outliner reads no arithmetic, so it
/// can be named no other way. What cannot be read is passed over: the
/// outliner refuses it too, and draws nothing.
fn cff_past_reason(t: &[u8], cff2: bool) -> Option<String> {
    let be16 = |at: usize| -> Option<usize> {
        t.get(at..at + 2)
            .map(|b| u16::from_be_bytes([b[0], b[1]]) as usize)
    };
    let be32 = |at: usize| -> Option<usize> {
        t.get(at..at + 4)
            .map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as usize)
    };
    // An INDEX: its entries' spans, and where it ends.
    let index = |at: usize, wide: bool| -> Option<(Vec<(usize, usize)>, usize)> {
        let (count, mut p) = if wide {
            (be32(at)?, at + 4)
        } else {
            (be16(at)?, at + 2)
        };
        // A count of all ones is read as none by the outliner, which goes
        // on from just after it: refused here, a bomb in the local
        // subroutines behind it was let in with it.
        if count == 0 || (wide && count == u32::MAX as usize) {
            return Some((Vec::new(), p));
        }
        let size = *t.get(p)? as usize;
        p += 1;
        // Counted without wrapping: a count of 0xFFFFFFFF went round to
        // nought on a 32-bit engine and asked for a list that size.
        if !(1..=4).contains(&size)
            || count.checked_add(1)?.checked_mul(size)? > t.len().saturating_sub(p)
        {
            return None;
        }
        let offset = |i: usize| -> Option<usize> {
            let s = p + i * size;
            Some(
                t.get(s..s + size)?
                    .iter()
                    .fold(0usize, |a, &x| a << 8 | x as usize),
            )
        };
        let data = p + (count + 1) * size - 1;
        // Offsets count from one. A last offset of nought is a list with
        // nothing in it that ends where its offsets do, as the outliner
        // reads it: taken as one byte back, the next list was read a
        // byte early, as nothing, and a bomb behind it was let in.
        let last = offset(count)?;
        if last == 0 {
            return Some((Vec::new(), data + 1));
        }
        let mut out = Vec::with_capacity(count.min(t.len()));
        for i in 0..count {
            let (oa, ob) = (offset(i)?, offset(i + 1)?);
            let (a, b) = (data + oa, data + ob);
            // One entry that cannot be read is that entry gone, as the
            // outliner has it, not the whole list: dropping the list let
            // in a face whose other entries were a bomb. An offset of
            // nought is one the outliner cannot read.
            if oa == 0 || ob == 0 || a > b || b > t.len() {
                out.push((a.min(t.len()), a.min(t.len())));
                continue;
            }
            out.push((a, b));
        }
        Some((out, data + last))
    };
    // A DICT read as the outliner reads one: each operator with its
    // operands, or `None` for operands one of which cannot be read. Real
    // numbers are read as numbers — taken for nought, an offset written
    // as one pointed the count at nothing and the face was let in — and
    // past 48 operands no more are kept.
    let dict = |d: &[u8]| -> Vec<(u16, Option<Vec<f64>>)> {
        let (mut out, mut nums, mut i) = (Vec::new(), Some(Vec::new()), 0usize);
        while i < d.len() {
            let b = d[i];
            if b <= 27 || b == 31 || b == 255 {
                let op = if b == 12 {
                    i += 1;
                    match d.get(i) {
                        Some(&x) => 1200 + x as u16,
                        None => break,
                    }
                } else {
                    b as u16
                };
                i += 1;
                out.push((op, nums.replace(Vec::new())));
                continue;
            }
            let value: Option<f64> = match b {
                28 => {
                    let Some(x) = d.get(i + 1..i + 3) else { break };
                    i += 3;
                    Some(i16::from_be_bytes([x[0], x[1]]) as f64)
                }
                29 => {
                    let Some(x) = d.get(i + 1..i + 5) else { break };
                    i += 5;
                    Some(i32::from_be_bytes([x[0], x[1], x[2], x[3]]) as f64)
                }
                30 => {
                    i += 1;
                    let (mut text, mut ok, mut ended) = (String::new(), true, false);
                    while i < d.len() {
                        let byte = d[i];
                        i += 1;
                        for nibble in [byte >> 4, byte & 15] {
                            if nibble == 15 {
                                ended = true;
                                break;
                            }
                            match nibble {
                                0..=9 => text.push((b'0' + nibble) as char),
                                10 => text.push('.'),
                                11 => text.push('E'),
                                12 => text.push_str("E-"),
                                14 => text.push('-'),
                                _ => ok = false,
                            }
                        }
                        if ended {
                            break;
                        }
                    }
                    (ok && ended && text.len() <= 64)
                        .then(|| text.parse::<f64>().ok())
                        .flatten()
                }
                32..=246 => {
                    i += 1;
                    Some(b as f64 - 139.0)
                }
                247..=250 => {
                    let Some(&x) = d.get(i + 1) else { break };
                    i += 2;
                    Some((b as f64 - 247.0) * 256.0 + x as f64 + 108.0)
                }
                _ => {
                    let Some(&x) = d.get(i + 1) else { break };
                    i += 2;
                    Some(-(b as f64 - 251.0) * 256.0 - x as f64 - 108.0)
                }
            };
            nums = match (nums, value) {
                (Some(mut n), Some(v)) => {
                    if n.len() < 48 {
                        n.push(v);
                    }
                    Some(n)
                }
                _ => None,
            };
        }
        out
    };
    type Dict = [(u16, Option<Vec<f64>>)];
    // An operator's operands as the outliner takes them, where it is said
    // more than once: the last, in the top DICT and a CFF Private alike.
    let last = |d: &Dict, op: u16| -> Option<Option<Vec<f64>>> {
        d.iter()
            .rev()
            .find(|(o, _)| *o == op)
            .map(|(_, n)| n.clone())
    };
    let first = |d: &Dict, op: u16| -> Option<Option<Vec<f64>>> {
        d.iter().find(|(o, _)| *o == op).map(|(_, n)| n.clone())
    };
    let offset = |n: &Option<Vec<f64>>| -> Option<usize> {
        let n = n.as_ref()?;
        (n.len() == 1)
            .then(|| usize::try_from(n[0] as i32).ok())
            .flatten()
    };
    let range = |n: &Option<Vec<f64>>| -> Option<(usize, usize)> {
        let n = n.as_ref()?;
        if n.len() != 2 {
            return None;
        }
        let len = usize::try_from(n[0] as i32).ok()?;
        let start = usize::try_from(n[1] as i32).ok()?;
        Some((start, start.checked_add(len)?))
    };
    // The top DICT, and the global subroutines after it. What the outliner
    // cannot read draws nothing at all, and is let in.
    // The header is at least as long as the outliner takes it to be: a
    // size written smaller is read past all the same.
    let hdr = (*t.get(2)? as usize).max(if cff2 { 5 } else { 4 });
    let (top, gsubrs) = if cff2 {
        let len = be16(3)?;
        let top = dict(t.get(hdr..hdr.checked_add(len)?)?);
        (top, index(hdr + len, true)?.0)
    } else {
        let (_, names_end) = index(hdr, false)?;
        let (tops, tops_end) = index(names_end, false)?;
        let (_, strings_end) = index(tops_end, false)?;
        let &(a, b) = tops.first()?;
        (dict(&t[a..b]), index(strings_end, false)?.0)
    };
    // Every CharStrings it says must be read; the last is the one.
    let mut charstrings_at = None;
    for (op, n) in &top {
        if *op == 17 {
            charstrings_at = Some(offset(n)?);
        }
    }
    let charstrings = index(charstrings_at.filter(|&at| at != 0)?, cff2)?.0;
    // A Private DICT's own subroutines, at `range`: `None` where the
    // outliner finds none, and an outer `None` where it reads no glyph.
    let locals_at =
        |(start, end): (usize, usize), last_subrs: bool| -> Option<Option<Vec<(usize, usize)>>> {
            let private = dict(t.get(start..end)?);
            let subrs = if last_subrs {
                last(&private, 19)
            } else {
                first(&private, 19)
            };
            let Some(rel) = subrs.as_ref().and_then(offset) else {
                return Some(None);
            };
            let Some(at) = start.checked_add(rel) else {
                return Some(None);
            };
            Some(Some(index(at, cff2)?.0))
        };
    // Which set of local subroutines each glyph reads, as the outliner
    // finds it: a plain CFF face's Private; a CID-keyed one's (it has an
    // ROS) through its FDSelect, the first range that holds the glyph;
    // and a CFF2 face's, for every glyph, the first font DICT whose
    // Private has any — its FDSelect is not read. A glyph the outliner
    // finds none for has none.
    let mut sets: Vec<Vec<(usize, usize)>> = Vec::new();
    let mut set_of_glyph: Option<Vec<usize>> = None;
    let n = charstrings.len();
    if cff2 {
        if let Some(fds) = last(&top, 1236).as_ref().and_then(offset) {
            for (a, b) in index(fds, true)?.0 {
                let fd = dict(&t[a..b]);
                let Some(private) = first(&fd, 18).as_ref().and_then(range) else {
                    continue;
                };
                t.get(private.0..private.1)?;
                if let Some(subrs) = locals_at(private, false)? {
                    sets.push(subrs);
                    break;
                }
            }
        }
    } else if last(&top, 1230).is_some() {
        let charset = last(&top, 15).as_ref().and_then(offset);
        let fd_array = last(&top, 1236).as_ref().and_then(offset);
        let fd_select = last(&top, 1237).as_ref().and_then(offset);
        let (Some(charset), Some(fd_array), Some(sel)) = (charset, fd_array, fd_select) else {
            return None;
        };
        if charset <= 2 {
            return None;
        }
        for (a, b) in index(fd_array, false)?.0 {
            let fd = dict(&t[a..b]);
            let subrs = first(&fd, 18)
                .as_ref()
                .and_then(range)
                .and_then(|r| locals_at(r, true).flatten())
                .unwrap_or_default();
            sets.push(subrs);
        }
        let mut fds = vec![usize::MAX; n];
        match *t.get(sel)? {
            0 => {
                t.get(sel + 1..sel + 1 + n)?;
                for (g, fd) in fds.iter_mut().enumerate() {
                    *fd = t[sel + 1 + g] as usize;
                }
            }
            3 => {
                // Range by range, each giving its font DICT to the glyphs
                // it holds that no range before it has: the first range
                // that holds a glyph is its, as the outliner looks. Asked
                // glyph by glyph, every range for every glyph, a face of
                // 65,535 ranges took fifteen seconds to check.
                let ranges = be16(sel + 1).unwrap_or(0);
                // The next glyph from each not yet given one.
                let mut next: Vec<usize> = (0..=n).collect();
                let find = |next: &mut Vec<usize>, g: usize| -> usize {
                    let mut root = g;
                    while next[root] != root {
                        root = next[root];
                    }
                    let mut at = g;
                    while next[at] != root {
                        let up = next[at];
                        next[at] = root;
                        at = up;
                    }
                    root
                };
                if ranges > 0 {
                    if let (Some(mut first), Some(mut fd)) =
                        (be16(sel + 3), t.get(sel + 5).map(|&f| f as usize))
                    {
                        for r in 1..=ranges {
                            let Some(end) = be16(sel + 3 + r * 3) else {
                                break;
                            };
                            let mut g = find(&mut next, first.min(n));
                            while g < end.min(n) {
                                fds[g] = fd;
                                next[g] = g + 1;
                                g = find(&mut next, g + 1);
                            }
                            let Some(&f) = t.get(sel + 5 + r * 3) else {
                                break;
                            };
                            fd = f as usize;
                            first = end;
                        }
                    }
                }
            }
            _ => return None,
        }
        set_of_glyph = Some(fds);
    } else if let Some(private) = last(&top, 18).as_ref().and_then(range) {
        sets.push(locals_at(private, true)?.unwrap_or_default());
    }
    // Where an accented letter's two glyphs are (`seac`): its codes read
    // through the standard encoding to names, and the names found in the
    // face's charset, as the outliner finds them.
    let charset = if cff2 {
        None
    } else {
        Some(last(&top, 15).as_ref().and_then(offset).unwrap_or(0))
    };
    // A number off the outliner's stack as it makes it an integer: a
    // float of single precision cut toward zero, when it is in range.
    fn whole(v: f64) -> Option<i32> {
        (v >= i32::MIN as f32 as f64 && v < i32::MAX as f32 as f64).then_some(v as i32)
    }
    let seac_glyph = |code: f64| -> Option<usize> {
        let code = u8::try_from(whole(code)?).ok()? as usize;
        let sid = STANDARD_ENCODING[code] as usize;
        let n = charstrings.len();
        match charset? {
            0 => (code <= 228).then_some(sid),
            1 | 2 => (sid == 0).then_some(0),
            off => {
                if sid == 0 {
                    return Some(0);
                }
                let format = *t.get(off)?;
                let mut g = 1usize;
                let mut p = off + 1;
                while g < n {
                    match format {
                        0 => {
                            if be16(p)? == sid {
                                return Some(g);
                            }
                            p += 2;
                            g += 1;
                        }
                        1 | 2 => {
                            let first = be16(p)?;
                            let left = if format == 1 {
                                *t.get(p + 2)? as usize
                            } else {
                                be16(p + 2)?
                            };
                            if (first..=first + left).contains(&sid) {
                                return Some(g + sid - first);
                            }
                            g += left + 1;
                            p += if format == 1 { 3 } else { 4 };
                        }
                        _ => return None,
                    }
                }
                None
            }
        }
        .filter(|g| *g < n)
    };
    let bias = |n: usize| -> i64 {
        if n < 1240 {
            107
        } else if n < 33900 {
            1131
        } else {
            32768
        }
    };
    // The variation regions each of a CFF2 face's variation data sets
    // has (its `vsindex` picks one), which `blend` reads its deltas by.
    let regions: Vec<Option<u16>> = if cff2 {
        last(&top, 24)
            .as_ref()
            .and_then(offset)
            .map(|off| {
                let ivs = off + 2;
                let count = if be16(ivs) == Some(1) {
                    be16(ivs + 6).unwrap_or(0)
                } else {
                    0
                };
                (0..count)
                    .map(|i| {
                        let data = ivs + be32(ivs + 8 + i * 4)?;
                        be16(data + 4).map(|k| k as u16)
                    })
                    .collect()
            })
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    // The outliner's state as a charstring is run: the stems so far, its
    // stack of numbers (single-precision, as it keeps them; NaN for one
    // a `blend` has made, which is not known here), whether an accented
    // letter has been begun (`seac`, after which an `endchar` ends only
    // the charstring it is in), whether the advance width has been read,
    // and how many regions a CFF2 `blend` reads. Every part of it is
    // carried into and out of every call, as the outliner carries it,
    // so each subroutine is worked out once for each state it is called
    // in; a face whose states are many enough to escape that runs out of
    // `CFF_CHECK_STEPS_MOST` and is refused.
    #[derive(Clone, PartialEq, Eq, Hash)]
    struct State {
        stems: u32,
        stack: Vec<u64>,
        seac: bool,
        width: bool,
        regions: u16,
    }
    #[derive(Clone)]
    struct Ran {
        steps: u64,
        state: State,
        ended: bool,
    }
    // Which locals a run sees, what is run (0 a local subroutine, 1 a
    // global one, 2 a glyph's own charstring), which one, how deep, and
    // the state it is run in.
    type Key = (u32, u8, u32, u8, State);
    struct Walk<'a> {
        t: &'a [u8],
        cff2: bool,
        gsubrs: &'a [(usize, usize)],
        charstrings: &'a [(usize, usize)],
        regions: &'a [Option<u16>],
        memo: std::collections::HashMap<Key, Ran>,
        spent: u64,
        // A subroutine named by a number a `blend` made, which only the
        // face's variations say: refused, as no face names one so.
        unknowable: bool,
        // A `blend` with nothing on the stack, which the outliner takes
        // one past the start of its stack for and stops the engine on.
        blends_nothing: bool,
    }
    impl Walk<'_> {
        #[allow(clippy::too_many_arguments)]
        fn call(
            &mut self,
            kind: u8,
            idx: usize,
            locals: &[(usize, usize)],
            set: u32,
            depth: u8,
            state: State,
            bias: &dyn Fn(usize) -> i64,
            seac: &dyn Fn(f64) -> Option<usize>,
        ) -> Ran {
            let key = (set, kind, idx as u32, depth, state.clone());
            if let Some(r) = self.memo.get(&key) {
                return r.clone();
            }
            let span = match kind {
                0 => locals[idx],
                1 => self.gsubrs[idx],
                _ => self.charstrings[idx],
            };
            let r = self.run(span, locals, set, depth, state, bias, seac);
            self.memo.insert(key, r.clone());
            r
        }

        #[allow(clippy::too_many_arguments)]
        fn run(
            &mut self,
            (a, b): (usize, usize),
            locals: &[(usize, usize)],
            set: u32,
            depth: u8,
            mut st: State,
            bias: &dyn Fn(usize) -> i64,
            seac: &dyn Fn(f64) -> Option<usize>,
        ) -> Ran {
            let t = self.t;
            let cff2 = self.cff2;
            let most = if cff2 { 513 } else { 48 };
            let (mut steps, mut i) = (0u64, a);
            let done = |steps, state, ended| Ran {
                steps,
                state,
                ended,
            };
            let num = |v: u64| f64::from_bits(v);
            while i < b {
                steps += 1;
                self.spent += 1;
                if steps > CHARSTRING_STEPS_MOST || self.spent > CFF_CHECK_STEPS_MOST {
                    return done(steps.max(CHARSTRING_STEPS_MOST + 1), st, true);
                }
                let op = t[i];
                // Numbers made as the outliner makes them, in single
                // precision: 293.99998 is 294 to it, and the subroutine
                // it named was not the one counted here.
                let number: Option<f32> = match op {
                    28 => {
                        let Some(x) = t.get(i + 1..i + 3) else {
                            return done(steps, st, true);
                        };
                        i += 3;
                        Some(i16::from_be_bytes([x[0], x[1]]) as f32)
                    }
                    32..=246 => {
                        i += 1;
                        Some((op as i16 - 139) as f32)
                    }
                    247..=250 => {
                        let Some(&x) = t.get(i + 1) else {
                            return done(steps, st, true);
                        };
                        i += 2;
                        Some(((op as i16 - 247) * 256 + x as i16 + 108) as f32)
                    }
                    251..=254 => {
                        let Some(&x) = t.get(i + 1) else {
                            return done(steps, st, true);
                        };
                        i += 2;
                        Some((-(op as i16 - 251) * 256 - x as i16 - 108) as f32)
                    }
                    255 => {
                        let Some(x) = t.get(i + 1..i + 5) else {
                            return done(steps, st, true);
                        };
                        i += 5;
                        Some(i32::from_be_bytes([x[0], x[1], x[2], x[3]]) as f32 / 65536.0)
                    }
                    _ => None,
                };
                if let Some(v) = number {
                    // Past its stack the outliner refuses the glyph: 48
                    // numbers for CFF, 513 for CFF2.
                    if st.stack.len() >= most {
                        return done(steps, st, true);
                    }
                    st.stack.push((v as f64).to_bits());
                    continue;
                }
                // What an operator draws is as long as what it is given.
                steps += st.stack.len() as u64;
                let n = st.stack.len();
                match op {
                    1 | 3 | 18 | 23 | 19 | 20 => {
                        if !cff2 && n % 2 == 1 {
                            st.width = true;
                        }
                        st.stems = st.stems.saturating_add((n / 2) as u32);
                        st.stack.clear();
                        i += 1;
                        if op == 19 || op == 20 {
                            i += (st.stems as usize).div_ceil(8);
                        }
                    }
                    10 | 29 => {
                        let Some(v) = st.stack.pop().map(num) else {
                            return done(steps, st, true);
                        };
                        if v.is_nan() {
                            self.unknowable = true;
                            return done(steps, st, true);
                        }
                        let (kind, len) = if op == 10 {
                            (0, locals.len())
                        } else {
                            (1, self.gsubrs.len())
                        };
                        let Some(k) = whole(v).and_then(|k| k.checked_add(bias(len) as i32)) else {
                            return done(steps, st, true);
                        };
                        if depth >= CFF_NESTING_MOST || k < 0 || k as usize >= len {
                            return done(steps, st, true);
                        }
                        let ran =
                            self.call(kind, k as usize, locals, set, depth + 1, st, bias, seac);
                        steps = steps.saturating_add(ran.steps);
                        st = ran.state;
                        if ran.ended || steps > CHARSTRING_STEPS_MOST || self.unknowable {
                            return done(steps.max(ran.steps), st, true);
                        }
                        i += 1;
                    }
                    11 => return done(steps, st, cff2),
                    14 if cff2 => return done(steps, st, true),
                    14 => {
                        if n == 4 || (!st.width && n == 5) {
                            // An accented letter drawn from two others,
                            // each run one deeper with all the outliner
                            // carries — what the base leaves on the stack,
                            // the stems it declares — and from here on an
                            // `endchar` ends only the charstring it is in.
                            let accent = st.stack.pop().map(num);
                            let base = st.stack.pop().map(num);
                            st.stack.pop();
                            st.stack.pop();
                            if !st.width && !st.stack.is_empty() {
                                st.stack.pop();
                                st.width = true;
                            }
                            let (Some(base), Some(accent)) = (base, accent) else {
                                return done(steps, st, true);
                            };
                            if base.is_nan() || accent.is_nan() {
                                self.unknowable = true;
                                return done(steps, st, true);
                            }
                            let (Some(base), Some(accent)) = (seac(base), seac(accent)) else {
                                return done(steps, st, true);
                            };
                            st.seac = true;
                            if depth >= CFF_NESTING_MOST {
                                return done(steps, st, true);
                            }
                            for g in [base, accent] {
                                let ran = self.call(2, g, locals, set, depth + 1, st, bias, seac);
                                steps = steps.saturating_add(ran.steps);
                                st = ran.state;
                                if ran.ended || steps > CHARSTRING_STEPS_MOST || self.unknowable {
                                    return done(steps.max(ran.steps), st, true);
                                }
                            }
                        } else if n == 1 && !st.width {
                            st.stack.pop();
                            st.width = true;
                        }
                        // More after it is refused; at its end, with an
                        // accented letter begun, it ends only this.
                        let ended = i + 1 != b || !st.seac;
                        return done(steps, st, ended);
                    }
                    15 if cff2 => {
                        if n != 1 {
                            return done(steps, st, true);
                        }
                        let v = num(st.stack[0]);
                        if v.is_nan() {
                            self.unknowable = true;
                            return done(steps, st, true);
                        }
                        let Some(k) = whole(v)
                            .and_then(|v| usize::try_from(v).ok())
                            .and_then(|v| self.regions.get(v).copied().flatten())
                        else {
                            return done(steps, st, true);
                        };
                        st.regions = k;
                        st.stack.clear();
                        i += 1;
                    }
                    16 if cff2 => {
                        // n values from n × (regions + 1): the deltas are
                        // added in, to values only the face's variations
                        // say, and the n are left for what follows.
                        let Some(v) = st.stack.pop().map(num) else {
                            self.blends_nothing = true;
                            return done(steps, st, true);
                        };
                        if v.is_nan() {
                            self.unknowable = true;
                            return done(steps, st, true);
                        }
                        let Some(count) = whole(v).and_then(|v| u16::try_from(v).ok()) else {
                            return done(steps, st, true);
                        };
                        let len = count as usize * (st.regions as usize + 1);
                        if st.stack.len() < len {
                            return done(steps, st, true);
                        }
                        let keep = st.stack.len() - len + count as usize;
                        st.stack.truncate(keep);
                        if st.regions > 0 {
                            for v in &mut st.stack[keep - count as usize..] {
                                *v = f64::NAN.to_bits();
                            }
                        }
                        i += 1;
                    }
                    0 | 2 | 9 | 13 | 17 if cff2 => return done(steps, st, true),
                    21 | 22 | 4 => {
                        let extra = if op == 21 { 3 } else { 2 };
                        if !cff2 && n == extra {
                            st.width = true;
                        }
                        st.stack.clear();
                        i += 1;
                    }
                    12 => {
                        st.stack.clear();
                        i += 2;
                    }
                    _ => {
                        st.stack.clear();
                        i += 1;
                    }
                }
            }
            done(steps, st, false)
        }
    }
    let mut walk = Walk {
        t,
        cff2,
        gsubrs: &gsubrs,
        charstrings: &charstrings,
        regions: &regions,
        memo: std::collections::HashMap::new(),
        spent: 0,
        unknowable: false,
        blends_nothing: false,
    };
    // A CFF2 glyph is begun with the first variation data's regions; a
    // face without them draws none of its glyphs at all.
    let first_regions = if cff2 {
        regions.first().copied().flatten()?
    } else {
        0
    };
    let none: Vec<(usize, usize)> = Vec::new();
    for g in 0..charstrings.len() {
        let set = set_of_glyph
            .as_ref()
            .map_or(0, |f| f.get(g).copied().unwrap_or(usize::MAX));
        let locals = sets.get(set).unwrap_or(&none);
        let start = State {
            stems: 0,
            stack: Vec::new(),
            seac: false,
            width: false,
            regions: first_regions,
        };
        let ran = walk.call(2, g, locals, set as u32, 0, start, &bias, &seac_glyph);
        if walk.blends_nothing {
            return Some("a glyph in this face blends values it does not give".to_string());
        }
        if walk.unknowable {
            return Some(
                "a glyph in this face calls a subroutine by a number its variations make"
                    .to_string(),
            );
        }
        if ran.steps > CHARSTRING_STEPS_MOST || walk.spent > CFF_CHECK_STEPS_MOST {
            return Some(
                "a glyph in this face runs its subroutines past what is drawn".to_string(),
            );
        }
    }
    None
}

/// The Standard Encoding of a CFF face: what an accented letter's codes
/// (`seac`) name, as Adobe's Technical Note #5176 (Appendix B) gives it —
/// the table ttf-parser's outliner reads them through.
#[rustfmt::skip]
const STANDARD_ENCODING: [u8; 256] = [
      0,   0,   0,   0,   0,   0,   0,   0,   0,   0,   0,   0,   0,   0,   0,   0,
      0,   0,   0,   0,   0,   0,   0,   0,   0,   0,   0,   0,   0,   0,   0,   0,
      1,   2,   3,   4,   5,   6,   7,   8,   9,  10,  11,  12,  13,  14,  15,  16,
     17,  18,  19,  20,  21,  22,  23,  24,  25,  26,  27,  28,  29,  30,  31,  32,
     33,  34,  35,  36,  37,  38,  39,  40,  41,  42,  43,  44,  45,  46,  47,  48,
     49,  50,  51,  52,  53,  54,  55,  56,  57,  58,  59,  60,  61,  62,  63,  64,
     65,  66,  67,  68,  69,  70,  71,  72,  73,  74,  75,  76,  77,  78,  79,  80,
     81,  82,  83,  84,  85,  86,  87,  88,  89,  90,  91,  92,  93,  94,  95,   0,
      0,   0,   0,   0,   0,   0,   0,   0,   0,   0,   0,   0,   0,   0,   0,   0,
      0,   0,   0,   0,   0,   0,   0,   0,   0,   0,   0,   0,   0,   0,   0,   0,
      0,  96,  97,  98,  99, 100, 101, 102, 103, 104, 105, 106, 107, 108, 109, 110,
      0, 111, 112, 113, 114,   0, 115, 116, 117, 118, 119, 120, 121, 122,   0, 123,
      0, 124, 125, 126, 127, 128, 129, 130, 131,   0, 132, 133,   0, 134, 135, 136,
    137,   0,   0,   0,   0,   0,   0,   0,   0,   0,   0,   0,   0,   0,   0,   0,
      0, 138,   0, 139,   0,   0,   0,   0, 140, 141, 142, 143,   0,   0,   0,   0,
      0, 144,   0,   0,   0, 145,   0,   0, 146, 147, 148, 149,   0,   0,   0,   0,
];

/// Counted up each time a face is registered or replaced, for what keeps
/// text drawn to know its drawing may now be in another face: kept by
/// the face's name alone, a block drawn in the fallback before its face
/// was added stayed in the fallback at every zoom it had been drawn at.
static FACES_CHANGED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// How many times the faces have changed (`FACES_CHANGED`).
pub fn faces_changed() -> u64 {
    FACES_CHANGED.load(std::sync::atomic::Ordering::Relaxed)
}

/// Whether a face answers to `name` — the bundled one always does.
pub fn has_font(name: &str) -> bool {
    name.is_empty()
        || name == DEFAULT_FONT
        || registry()
            .read()
            .map(|r| r.contains_key(name))
            .unwrap_or(false)
}

/// The file a registered face was read from, so a document can carry it.
/// The bundled face is not offered: every build has it, so there is
/// nothing to carry.
pub fn font_bytes(name: &str) -> Option<&'static [u8]> {
    if name.is_empty() || name == DEFAULT_FONT {
        return None;
    }
    registry().read().ok()?.get(name).map(|f| f.bytes)
}

/// Whether `bytes` are the bundled face's own file: loaded again, it is
/// the face already here, not another one by its name.
pub fn is_bundled_face(bytes: &[u8]) -> bool {
    bytes == FONT_BYTES
}

/// Every face that can be named: the bundled one first, then the rest in
/// the order they sort.
pub fn font_names() -> Vec<String> {
    let mut names: Vec<String> = registry()
        .read()
        .map(|r| r.keys().cloned().collect())
        .unwrap_or_default();
    names.sort();
    names.insert(0, DEFAULT_FONT.to_string());
    names
}

/// The lean of a synthesized italic: horizontal run per unit of rise,
/// about 11°, which is where most oblique faces sit.
const SLANT: f32 = 0.2;

/// The face a block is set in — the one it names, or the bundled one when
/// it names nothing or something this process has not been given. An
/// italic block gets that face's oblique twin when one is registered;
/// otherwise the upright face, which the rasterizer leans itself.
fn fonts_for(spec: &TextSpec) -> &'static Fonts {
    setting(spec).fonts
}

/// How a block is actually set: the face it is drawn from, the name that
/// face is registered under when it is not the block's own, and what the
/// rasterizer has to supply itself because no registered face does.
///
/// A face family is looked up by the suffixes type has always used —
/// "… Bold", "… Italic", "… Bold Italic", or "…-Bold" and
/// "…-BoldItalic" as font files are named — and whatever the family does
/// not answer for is synthesized: a lean for an italic with no oblique
/// cut, a thickening for a bold with no bold cut. Asking for bold italic
/// when only the italic is registered gets the italic face thickened,
/// which is nearer the request than either giving up or falling back to
/// the upright.
#[derive(Clone)]
struct Setting {
    fonts: &'static Fonts,
    /// The registered name of the twin used, if a twin was used.
    twin: Option<std::sync::Arc<str>>,
    /// The rasterizer leans the outlines itself.
    lean: bool,
    /// The rasterizer thickens them itself.
    thicken: bool,
    /// What a letter the twin has none for is made from: the block's own
    /// face, with what the rasterizer then supplies (lean, thicken).
    made: Option<(&'static Fonts, bool, bool)>,
}

/// [`Setting`] of a block, found once for each face and cut asked for until a
/// face is added: it is asked of every stretch of every line, and looked for
/// afresh among ten names a cut it held a page of bold italic captions for a
/// second and a half at each move of the pointer.
fn setting(spec: &TextSpec) -> Setting {
    /// By face: upright, bold, italic and both.
    type Found = std::collections::HashMap<String, [Option<Setting>; 4]>;
    thread_local! {
        static KEPT: std::cell::RefCell<(u64, Found)> = std::cell::RefCell::default();
    }
    // (Read before looking: a face is put in before it is counted, so what is
    // found of an older count is looked for again.)
    let changed = faces_changed();
    let cut = usize::from(spec.bold) + 2 * usize::from(spec.italic);
    let known = KEPT.with(|k| {
        let (at, found) = &*k.borrow();
        (*at == changed)
            .then(|| found.get(spec.font.as_str())?[cut].clone())
            .flatten()
    });
    if let Some(set) = known {
        return set;
    }
    let set = setting_looked_for(spec);
    KEPT.with(|k| {
        let (at, found) = &mut *k.borrow_mut();
        if *at != changed || found.len() >= 256 {
            *at = changed;
            found.clear();
        }
        found.entry(spec.font.clone()).or_default()[cut] = Some(set.clone());
    });
    set
}

fn setting_looked_for(spec: &TextSpec) -> Setting {
    let own = |lean: bool, thicken: bool| Setting {
        fonts: upright_for(spec),
        twin: None,
        lean,
        thicken,
        made: None,
    };
    if !spec.bold && !spec.italic {
        return own(false, false);
    }
    let base = if spec.font.is_empty() {
        DEFAULT_FONT
    } else {
        spec.font.as_str()
    };
    // A block set directly in a bold face is not made bold a second time,
    // and its italic is the family's bold italic. (Where that face is here:
    // drawn in the bundled one, it is neither.)
    let (_, has_bold, has_italic) = match registry().read() {
        Ok(r) if r.contains_key(base) => cut_of(base),
        _ => (base, false, false),
    };
    let (lean, thicken) = (spec.italic && !has_italic, spec.bold && !has_bold);
    if !lean && !thicken {
        return own(false, false);
    }
    let both = (spec.bold || has_bold) && (spec.italic || has_italic);
    let candidates = cuts_asked(both, thicken, has_bold || has_italic);
    let made = (upright_for(spec), lean, thicken);
    for (cuts, thicken, lean) in candidates {
        if let Some((name, fonts)) = twin_of(base, cuts) {
            return Setting {
                fonts,
                twin: Some(name.into()),
                lean: *lean,
                thicken: *thicken,
                made: Some(made),
            };
        }
    }
    own(lean, thicken)
}

/// The cuts a face's bold or italic is looked for among, most specific
/// first: a family that has the cut asked for supplies both, one that has
/// only half of it supplies that half. With each, whether what it lacks is
/// then thickened, and leaned. `cut` where the face is a cut itself.
fn cuts_asked(
    both: bool,
    bolder: bool,
    cut: bool,
) -> &'static [(&'static [&'static str], bool, bool)] {
    match (both, bolder) {
        (true, _) if cut => &[(&["Bold Italic", "Bold Oblique"], false, false)],
        (true, _) => &[
            (&["Bold Italic", "Bold Oblique"], false, false),
            (&["Italic", "Oblique"], true, false),
            (&["Bold"], false, true),
        ],
        (false, true) => &[(&["Bold"], false, false)],
        (false, false) => &[(&["Italic", "Oblique"], false, false)],
    }
}

/// A face's family, and whether its name says it is that family's bold and
/// its italic: "Acme Bold Italic", and "Acme-BoldItalic" as the files a
/// family is handed out in are named. "Acme-Regular" is "Acme", neither.
pub fn cut_of(name: &str) -> (&str, bool, bool) {
    const CUTS: [(&str, bool, bool); 8] = [
        ("Bold Italic", true, true),
        ("BoldItalic", true, true),
        ("Bold Oblique", true, true),
        ("BoldOblique", true, true),
        ("Italic", false, true),
        ("Oblique", false, true),
        ("Bold", true, false),
        ("Regular", false, false),
    ];
    for (cut, bold, italic) in CUTS {
        let Some(stem) = name.strip_suffix(cut) else {
            continue;
        };
        if let Some(stem) = stem.strip_suffix([' ', '-', '_']) {
            if !stem.is_empty() {
                return (stem, bold, italic);
            }
        }
    }
    (name, false, false)
}

/// The names a family's `cut` may go by, for a face of it called `base`.
fn cut_names(base: &str, cut: &str) -> Vec<String> {
    let run = cut.replace(' ', "");
    let mut names = Vec::new();
    for stem in [base, cut_of(base).0] {
        for name in [
            format!("{stem} {cut}"),
            format!("{stem}-{run}"),
            format!("{stem} {run}"),
            format!("{stem}_{run}"),
            // "Acme-SemiBold" and "Acme-SemiBoldItalic".
            format!("{stem}{run}"),
        ] {
            if name != base && !names.contains(&name) {
                names.push(name);
            }
        }
    }
    names
}

/// The registered twin of `base` carrying one of `cuts`, by its name.
fn twin_of(base: &str, cuts: &[&str]) -> Option<(String, &'static Fonts)> {
    let registry = registry().read().ok()?;
    cuts.iter()
        .flat_map(|cut| cut_names(base, cut))
        .find_map(|name| registry.get(&name).copied().map(|fonts| (name, fonts)))
}

fn upright_for(spec: &TextSpec) -> &'static Fonts {
    if spec.font.is_empty() || spec.font == DEFAULT_FONT {
        return bundled();
    }
    registry()
        .read()
        .ok()
        .and_then(|r| r.get(&spec.font).copied())
        .unwrap_or_else(bundled)
}

/// The names a block's bold and italic faces go by where a file carries
/// them, whether or not they are loaded: what a reader is told is missing
/// when one of them cannot be read. (`faces_used` knows a twin only once
/// it is loaded.)
pub fn twins_wanted(spec: &TextSpec) -> Vec<String> {
    let mut names = Vec::new();
    for run in std::iter::once(None).chain(spec.runs.iter().map(Some)) {
        let styling = spec.styling_under(run);
        let base = if styling.font.is_empty() {
            DEFAULT_FONT
        } else {
            styling.font.as_str()
        };
        let cuts: &[&str] = match (styling.bold, styling.italic) {
            (true, true) => &["Bold Italic", "Bold Oblique", "Italic", "Oblique", "Bold"],
            (true, false) => &["Bold"],
            (false, true) => &["Italic", "Oblique"],
            (false, false) => &[],
        };
        for name in cuts.iter().flat_map(|cut| cut_names(base, cut)) {
            if !names.contains(&name) {
                names.push(name);
            }
        }
    }
    names
}

/// The families whose bold or italic, as a block sets them, would be
/// drawn here in another cut than among the `carried` faces alone: a cut
/// this process holds and the block's file does not, or has as another face.
/// `carried` gives the file's own, by name.
pub fn cut_elsewhere<'a>(
    spec: &TextSpec,
    carried: &dyn Fn(&str) -> Option<&'a [u8]>,
) -> Vec<String> {
    let mut families = Vec::new();
    for run in std::iter::once(None).chain(spec.runs.iter().map(Some)) {
        let styling = spec.styling_under(run);
        let base = styling.font.as_str();
        if base.is_empty() || base == DEFAULT_FONT || families.iter().any(|f| f == base) {
            continue;
        }
        // As `setting` asks: an italic face set bold is after the bold
        // italic, and asked for a "Bold" here, the very fonts a file was made
        // with counted as fewer cuts than it had.
        let (_, has_bold, has_italic) = cut_of(base);
        let (lean, thicken) = (styling.italic && !has_italic, styling.bold && !has_bold);
        if !lean && !thicken {
            continue;
        }
        let both = (styling.bold || has_bold) && (styling.italic || has_italic);
        let cuts: Vec<&str> = cuts_asked(both, thicken, has_bold || has_italic)
            .iter()
            .flat_map(|(cuts, ..)| cuts.iter().copied())
            .collect();
        // The first cut there is, asked for in the order `setting` asks. By
        // its name and not only which it is: a file's "Acme-Bold" was drawn
        // in the "Acme Bold" of another, which is asked for before it.
        let first = |held: &dyn Fn(&str) -> bool| {
            cuts.iter()
                .enumerate()
                .flat_map(|(i, cut)| cut_names(base, cut).into_iter().map(move |n| (i, n)))
                .find(|(_, name)| held(name))
        };
        let own = first(&|name| carried(name).is_some());
        let here = first(&|name| carried(name).is_some() || has_font(name));
        let same = match (&own, &here) {
            (Some((i, own)), Some((j, here))) => {
                own == here || i == j && carried(here).is_none() && font_bytes(here) == carried(own)
            }
            (None, None) => true,
            _ => false,
        };
        if !same {
            families.push(base.to_string());
        }
    }
    families
}

/// The registered names a block draws with: the face it names, and the
/// oblique twin an italic block is set in when one is registered — what
/// a file has to carry for the block to read the same elsewhere.
pub fn faces_used(spec: &TextSpec) -> Vec<String> {
    let mut names = Vec::new();
    // The block's own face and twin, then each style run's — a run can
    // name a face of its own, and it has to travel with the file too.
    for run in std::iter::once(None).chain(spec.runs.iter().map(Some)) {
        let styling = spec.styling_under(run);
        let mut add = |name: String| {
            if !name.is_empty() && !names.contains(&name) {
                names.push(name);
            }
        };
        add(styling.font.clone());
        if let Some(twin) = setting(&styling).twin {
            add(twin.to_string());
        }
    }
    names
}

/// Whether the block leans by the rasterizer's hand rather than the font's.
fn synthesized_lean(spec: &TextSpec) -> bool {
    setting(spec).lean
}

/// How far a bold the face cannot supply is smeared, as a fraction of
/// the block's height: the same outline laid down again a little to the
/// right, and again, until the stems have thickened by this much.
///
/// Calibrated against a real cut rather than guessed. "Hamburgefonstiv"
/// at 40 measures 296.6 in DejaVu Sans and 335.7 in DejaVu Sans Bold, a
/// line 13% longer; this is the smear that sets a synthesized bold to
/// the same length, and it puts on about 60% more ink where the real cut
/// puts on 75%. Heavier than this and the smear starts filling in the
/// counters of small type, which is the failure mode a faux bold has.
const WEIGHT: f32 = 0.065;

/// Where to lay an outline down to thicken it by `width` pixels: at its
/// own place, then again in steps small enough that the copies overlap
/// rather than printing a comb, and last exactly `width` along so the
/// thickening is the amount asked for and not a step's worth less.
fn smear_passes(width: f32) -> Vec<f32> {
    if !(width > 0.0 && width.is_finite()) {
        return vec![0.0];
    }
    // A third of a pixel: the outlines still overlap once antialiased.
    // At most sixty-four, though: past a letter about 325 pixels tall a
    // third of a pixel is a hair against stems tens of pixels wide, and
    // the copies overlap at any step under a thousandth of the letter —
    // where counted in thirds, a bold headline zoomed in was hundreds of
    // passes over every glyph, and one a billion pixels tall, which a
    // file can say, asked for more passes than there is memory to count.
    let n = (width / 0.33).ceil().clamp(1.0, 64.0);
    (0..=n as usize).map(|i| width * i as f32 / n).collect()
}

fn smear(spec: &TextSpec, scale: f32) -> f32 {
    if setting(spec).thicken {
        WEIGHT * spec.size.max(0.1) * scale
    } else {
        0.0
    }
}

/// How far a synthesized lean pushes ink past the block's edges: the
/// descenders lean left of the first glyph's origin, the ascenders right
/// of the last one's. Nothing, when the lean is the font's own.
fn lean_room(spec: &TextSpec, font: &impl ScaleFont<&'static FontRef<'static>>) -> (f32, f32) {
    // A run set italic in an upright block leans as much as an italic
    // block does: asked of the block alone, the room was none, and the
    // top of a leaning "d" at the line's end was cut off flat.
    let leans = synthesized_lean(spec)
        || spec.runs.iter().any(|run| {
            run.italic == Some(true) && synthesized_lean(&spec.styling_under(Some(run)))
        });
    if leans {
        (SLANT * -font.descent(), SLANT * font.ascent())
    } else {
        (0.0, 0.0)
    }
}

/// A glyph's outline leaned by `slant` around its baseline, then scaled
/// and placed like any other: a synthesized italic. Font units have y up,
/// so the top of a glyph leans furthest right and a descender leans left.
fn leaned(
    font: &FontRef<'static>,
    glyph: ab_glyph::Glyph,
    slant: f32,
    factor: ab_glyph::PxScaleFactor,
) -> Option<ab_glyph::OutlinedGlyph> {
    use ab_glyph::{point, OutlineCurve, Point};
    let lean = |p: Point| point(p.x + slant * p.y, p.y);
    let mut outline = kept_outline(font, glyph.id)?;
    for curve in &mut outline.curves {
        match curve {
            OutlineCurve::Line(a, b) => {
                *a = lean(*a);
                *b = lean(*b);
            }
            OutlineCurve::Quad(a, b, c) => {
                *a = lean(*a);
                *b = lean(*b);
                *c = lean(*c);
            }
            OutlineCurve::Cubic(a, b, c, d) => {
                *a = lean(*a);
                *b = lean(*b);
                *c = lean(*c);
                *d = lean(*d);
            }
        }
    }
    // The lowest point of the box leans furthest left and the highest
    // furthest right — whichever of the box's corners holds each, since
    // ab_glyph keeps the top edge in `min` and the bottom in `max`.
    let b = outline.bounds;
    let (low, high) = (b.min.y.min(b.max.y), b.min.y.max(b.max.y));
    outline.bounds = ab_glyph::Rect {
        min: point(b.min.x + slant * low, b.min.y),
        max: point(b.max.x + slant * high, b.max.y),
    };
    Some(ab_glyph::OutlinedGlyph::new(glyph, outline, factor))
}

/// One positioned glyph of a shaped line: which glyph, where its origin
/// sits along the baseline, and how far the pen moves past it — all in
/// raster pixels at the scale the line was shaped for.
#[derive(Clone)]
struct Shaped {
    id: ab_glyph::GlyphId,
    x: f32,
    y: f32,
    /// How far the pen moves past this glyph, tracking aside.
    advance: f32,
    /// Byte offset into the line of the text this glyph came from.
    cluster: usize,
    /// Which of the block's style runs set this glyph, if any.
    run: Option<usize>,
    /// A list item's marker rather than its text: drawn as any glyph is,
    /// but standing for no byte of the block, and under no band.
    marker: bool,
    /// Its cut has no such letter: it is one of the block's own face, leaned
    /// or thickened (`Setting::made`).
    made: bool,
}

/// Shape one line: the font decides which glyphs the text becomes and where
/// each goes, which is what turns "fi" into a ligature, tightens "AV", and
/// puts an accent over its base. Tracking is added after each glyph, the
/// way a typesetter letter-spaces: between the glyphs, never inside a
/// ligature's own shape.
fn shape_line(line: &str, at: usize, spec: &TextSpec, scale: f32) -> (Vec<Shaped>, f32) {
    if line.contains('\t') {
        if let Some((stops, whole)) = tab_stops(line, at, spec, scale) {
            // As wide as the table, so that one set to the middle or the right
            // goes there as one: each row by itself, its columns were ragged.
            let (glyphs, width) = shape_cells(line, at, spec, scale, &stops);
            return (glyphs, width.max(whole));
        }
    }
    shape_line_in(line, at, spec, scale, None)
}

/// A line of a block with tabs in it, each stretch between them set where its
/// column starts (`tab_stops`): a list of prices typed as it is in Word, or
/// pasted from a table, lines up.
fn shape_cells(
    line: &str,
    at: usize,
    spec: &TextSpec,
    scale: f32,
    stops: &[f32],
) -> (Vec<Shaped>, f32) {
    let mut glyphs = Vec::new();
    let mut width = 0f32;
    let mut from = 0usize;
    let cells = line.split('\t').count();
    for (k, cell) in line.split('\t').enumerate() {
        let start = stops.get(k).copied().unwrap_or(width).max(width);
        let (mut set, w) = shape_line_in(cell, at + from, spec, scale, None);
        for g in &mut set {
            g.x += start;
            g.cluster += from;
        }
        glyphs.append(&mut set);
        width = start + w;
        from += cell.len();
        if k + 1 < cells {
            // The tab itself, as wide as it is to the next column.
            let (mut tab, _) = shape_line_in("\t", at + from, spec, scale, None);
            let next = stops.get(k + 1).copied().unwrap_or(width).max(width);
            for g in &mut tab {
                g.x += width;
                g.cluster += from;
                g.advance = next - width;
            }
            glyphs.append(&mut tab);
            from += 1;
        }
    }
    (glyphs, width)
}

/// Where the columns of a line with tabs in it start: each as far along as the
/// widest of it needs, in this line and in those over and under it that have
/// tabs too; and how wide they come to. None where a tab is a space as it was:
/// in a block set to a width there is no room for the columns in, whose lines
/// are broken at its spaces, along a path, spread to both edges, and in a line
/// read right to left.
fn tab_stops(
    line: &str,
    at: usize,
    spec: &TextSpec,
    scale: f32,
) -> Option<(std::rc::Rc<Vec<f32>>, f32)> {
    let ends = |b: Option<&u8>| b.is_none_or(|b| *b == b'\n');
    let bytes = spec.text.as_bytes();
    // (Of a block set to a width, a whole paragraph: part of one is a line it
    // was broken into.)
    // (Of a row broken into lines, the one that begins it may still reach its
    // column.)
    let broken = spec.width > 0.0
        && !(ends(at.checked_sub(1).and_then(|i| bytes.get(i)))
            && ends(bytes.get(at + line.len())));
    if spec.along.is_some()
        || spec.align_at(at) == chitrakar_doc::TextAlign::Justify
        || spec.text.get(at..at + line.len()) != Some(line)
        || line.chars().any(reads_leftward)
    {
        return None;
    }
    // Where it starts and ends, where its columns start and how wide it is,
    // and the rows too long for it.
    type Tables = Vec<(usize, usize, std::rc::Rc<Vec<f32>>, f32, Vec<usize>)>;
    thread_local! {
        static KEPT: std::cell::RefCell<Option<(String, Tables)>> =
            const { std::cell::RefCell::new(None) };
    }
    // All that says how wide a word of it is: the faces it is drawn in among
    // it, since one missing may be added under the name.
    let faces: Vec<usize> = std::iter::once(None)
        .chain(spec.runs.iter().map(Some))
        .map(|run| std::ptr::from_ref(fonts_for(&spec.styling_under(run))) as usize)
        .collect();
    let key = format!(
        "{}|{faces:?}|{}|{}{}|{}|{scale}|{:?}|{}|{:?}",
        spec.text,
        spec.size,
        spec.bold,
        spec.italic,
        spec.letter_spacing,
        spec.runs,
        spec.width,
        spec.list
    );
    // (A list's items are set in by their bullets as well.)
    let listed =
        spec.list != chitrakar_doc::TextList::None || spec.runs.iter().any(|r| r.list.is_some());
    let room = if spec.width > 0.0 {
        spec.width * scale - if listed { 2.5 * spec.size * scale } else { 0.0 }
    } else {
        f32::MAX
    };
    KEPT.with(|kept| {
        let mut kept = kept.borrow_mut();
        if kept.as_ref().is_none_or(|(k, _)| *k != key) {
            let gap = spec.size.max(0.1) * scale;
            let mut tables: Tables = Vec::new();
            // (Where it starts, and each row of it: where that starts and its
            // cells' widths.)
            type Open = Option<(usize, Vec<(usize, Vec<f32>)>)>;
            let mut open: Open = None;
            let mut from = 0usize;
            let mut close = |open: &mut Open, end: usize| {
                let Some((start, mut rows)) = open.take() else {
                    return;
                };
                // A block set to a width may be too narrow for a row or two:
                // the longest is left out, and broken into lines, until the
                // rest has room. (One long dish took every price out of its
                // column.)
                let mut long = Vec::new();
                while !rows.is_empty() {
                    let columns = rows.iter().map(|(_, c)| c.len()).max().unwrap_or(0);
                    let mut stops = vec![0f32];
                    for k in 1..columns {
                        // (The last of a row holds nothing after it apart.)
                        let widest = rows
                            .iter()
                            .filter(|(_, c)| c.len() > k)
                            .map(|(_, c)| c[k - 1])
                            .fold(0f32, f32::max);
                        stops.push(stops[k - 1] + widest + gap);
                    }
                    let reach = |c: &[f32]| stops[c.len() - 1] + c.last().copied().unwrap_or(0.0);
                    let whole = rows.iter().map(|(_, c)| reach(c)).fold(0f32, f32::max);
                    if whole <= room {
                        tables.push((start, end, std::rc::Rc::new(stops), whole, long));
                        return;
                    }
                    // The one that holds the columns apart the most: the
                    // widest in all its cells.
                    let all = |c: &[f32]| c.iter().sum::<f32>();
                    let most = (0..rows.len())
                        .max_by(|a, b| all(&rows[*a].1).total_cmp(&all(&rows[*b].1)))
                        .unwrap_or(0);
                    long.push(rows.remove(most).0);
                }
            };
            for row in spec.text.split('\n') {
                if row.contains('\t') {
                    let (_, rows) = open.get_or_insert_with(|| (from, Vec::new()));
                    let mut cell_at = from;
                    let mut cells = Vec::new();
                    for cell in row.split('\t') {
                        cells.push(shape_line_in(cell, cell_at, spec, scale, None).1);
                        cell_at += cell.len() + 1;
                    }
                    // (One with a word read right to left is set as a line of
                    // its own: one Arabic name in a menu took every price of
                    // it out of its column.)
                    if !row.chars().any(reads_leftward) {
                        rows.push((from, cells));
                    }
                } else {
                    close(&mut open, from);
                }
                from += row.len() + 1;
            }
            close(&mut open, from);
            *kept = Some((key, tables));
        }
        let (_, tables) = kept.as_ref()?;
        let (_, _, stops, whole, long) = tables
            .iter()
            .find(|(start, end, ..)| (*start..*end).contains(&at))?;
        if !broken && !long.contains(&at) {
            return Some((stops.clone(), *whole));
        }
        // What a long row is broken into: the line with its first tab goes on
        // from the column where it has room to.
        let row = spec.text[..at].rfind('\n').map_or(0, |i| i + 1);
        if !broken || !long.contains(&row) || spec.text[row..at].contains('\t') {
            return None;
        }
        let mut cell_at = at;
        for (k, cell) in line.split('\t').enumerate() {
            let w = shape_line_in(cell, cell_at, spec, scale, None).1;
            let (from, to) = (stops.get(k)?, stops.get(k + 1).copied().unwrap_or(room));
            let last = line[cell_at - at + cell.len()..].is_empty();
            if from + w > if last { room } else { to } {
                return None;
            }
            cell_at += cell.len() + 1;
        }
        Some((stops.clone(), *whole))
    })
}

/// What a paragraph says about the lines and words in it that the
/// wrapping asks about again and again: whether it holds a letter read
/// leftward, and which way it reads. Worked out for every word measured
/// instead, a page of text wrapped took seconds a keystroke — each word
/// read its whole paragraph twice over.
#[derive(Clone, Copy)]
struct ParagraphWay {
    leftward: bool,
    /// The paragraph's first strong letter reads right to left.
    rtl: bool,
}

impl ParagraphWay {
    fn of(paragraph: &str) -> ParagraphWay {
        let leftward = paragraph.chars().any(reads_leftward);
        ParagraphWay {
            leftward,
            rtl: leftward
                && unicode_bidi::get_base_direction(paragraph) == unicode_bidi::Direction::Rtl,
        }
    }
}

/// The same of the paragraph a line stands in, kept for the next line of it: a
/// block of forty thousand words read its one paragraph anew for each of its
/// thirteen thousand lines.
fn way_of(spec: &TextSpec, at: usize, line: &str) -> ParagraphWay {
    thread_local! {
        static LAST: std::cell::RefCell<Option<(String, ParagraphWay)>> =
            const { std::cell::RefCell::new(None) };
    }
    // (While the block is laid out it is the same one, and not read again even
    // to see that it is.)
    let own = spec.text.get(at..at + line.len()) == Some(line);
    let of_block = |h: &Option<Held>| h.as_ref().is_some_and(|h| h.0 == which_block(spec));
    let known = HELD.with_borrow(|h| match h {
        Some(Held(_, _, Some((of, way)))) if own && of_block(h) && of.contains(&at) => Some(*way),
        _ => None,
    });
    if let Some(way) = known {
        return way;
    }
    let paragraph = paragraph_of(spec, at, line);
    let way = if paragraph.len() < 1000 {
        ParagraphWay::of(paragraph)
    } else {
        LAST.with_borrow_mut(|last| match last {
            Some((text, way)) if text == paragraph => *way,
            _ => {
                let way = ParagraphWay::of(paragraph);
                *last = Some((paragraph.to_owned(), way));
                way
            }
        })
    };
    if own {
        HELD.with_borrow_mut(|h| {
            if of_block(h) {
                let from = paragraph.as_ptr() as usize - spec.text.as_ptr() as usize;
                if let Some(h) = h {
                    h.2 = Some((from..=from + paragraph.len(), way));
                }
            }
        });
    }
    way
}

fn shape_line_in(
    line: &str,
    at: usize,
    spec: &TextSpec,
    scale: f32,
    way: Option<ParagraphWay>,
) -> (Vec<Shaped>, f32) {
    let mut glyphs = Vec::new();
    let mut pen = 0f32;
    // A block with no runs is one piece: the common case pays nothing
    // for the machinery and shapes exactly as it always did.
    //
    // Pieces side by side that are set alike — the same face, size,
    // tracking, weight, rise and way — and differ only in what does not
    // move a letter (a colour, a line under them) are shaped as one, so
    // the face still kerns and joins across where they meet: shaped
    // apart, every other letter of "AVATAR" coloured lost each pair's
    // kerning, the line grew by a twentieth and a paragraph rewrapped.
    let pieces = in_reading_order_in(line, at, spec, way);
    let mut k = 0;
    while k < pieces.len() {
        let (from, to, run, rtl) = pieces[k];
        let styling = spec.styling_under(run.map(|i| &spec.runs[i]));
        let alike = |other: Option<usize>| {
            let theirs = spec.styling_under(other.map(|i| &spec.runs[i]));
            std::ptr::eq(fonts_for(&theirs), fonts_for(&styling))
                && theirs.size == styling.size
                && theirs.letter_spacing == styling.letter_spacing
                && smear(&theirs, scale) == smear(&styling, scale)
                && raised(spec, other, &theirs, scale) == raised(spec, run, &styling, scale)
        };
        // Read rightward, the next piece starts where this one ends; read
        // leftward, the next is the one before it in the line.
        let (mut lo, mut hi, mut end) = (from, to, k + 1);
        while let Some(&(f, t, r, w)) = pieces.get(end) {
            let meets = if rtl { t == lo } else { f == hi };
            if w != rtl || !meets || !alike(r) {
                break;
            }
            (lo, hi) = (lo.min(f), hi.max(t));
            end += 1;
        }
        let first = glyphs.len();
        // Where one piece meets the next, inside what is shaped as one.
        let breaks: Vec<usize> = pieces[k..end]
            .iter()
            .map(|&(f, _, _, _)| f - lo)
            .filter(|&b| b > 0)
            .collect();
        shape_piece(
            &line[lo..hi],
            (&line[..lo], &line[hi..]),
            lo,
            &styling,
            scale,
            run,
            rtl,
            &breaks,
            &mut pen,
            &mut glyphs,
        );
        if end > k + 1 {
            // Each glyph belongs to the piece its text is in. Where the
            // shaper made one cluster of characters either side of a
            // change of look — Thai's SARA AM split round a tone mark,
            // its halves reordered — the cluster is its letter's, as a
            // mark on it is when nothing is coloured apart: taken as its
            // first character's, a red tone mark turned the SARA AM red,
            // and a red SARA AM was drawn uncoloured.
            let piece_at = |c: usize| {
                pieces[k..end]
                    .iter()
                    .find(|(f, t, _, _)| (*f..*t).contains(&c))
                    .map(|&(_, _, r, _)| r)
            };
            let starts: Vec<usize> = glyphs[first..].iter().map(|g| g.cluster).collect();
            for g in &mut glyphs[first..] {
                let c = g.cluster;
                let next = starts
                    .iter()
                    .copied()
                    .filter(|&o| o > c)
                    .min()
                    .unwrap_or(hi);
                // Only a cluster that takes in a letter of its own after
                // its first character, as Thai's SARA AM is: marks alone —
                // a Hebrew vowel and the shin dot after it — are the
                // first one's, and a red qamats was drawn in the shin's
                // look when they were taken for the letter's.
                let mark = |x: char| unicode_bidi::bidi_class(x) == unicode_bidi::BidiClass::NSM;
                let spacing = line
                    .get(c..next.min(line.len()))
                    .is_some_and(|t| t.chars().skip(1).any(|ch| !mark(ch)));
                let crosses =
                    spacing && pieces[k..end].iter().any(|&(f, _, _, _)| f > c && f < next);
                let at = if crosses {
                    // Back over the marks to the letter they sit on.
                    let mut b = c;
                    while line[b..].chars().next().is_some_and(mark) {
                        match line[..b].char_indices().next_back() {
                            Some((i, _)) if i >= lo => b = i,
                            _ => break,
                        }
                    }
                    b
                } else {
                    c
                };
                if let Some(r) = piece_at(at) {
                    g.run = r;
                }
            }
        }
        k = end;
        // A run raised off the baseline, or lowered: its glyphs move by
        // that share of its own size, and the line makes room for them
        // (`line_metrics`).
        let rise = raised(spec, run, &styling, scale);
        if rise != 0.0 {
            for g in &mut glyphs[first..] {
                g.y -= rise;
            }
        }
    }
    // The last glyph's tracking is not part of the line's width: nothing
    // follows it to be spaced from.
    if let (false, Some((_, _, run, _))) = (glyphs.is_empty(), pieces.last()) {
        pen -= track_of(spec, *run, scale);
    }
    (glyphs, pen.max(0.0))
}

/// Whether a character reads right to left, or opens a stretch that
/// does: Hebrew, Arabic and their kin, and the marks that say so.
pub fn reads_leftward(c: char) -> bool {
    // Nothing before Hebrew's block reads leftward, and that is all of
    // Latin, Greek and Cyrillic: answered without the table, which asked
    // of every letter of every line of a page of text was a twentieth of
    // a second a layout.
    if c < '\u{0590}' {
        return false;
    }
    // Nor anything outside the blocks right-to-left scripts live in (and
    // their marks, U+200F, U+202B, U+202E and U+2067): Chinese, Korean
    // and Devanagari asked the table of every letter of their paragraph
    // for every line wrapped out of it, which made a long one quadratic.
    if !matches!(c,
        '\u{0590}'..='\u{08FF}'
        | '\u{200F}'
        | '\u{202B}'
        | '\u{202E}'
        | '\u{2067}'
        | '\u{FB1D}'..='\u{FDFF}'
        | '\u{FE70}'..='\u{FEFF}'
        | '\u{10800}'..='\u{10FFF}'
        | '\u{1E800}'..='\u{1EFFF}')
    {
        return false;
    }
    use unicode_bidi::BidiClass::*;
    matches!(unicode_bidi::bidi_class(c), R | AL | RLE | RLO | RLI)
}

/// Whether a character is an Arabic number to the bidi rules (AN): the
/// Arabic-Indic and Persian digits and their separators.
fn arabic_number(c: char) -> bool {
    matches!(c, '\u{0600}'..='\u{08FF}' | '\u{10D30}'..='\u{10E7F}')
        && unicode_bidi::bidi_class(c) == unicode_bidi::BidiClass::AN
}

/// The paragraph a line at `at` in the block was wrapped out of, or the
/// line itself when it is not a slice of the block's text.
fn paragraph_of<'a>(spec: &'a TextSpec, at: usize, line: &'a str) -> &'a str {
    let text = spec.text.as_str();
    if text.get(at..at + line.len()) == Some(line) {
        let start = text[..at].rfind('\n').map_or(0, |i| i + 1);
        let end = text[at..].find('\n').map_or(text.len(), |i| at + i);
        &text[start..end.max(at + line.len())]
    } else {
        line
    }
}

/// Whether the paragraph a line belongs to reads right to left.
fn paragraph_reads_leftward(spec: &TextSpec, at: usize, line: &str) -> bool {
    way_of(spec, at, line).rtl
}

/// The line's pieces in the order they stand on the page, left to
/// right, each with whether it reads right to left: `(from, to, run,
/// rtl)`, offsets into the line as [`pieces_in`] gives them.
///
/// A line all one way is its pieces as they are. One that mixes the two
/// is cut into the stretches the Unicode bidirectional algorithm finds
/// (UAX #9), laid out the way it orders them — so "שלום abc 2026" keeps
/// its Latin and its number reading left to right inside the Hebrew,
/// as every browser draws it. Which way the line's own paragraph reads
/// is decided by its first strong letter, so a line wrapped out of a
/// Hebrew paragraph is ordered as Hebrew even when it holds none.
///
/// `way` is what the paragraph says, where the caller already knows.
fn in_reading_order_in(
    line: &str,
    at: usize,
    spec: &TextSpec,
    way: Option<ParagraphWay>,
) -> Vec<(usize, usize, Option<usize>, bool)> {
    let pieces = pieces_in(spec, at, line.len());
    let way = way.unwrap_or_else(|| way_of(spec, at, line));
    // Arabic-Indic digits are ordered by the bidi rules too, though they
    // read rightward: groups of them with spaces between run leftward as
    // a whole, as a browser sets them (the SVG did, the PNG did not).
    if !way.leftward && !line.chars().any(|c| reads_leftward(c) || arabic_number(c)) {
        return pieces
            .into_iter()
            .map(|(f, t, r)| (f, t, r, false))
            .collect();
    }
    let base = if way.rtl {
        unicode_bidi::Level::rtl()
    } else {
        unicode_bidi::Level::ltr()
    };
    let info = unicode_bidi::BidiInfo::new(line, Some(base));
    let mut out = Vec::new();
    for para in &info.paragraphs {
        let (levels, runs) = info.visual_runs(para, para.range.clone());
        for range in runs {
            let rtl = levels.get(range.start).is_some_and(|l| l.is_rtl());
            // The pieces of the style runs inside this stretch, in the
            // order they stand: a stretch read leftward has its first
            // piece rightmost.
            let mut inside: Vec<_> = pieces
                .iter()
                .filter_map(|&(f, t, r)| {
                    let (f, t) = (f.max(range.start), t.min(range.end));
                    (f < t).then_some((f, t, r, rtl))
                })
                .collect();
            if rtl {
                inside.reverse();
            }
            out.extend(inside);
        }
    }
    out
}

/// How far a run sits above the baseline, in raster pixels: its shift in
/// its own size. Nothing outside a run.
fn raised(spec: &TextSpec, run: Option<usize>, styling: &TextSpec, scale: f32) -> f32 {
    run.and_then(|i| spec.runs.get(i))
        .map_or(0.0, |r| r.shift() * styling.size.max(0.1) * scale)
}

/// The block's pieces that fall inside the `len` bytes at `at`, as
/// offsets into that stretch rather than into the block.
///
/// Every string shaped here is a byte slice of the block's own text —
/// a line the wrapping cut, a word it is measuring, or the text with
/// its newlines turned to spaces, which is the same length — so where
/// a stretch sits in the block is all that is needed to know which runs
/// govern it.
fn pieces_in(spec: &TextSpec, at: usize, len: usize) -> Vec<(usize, usize, Option<usize>)> {
    if spec.runs.is_empty() {
        return vec![(0, len, None)];
    }
    let all = block_pieces(spec);
    // The pieces are in order and do not overlap: the first one that ends
    // past `at` is where this stretch begins.
    let first = all.partition_point(|&(_, e, _)| e <= at);
    all[first..]
        .iter()
        .take_while(|&&(s, _, _)| s < at + len)
        .filter_map(|&(s, e, r)| {
            let (s, e) = (s.max(at), e.min(at + len));
            // Lazily: a piece that ends before this stretch begins would
            // subtract its way past zero on the way to being discarded.
            (s < e).then(|| (s - at, e - at, r))
        })
        .collect()
}

type Pieces = std::rc::Rc<Vec<(usize, usize, Option<usize>)>>;

/// The block being laid out (`which_block`), its pieces, and the last paragraph
/// of it asked about: where it is, and which way it reads.
struct Held(
    [usize; 4],
    Pieces,
    Option<(std::ops::RangeInclusive<usize>, ParagraphWay)>,
);

thread_local! {
    /// The pieces of the block being laid out, and which that is.
    static HELD: std::cell::RefCell<Option<Held>> = const { std::cell::RefCell::new(None) };
}

/// Which block a spec is, by where its text and its runs lie.
fn which_block(spec: &TextSpec) -> [usize; 4] {
    [
        spec.runs.as_ptr() as usize,
        spec.runs.len(),
        spec.text.as_ptr() as usize,
        spec.text.len(),
    ]
}

/// A block's pieces, held for as long as it is being laid out: borrowed all
/// the while, it cannot be another when it is asked about. Finding out that
/// the kept ones are its own is a look at every run, and asked so once a
/// word, ten thousand words with two thousand of them bold took four seconds
/// a key.
struct HeldPieces<'a> {
    before: Option<Held>,
    _spec: std::marker::PhantomData<&'a TextSpec>,
}

fn hold_pieces(spec: &TextSpec) -> HeldPieces<'_> {
    let pieces = block_pieces(spec);
    HeldPieces {
        before: HELD.with(|h| h.replace(Some(Held(which_block(spec), pieces, None)))),
        _spec: std::marker::PhantomData,
    }
}

impl Drop for HeldPieces<'_> {
    fn drop(&mut self) {
        let before = self.before.take();
        HELD.with(|h| *h.borrow_mut() = before);
    }
}

/// The block's pieces (`TextSpec::pieces`), kept from the last block
/// asked about. Setting a block asks for a stretch of it once a word and
/// once a line, and every answer sorted all of its runs again: 800
/// styled runs on 20,000 letters took a fifth of a second to lay out
/// natively, a keystroke seconds on the page. They depend on the runs'
/// ends and the text's length alone wherever every end is a character
/// boundary of the text — which is when they are kept and when they are
/// taken again.
fn block_pieces(spec: &TextSpec) -> Pieces {
    let held = HELD.with(|h| {
        let h = h.borrow();
        h.as_ref()
            .filter(|Held(of, ..)| *of == which_block(spec))
            .map(|Held(_, pieces, _)| pieces.clone())
    });
    if let Some(pieces) = held {
        return pieces;
    }
    type Kept = (Vec<(usize, usize)>, usize, Pieces);
    thread_local! {
        static KEPT: std::cell::RefCell<Option<Kept>> = const { std::cell::RefCell::new(None) };
    }
    let len = spec.text.len();
    let whole = spec.runs.iter().all(|r| {
        spec.text.is_char_boundary(r.start.min(len)) && spec.text.is_char_boundary(r.end.min(len))
    });
    if !whole {
        return std::rc::Rc::new(spec.pieces());
    }
    KEPT.with(|kept| {
        let mut kept = kept.borrow_mut();
        if let Some((ends, n, pieces)) = kept.as_ref() {
            if *n == len
                && ends.len() == spec.runs.len()
                && ends
                    .iter()
                    .zip(&spec.runs)
                    .all(|(&(s, e), r)| s == r.start && e == r.end)
            {
                return pieces.clone();
            }
        }
        let pieces = std::rc::Rc::new(spec.pieces());
        *kept = Some((
            spec.runs.iter().map(|r| (r.start, r.end)).collect(),
            len,
            pieces.clone(),
        ));
        pieces
    })
}

/// Shape one stretch set in one styling, carrying the pen on from
/// wherever the stretch before it left off.
///
/// Shaping stops at a style boundary, so a ligature or a kern never
/// crosses one — which is right: the two halves are set in different
/// faces, and a font has nothing to say about how its letters sit
/// against another's.
#[allow(clippy::too_many_arguments)]
fn shape_piece(
    piece: &str,
    context: (&str, &str),
    from: usize,
    spec: &TextSpec,
    scale: f32,
    run: Option<usize>,
    rtl: bool,
    breaks: &[usize],
    pen: &mut f32,
    glyphs: &mut Vec<Shaped>,
) {
    let set = setting(spec);
    let fonts = set.fonts;
    let face = &fonts.face;
    let px = spec.size.max(0.1) * scale;
    // `size` is ab_glyph's scale — pixels per ascent-to-descent height, not
    // per em — so the shaper's font units are converted by that same
    // height. Using the em here instead sets every advance and offset 16%
    // adrift of the outlines they position in DejaVu Sans.
    let unit = px / fonts.font.height_unscaled();
    let track = tracking(spec, scale);
    // A thickened glyph is wider than the face says, so the pen has to
    // move that much further or a synthesized bold would set tighter
    // than the upright it is made from.
    let heavier = smear(spec, scale);
    // Spaced out, a line sets its letters one by one, as a browser and
    // every type tool do: a ligature tracked as one glyph left the page
    // narrower than the same text anywhere else, an SVG of it included.
    let out = shaped(
        fonts,
        face,
        piece,
        context,
        spec.letter_spacing == 0.0,
        rtl,
        breaks,
    );
    glyphs.reserve(out.len());
    let lacking = match set.made {
        Some((own, ..)) if out.iter().any(|g| g.glyph == 0) => lacking_in(piece, &out, own),
        _ => Vec::new(),
    };
    let mut lacking = lacking.into_iter().peekable();
    for (i, g) in out.iter().enumerate() {
        // Letters the cut has none for, from the face itself, a stretch of
        // them at once so that they join: a peso sign in a bold headline was
        // a box, and Arabic in a face whose italic is Latin a row of them.
        // (Made of that face whole for the one sign, every other letter of
        // the headline changed.)
        if let Some((first, last, lo, hi)) = lacking.peek().copied() {
            if i > first {
                if i == last {
                    lacking.next();
                }
                continue;
            }
            if i == first {
                if i == last {
                    lacking.next();
                }
                let Some((own, _, thicken)) = set.made else {
                    continue;
                };
                let unit = px / own.font.height_unscaled();
                let heavier = if thicken { WEIGHT * px } else { 0.0 };
                let within: Vec<usize> = breaks
                    .iter()
                    .filter(|b| **b > lo && **b < hi)
                    .map(|b| b - lo)
                    .collect();
                let (before, after) = context;
                let near = shaped(
                    own,
                    &own.face,
                    &piece[lo..hi],
                    (
                        &format!("{before}{}", &piece[..lo]),
                        &format!("{}{after}", &piece[hi..]),
                    ),
                    spec.letter_spacing == 0.0,
                    rtl,
                    &within,
                );
                for (k, g) in near.iter().enumerate() {
                    let ends = near.get(k + 1).is_none_or(|n| n.cluster != g.cluster);
                    let extra = if ends { heavier } else { 0.0 };
                    glyphs.push(Shaped {
                        id: ab_glyph::GlyphId(g.glyph as u16),
                        x: *pen + g.x_offset as f32 * unit,
                        y: -(g.y_offset as f32) * unit,
                        advance: g.x_advance as f32 * unit + extra,
                        cluster: from + lo + g.cluster as usize,
                        run,
                        marker: false,
                        made: true,
                    });
                    *pen += g.x_advance as f32 * unit + extra + if ends { track } else { 0.0 };
                }
                continue;
            }
        }
        // Tracking, and a thickened glyph's extra width, come once a
        // letter as it is read — after the last glyph of its cluster — not
        // after every glyph: a face that sets "é" as an e and an accent
        // put the spacing between them, and the accent drifted off its
        // letter by exactly the tracking, a matra off its consonant too.
        let ends = out.get(i + 1).is_none_or(|n| n.cluster != g.cluster);
        let extra = if ends { heavier } else { 0.0 };
        glyphs.push(Shaped {
            id: ab_glyph::GlyphId(g.glyph as u16),
            x: *pen + g.x_offset as f32 * unit,
            y: -(g.y_offset as f32) * unit,
            advance: g.x_advance as f32 * unit + extra,
            cluster: from + g.cluster as usize,
            run,
            marker: false,
            made: false,
        });
        *pen += g.x_advance as f32 * unit + extra + if ends { track } else { 0.0 };
    }
}

/// The stretches of `piece`, shaped as `out`, that its cut has no letters for
/// and `own` has: the first and the last glyph of each, and the bytes it is.
fn lacking_in(
    piece: &str,
    out: &[Placed],
    own: &'static Fonts,
) -> Vec<(usize, usize, usize, usize)> {
    let mut starts: Vec<usize> = out.iter().map(|g| g.cluster as usize).collect();
    starts.sort_unstable();
    starts.dedup();
    let bytes = |c: usize| {
        let next = starts.partition_point(|&s| s <= c);
        (c, starts.get(next).copied().unwrap_or(piece.len()))
    };
    let mut stretches: Vec<(usize, usize, usize, usize)> = Vec::new();
    let mut i = 0;
    while i < out.len() {
        let mut last = i;
        while out
            .get(last + 1)
            .is_some_and(|g| g.cluster == out[i].cluster)
        {
            last += 1;
        }
        let (lo, hi) = bytes(out[i].cluster as usize);
        let lacks = out[i..=last].iter().any(|g| g.glyph == 0)
            && piece.get(lo..hi).is_some_and(|text| {
                !text.is_empty()
                    && text
                        .chars()
                        .all(|c| own.font.glyph_id(c).0 != 0 || joins_the_last(c))
            });
        if lacks {
            match stretches.last_mut() {
                // (Rightward the next begins where the last ended, and
                // leftward it ends where that began.)
                Some(s) if s.1 + 1 == i && (s.3 == lo || s.2 == hi) => {
                    *s = (s.0, last, s.2.min(lo), s.3.max(hi));
                }
                _ => stretches.push((i, last, lo, hi)),
            }
        }
        i = last + 1;
    }
    stretches
}

/// One glyph as the shaper places it, in the face's own units.
#[derive(Clone, Copy)]
struct Placed {
    glyph: u32,
    x_offset: i32,
    y_offset: i32,
    x_advance: i32,
    cluster: u32,
}

/// The shaper's answer for `piece` in a face, kept: what a face makes of
/// a string is the same at every size and every zoom — the size scales
/// what comes back, after — and asking again on every frame was most of
/// what drawing text cost, the shaper working out its plan for the face
/// afresh each time. Kept by the face and the string, and let go of
/// wholesale once there are more than a page of paragraphs could ask for.
fn shaped(
    fonts: &'static Fonts,
    face: &rustybuzz::Face<'static>,
    piece: &str,
    (before, after): (&str, &str),
    ligatures: bool,
    rtl: bool,
    breaks: &[usize],
) -> std::sync::Arc<Vec<Placed>> {
    use std::sync::{Arc, Mutex};
    type Kept = HashMap<(usize, String, String, bool, bool, Vec<usize>), Arc<Vec<Placed>>>;
    // The letters either side of the piece, which the shaper reads and
    // does not set: an Arabic letter joins to the one beside it though
    // that one is bold, or larger, and shaped in a piece of its own. Set
    // alone, a word with its middle made bold fell apart into its
    // letters' final and isolated forms. A few each way are all a shaper
    // looks at.
    let before: String = {
        let mut v: Vec<char> = before.chars().rev().take(5).collect();
        v.reverse();
        v.into_iter().collect()
    };
    let after: String = after.chars().take(5).collect();
    static KEPT: Mutex<Option<Kept>> = Mutex::new(None);
    const MOST: usize = 4096;
    let key = (
        fonts as *const Fonts as usize,
        piece.to_string(),
        format!("{before}\u{0}{after}"),
        ligatures,
        rtl,
        breaks.to_vec(),
    );
    if let Some(found) = KEPT
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .as_ref()
        .and_then(|k| k.get(&key).cloned())
    {
        return found;
    }
    // A stretch of more than one script is set a script at a time, as a
    // browser sets it: shaped as one, the face's rules for the first were
    // used for all, and the Arabic after a Hebrew word came out in
    // unjoined letters, a Hindi one after an English word broken apart.
    let scripts = script_runs(piece);
    if scripts.len() > 1 {
        let mut placed = Vec::new();
        let mut set = |(lo, hi): (usize, usize)| {
            // The letters either side, from the stretch or past it.
            let (left, right) = (
                format!("{before}{}", &piece[..lo]),
                format!("{}{after}", &piece[hi..]),
            );
            let within: Vec<usize> = breaks
                .iter()
                .filter(|b| **b > lo && **b < hi)
                .map(|b| b - lo)
                .collect();
            let part = shaped(
                fonts,
                face,
                &piece[lo..hi],
                (&left, &right),
                ligatures,
                rtl,
                &within,
            );
            placed.extend(part.iter().map(|g| Placed {
                cluster: g.cluster + lo as u32,
                ..*g
            }));
        };
        if rtl {
            scripts.iter().rev().for_each(|r| set(*r));
        } else {
            scripts.iter().for_each(|r| set(*r));
        }
        let placed = Arc::new(placed);
        let mut kept = KEPT.lock().unwrap_or_else(|p| p.into_inner());
        let kept = kept.get_or_insert_with(HashMap::new);
        if kept.len() >= MOST {
            kept.clear();
        }
        kept.insert(key, Arc::clone(&placed));
        return placed;
    }
    let mut buffer = rustybuzz::UnicodeBuffer::new();
    // A tab is set as a space: the face has no glyph for it, and it was
    // drawn as the box a missing glyph is. One byte for one, so every
    // cluster still points where it did.
    buffer.push_str(&piece.replace('\t', " "));
    buffer.set_pre_context(&before);
    buffer.set_post_context(&after);
    // A stretch the bidirectional algorithm reads leftward is shaped
    // that way, whatever its letters: a Latin word inside one is not cut
    // out of it, and its brackets are mirrored. And one it reads
    // rightward is shaped rightward: left to the shaper's own guess,
    // Arabic-Indic digits (Arabic script, read left to right) were set
    // right to left, "١٢٣" drawn "٣٢١", and the European digits sharing
    // their run reversed with them.
    buffer.set_direction(if rtl {
        rustybuzz::Direction::RightToLeft
    } else {
        rustybuzz::Direction::LeftToRight
    });
    let off =
        |tag: &[u8; 4]| rustybuzz::Feature::new(rustybuzz::ttf_parser::Tag::from_bytes(tag), 0, ..);
    let mut features = if ligatures {
        Vec::new()
    } else {
        vec![off(b"liga"), off(b"clig")]
    };
    // Where the look changes inside the piece (a coloured i after an f),
    // the letters either side are joined by no ligature a face may leave
    // out — the joined glyph could wear one look only, and the red i was
    // lost — while what a script must join (an Arabic word, lam-alef, a
    // mark on its letter) and kerning go on across it.
    for &b in breaks {
        let before = piece[..b.min(piece.len())]
            .char_indices()
            .next_back()
            .map_or(b, |(at, _)| at);
        let after = piece[b.min(piece.len())..]
            .chars()
            .next()
            .map_or(b, |c| b + c.len_utf8());
        for tag in [b"liga", b"clig", b"dlig", b"hlig"] {
            features.push(rustybuzz::Feature::new(
                rustybuzz::ttf_parser::Tag::from_bytes(tag),
                0,
                before..after,
            ));
        }
    }
    // And where the look changes inside it, each character is told apart
    // from the one it is set on: by default a mark joins its letter's
    // cluster, and a fatha or an accent coloured apart from its letter
    // was drawn in the letter's colour.
    if !breaks.is_empty() {
        buffer.set_cluster_level(rustybuzz::BufferClusterLevel::MonotoneCharacters);
    }
    let out = rustybuzz::shape(face, &features, buffer);
    // A face whose substitutions make thousands of glyphs of one letter
    // is set a glyph a character instead: a face of 23 KB turned each H
    // into sixteen thousand glyphs, and a line of them held the page for
    // seconds on every frame. A real face's most for one character is a
    // handful: eight a letter, and eight more a piece, since a piece can
    // be a letter alone.
    let letters = piece.chars().count();
    let placed: Arc<Vec<Placed>> = Arc::new(if out.len() > letters.saturating_mul(8) + 8 {
        let mut plain: Vec<Placed> = piece
            .char_indices()
            .map(|(at, c)| {
                let glyph = face
                    .glyph_index(if c == '\t' { ' ' } else { c })
                    .unwrap_or_default();
                Placed {
                    glyph: u32::from(glyph.0),
                    x_offset: 0,
                    y_offset: 0,
                    x_advance: i32::from(face.glyph_hor_advance(glyph).unwrap_or(0)),
                    cluster: at as u32,
                }
            })
            .collect();
        if rtl {
            plain.reverse();
        }
        plain
    } else {
        out.glyph_infos()
            .iter()
            .zip(out.glyph_positions())
            .map(|(info, pos)| Placed {
                glyph: info.glyph_id,
                x_offset: pos.x_offset,
                y_offset: pos.y_offset,
                x_advance: pos.x_advance,
                cluster: info.cluster,
            })
            .collect()
    });
    let mut kept = KEPT.lock().unwrap_or_else(|p| p.into_inner());
    let kept = kept.get_or_insert_with(HashMap::new);
    if kept.len() >= MOST {
        kept.clear();
    }
    kept.insert(key, placed.clone());
    placed
}

/// A glyph's outline in font units, as the font gives it.
///
/// The same at every size, every place and every frame — a glyph is
/// scaled and placed after — and reading it out of the font file was a
/// sixth of what rasterizing a page of text cost, every glyph of every
/// block parsed again each time the page was drawn at a new zoom. Kept by
/// the face and the glyph, and let go of wholesale past a few faces'
/// worth. An outline kept is the outline read, so a glyph drawn from one
/// is the glyph drawn from the other to the bit
/// (`a_glyph_from_a_kept_outline_is_the_glyph`).
fn kept_outline(font: &FontRef<'static>, id: ab_glyph::GlyphId) -> Option<ab_glyph::Outline> {
    use std::sync::{Arc, Mutex};
    type Kept = HashMap<(usize, u16), Option<Arc<ab_glyph::Outline>>>;
    static KEPT: Mutex<Option<Kept>> = Mutex::new(None);
    const MOST: usize = 8192;
    if !keep_outlines() {
        return font.outline(id);
    }
    // The face lives as long as the program (`Fonts` are leaked), so
    // where it is says which it is.
    let key = (font as *const FontRef<'static> as usize, id.0);
    if let Some(found) = KEPT
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .as_ref()
        .and_then(|k| k.get(&key).cloned())
    {
        return found.map(|o| (*o).clone());
    }
    let outline = font.outline(id);
    let mut kept = KEPT.lock().unwrap_or_else(|p| p.into_inner());
    let kept = kept.get_or_insert_with(HashMap::new);
    if kept.len() >= MOST {
        kept.clear();
    }
    kept.insert(key, outline.clone().map(Arc::new));
    outline
}

/// Whether outlines are kept (`kept_outline`) or read from the font each
/// time; a test toggles it to hold the one to the other.
#[cfg(not(test))]
fn keep_outlines() -> bool {
    true
}

#[cfg(test)]
thread_local! {
    static KEEP_OUTLINES: std::cell::Cell<bool> = const { std::cell::Cell::new(true) };
}

#[cfg(test)]
fn keep_outlines() -> bool {
    KEEP_OUTLINES.with(|b| b.get())
}

/// Where a line's start sits, given the block's alignment and the room a
/// lean takes: the x its first glyph's origin lands on. A justified line
/// starts at the left edge and is widened to the right one instead.
fn line_start(spec: &TextSpec, l: &Layout, line_no: usize) -> f32 {
    let slack = l.width - l.room.0 - l.room.1 - l.indents[line_no] - l.widths[line_no];
    l.room.0
        + l.indents[line_no]
        + match l.aligns[line_no] {
            chitrakar_doc::TextAlign::Left => 0.0,
            // A justified line fills the width; one that is not filled — a
            // paragraph's last, a line with no space — sits where its
            // paragraph reads from: a Hebrew paragraph's last line on the
            // right, where it was left on the left.
            chitrakar_doc::TextAlign::Justify => {
                let (line, at) = &l.lines[line_no];
                if paragraph_reads_leftward(spec, *at, line) {
                    // Of a line spread, what is left of the block past the
                    // width it was spread to: a word too long makes the block
                    // wider than that, and the lines end where it does.
                    slack - word_gap(spec, l, line_no) * spread_spaces(line) as f32
                } else {
                    0.0
                }
            }
            chitrakar_doc::TextAlign::Center => slack / 2.0,
            chitrakar_doc::TextAlign::Right => slack,
        }
}

/// What a justified line puts after each of its spaces, in raster
/// pixels: the line's slack shared out among them. Nothing for any other
/// alignment, for a block with no width to fill, for the last line of a
/// paragraph, and for a line with no space in it.
///
/// Every space on the line takes a share, an indent's too — which is
/// what SVG's `word-spacing` says, so the exporter can say it that way
/// and a reader lays the same line.
///
/// A no-break space as much as a plain one, as a browser spreads it: left
/// at its own width, "1 250 €" stood tight in a line spread wide, and the
/// same line in an SVG ran past its column by the share each took there.
fn word_gap(spec: &TextSpec, l: &Layout, line_no: usize) -> f32 {
    if l.aligns[line_no] != chitrakar_doc::TextAlign::Justify || spec.width <= 0.0 {
        return 0.0;
    }
    let (line, at) = &l.lines[line_no];
    if ends_paragraph(spec, line, *at) {
        return 0.0;
    }
    let spaces = spread_spaces(line);
    if spaces == 0 {
        return 0.0;
    }
    // To the width it was given, not to a word too long for it, which runs
    // past: spread to that, every other line went past its edge as well, and
    // the box typed in over them did not.
    let slack = l.wrap - l.indents[line_no] - l.widths[line_no];
    (slack / spaces as f32).max(0.0)
}

/// Whether a character takes a share of a justified line's slack.
fn takes_a_gap(c: char) -> bool {
    matches!(c, ' ' | '\u{A0}')
}

/// How many characters of a line take a share of its slack.
pub fn spread_spaces(line: &str) -> usize {
    line.chars().filter(|c| takes_a_gap(*c)).count()
}

/// A line's ascent and its step to the next, in raster pixels: the
/// tallest of what is set on it. A block in one size is every line the
/// block's own; a run set larger makes the line it is on taller, and its
/// letters share the baseline with the rest of the line. A line with
/// nothing on it is the size of whatever is set where it starts.
fn line_metrics(spec: &TextSpec, line: &str, at: usize, scale: f32) -> (f32, f32) {
    let measure = |styling: &TextSpec| {
        let font = fonts_for(styling)
            .font
            .as_scaled(styling.size.max(0.1) * scale);
        (font.ascent(), line_step(&font, spec))
    };
    if spec.runs.is_empty() {
        return measure(spec);
    }
    // An empty line is asked about the byte after it — its newline —
    // which is styled by whatever was being typed there.
    let len = if line.is_empty() {
        spec.text.len().saturating_sub(at).min(1)
    } else {
        line.len()
    };
    let pieces = pieces_in(spec, at, len);
    let mut best: Option<(f32, f32)> = None;
    for (_, _, run) in pieces {
        let styling = spec.styling_under(run.map(|i| &spec.runs[i]));
        let m = measure(&styling);
        // Raised, a run stands that much taller over the baseline, which
        // moves the baseline down; lowered, it hangs that much further
        // under it. Either way the line steps that much further.
        let rise = raised(spec, run, &styling, scale);
        let m = (m.0 + rise.max(0.0), m.1 + rise.abs());
        best = Some(match best {
            Some(b) => (b.0.max(m.0), b.1.max(m.1)),
            None => m,
        });
    }
    best.unwrap_or_else(|| measure(spec))
}

/// Whether a line is the last of its paragraph: the writer ended it, with
/// a newline or with the end of the text, rather than the width.
fn ends_paragraph(spec: &TextSpec, line: &str, at: usize) -> bool {
    let end = at + line.len();
    end >= spec.text.len() || spec.text.as_bytes()[end] == b'\n'
}

/// Whether a line ends inside a word, and so with a hyphen: at a soft hyphen
/// in it, or where the block's language breaks it (`TextSpec::hyphens`).
fn hyphened(spec: &TextSpec, line: &str, at: usize) -> bool {
    let end = at + line.len();
    let (Some(last), Some(next)) = (
        line.chars().next_back(),
        spec.text.get(end..).and_then(|t| t.chars().next()),
    ) else {
        return false;
    };
    if spec.width <= 0.0 || !next.is_alphanumeric() {
        return false;
    }
    if last == '\u{AD}' {
        return !reads_leftward(next);
    }
    crate::hyphens::known(&spec.hyphens)
        && (last.is_alphabetic() || joins_the_last(last))
        && next.is_alphabetic()
        && !ideographic(last)
        && !ideographic(next)
}

/// The hyphen a line ends with where a word of it goes on in the next, set as
/// the letter before it is, and how much wider it makes the line.
fn hyphen_set(spec: &TextSpec, line: &str, at: usize, scale: f32) -> Option<(Vec<Shaped>, f32)> {
    if !hyphened(spec, line, at) {
        return None;
    }
    let (last, _) = line.char_indices().rfind(|(_, c)| *c != '\u{AD}')?;
    Some(hyphen_after(spec, at + last, scale))
}

/// A hyphen set as the letter at `at` is, and what it adds to a line there:
/// itself and the tracking before it.
fn hyphen_after(spec: &TextSpec, at: usize, scale: f32) -> (Vec<Shaped>, f32) {
    let (glyphs, wide) = shape_line_in("-", at, spec, scale, Some(ParagraphWay::of("-")));
    let run = pieces_in(spec, at, 1).first().and_then(|p| p.2);
    (glyphs, wide + track_of(spec, run, scale))
}

/// One line of a laid-out block, shaped and placed: its glyphs, where it
/// starts, and how wide it is set — which, justified, is wider than it
/// shaped to by the gap after each space. Everything that draws a line
/// or measures along one reads it from here, so the glyphs, the bands
/// under them and what an exporter places are the same line.
fn set_line(spec: &TextSpec, l: &Layout, line_no: usize, scale: f32) -> (Vec<Shaped>, f32, f32) {
    let (line, at) = &l.lines[line_no];
    let (mut glyphs, own) = shape_line(line, *at, spec, scale);
    if let Some((hyphen, wide)) = hyphen_set(spec, line, *at, scale) {
        let set: f32 = hyphen.iter().map(|g| g.advance).sum();
        glyphs.extend(hyphen.into_iter().map(|g| Shaped {
            x: g.x + own + wide - set,
            // Past the line's last letter: it stands for none of them.
            cluster: line.len(),
            ..g
        }));
    }
    let start = line_start(spec, l, line_no);
    let gap = word_gap(spec, l, line_no);
    let mut width = l.widths[line_no];
    if gap > 0.0 {
        // Each glyph moves on by the spaces standing to its left on the
        // page, which is the order the glyphs come in. Counted in the
        // line's own order instead — the spaces written before it — a
        // line read right to left moved its words the wrong way, into
        // one another.
        let mut left = 0usize;
        for g in &mut glyphs {
            let c = g.cluster.min(line.len());
            g.x += gap * left as f32;
            if line
                .get(c..)
                .and_then(|rest| rest.chars().next())
                .is_some_and(takes_a_gap)
            {
                g.advance += gap;
                left += 1;
            }
        }
        width += gap * spread_spaces(line) as f32;
    }
    // A list item's marker, set just before where its first line starts,
    // ahead of the line's own glyphs. After the spacing a justified line
    // is given, which is the line's and not the marker's.
    if let Some(mark) = &l.marks[line_no] {
        let shift = -(mark.width + list_gap(spec, scale));
        let mut out: Vec<Shaped> = mark
            .glyphs
            .iter()
            .map(|g| Shaped {
                x: g.x + shift,
                ..g.clone()
            })
            .collect();
        out.append(&mut glyphs);
        glyphs = out;
    }
    (glyphs, start, width)
}

/// A list item's marker as it is set: its glyphs from a pen at zero, in
/// the styling where its paragraph begins, how wide they set, and what
/// it says.
#[derive(Clone)]
struct Mark {
    glyphs: Vec<Shaped>,
    width: f32,
    text: String,
}

/// The room between a list marker and its item's text: half an em.
fn list_gap(spec: &TextSpec, scale: f32) -> f32 {
    0.5 * spec.size.max(0.1) * scale
}

/// Each paragraph's marker, set, and the indent every line of a list
/// takes: the widest marker and the room after it, so the items' text
/// starts in one column and the numbers end in one. Nothing and no
/// indent for a block that is not a list.
fn list_marks(spec: &TextSpec, scale: f32) -> (Vec<Option<Mark>>, f32) {
    let mut para_at = 0usize;
    let mut widest = None::<f32>;
    let marks: Vec<Option<Mark>> = spec
        .markers()
        .into_iter()
        .zip(spec.text.split('\n'))
        .map(|(marker, paragraph)| {
            let at = para_at;
            para_at += paragraph.len() + 1;
            let text = marker?;
            let run = pieces_in(spec, at, 1).first().and_then(|p| p.2);
            let styling = spec.styling_under(run.map(|i| &spec.runs[i]));
            let (mut pen, mut glyphs) = (0f32, Vec::new());
            shape_piece(
                &text,
                ("", ""),
                0,
                &styling,
                scale,
                run,
                false,
                &[],
                &mut pen,
                &mut glyphs,
            );
            for g in &mut glyphs {
                g.marker = true;
            }
            let width = (pen - tracking(&styling, scale)).max(0.0);
            widest = Some(widest.map_or(width, |w: f32| w.max(width)));
            Some(Mark {
                glyphs,
                width,
                text,
            })
        })
        .collect();
    let indent = widest.map_or(0.0, |w| w + list_gap(spec, scale));
    (marks, indent)
}

/// The bands an underline and a strike-through paint, `[x0, y0, x1, y1]`
/// in raster pixels at `scale`: one per line of text that has any
/// width, under its baseline or through its x-height, as thick as a
/// twentieth of the em and never thinner than a pixel of the page — of
/// the page, not of the raster, or the band would thin as the view zoomed
/// in, to less than half what the exporters write at four times.
fn decoration_bands(spec: &TextSpec, l: &Layout, scale: f32) -> Vec<([f32; 4], Option<usize>)> {
    let anywhere = spec.underline
        || spec.strike
        || spec
            .runs
            .iter()
            .any(|r| r.underline.unwrap_or(false) || r.strike.unwrap_or(false));
    if !anywhere {
        return Vec::new();
    }
    // A band is as thick, and sits as far from the baseline, as the
    // size of what it rules: a run set larger has a heavier line.
    let em_of = |styling: &TextSpec| {
        let fonts = fonts_for(styling);
        styling.size.max(0.1) * scale * fonts.font.units_per_em().unwrap_or(1000.0)
            / fonts.font.height_unscaled()
    };
    let mut bands = Vec::new();
    let _held = hold_pieces(spec);
    for line_no in 0..l.lines.len() {
        if l.widths[line_no] <= 0.0 {
            continue;
        }
        let baseline = l.tops[line_no] + l.ascents[line_no];
        let (glyphs, left, width) = set_line(spec, l, line_no, scale);
        // A line with no runs on it is one stretch, the whole of it: the
        // width the layout already measured, rather than one summed back
        // up out of advances.
        let across = stretches(spec, &glyphs, left, width);
        for (k, &(x0, x1, run)) in across.iter().enumerate() {
            let styling = spec.styling_under(run.map(|i| &spec.runs[i]));
            // As far as the next begins, where that has the same line and only
            // the letters' own spacing lies between: a line under spaced
            // letters broke at each end of a word in another colour. (A
            // word's own line ends with the word, each of the two by itself.)
            let to = |on: fn(&TextSpec) -> bool| match across.get(k + 1) {
                Some(&(next, _, after))
                    if next > x1
                        && next - x1 <= tracking(&styling, scale) + 0.01 * scale
                        && on(&spec.styling_under(after.map(|i| &spec.runs[i]))) =>
                {
                    next
                }
                _ => x1,
            };
            let em = em_of(&styling);
            let thickness = (em * 0.05).max(scale);
            // Under and through the letters where they are: a raised run's
            // strike ran under its letters, and a lowered run's underline
            // through them, ruled from the line's own baseline.
            let baseline = baseline - raised(spec, run, &styling, scale);
            if styling.underline {
                let y0 = baseline + em * 0.1;
                let x1 = to(|s| s.underline);
                bands.push(([x0, y0, x1, y0 + thickness], run));
            }
            if styling.strike {
                let y0 = baseline - em * 0.3;
                let x1 = to(|s| s.strike);
                bands.push(([x0, y0, x1, y0 + thickness], run));
            }
        }
    }
    bands
}

/// How far along a line each style run reaches: `(x0, x1, run)` for each
/// stretch of it, in the raster's own pixels. A line no run touches is
/// one stretch as wide as the layout measured it.
fn stretches(
    spec: &TextSpec,
    glyphs: &[Shaped],
    left: f32,
    width: f32,
) -> Vec<(f32, f32, Option<usize>)> {
    if spec.runs.is_empty() {
        return vec![(left, left + width, None)];
    }
    let mut out: Vec<(f32, f32, Option<usize>)> = Vec::new();
    for g in glyphs.iter().filter(|g| !g.marker) {
        let (x0, x1) = (left + g.x, left + g.x + g.advance);
        match out.last_mut() {
            Some(last) if last.2 == g.run => last.1 = last.1.max(x1),
            _ => out.push((x0, x1, g.run)),
        }
    }
    out
}

/// A guide flattened to the polyline the text walks: the points and
/// whether it closes. An open path keeps its ends; a rectangle or an
/// ellipse is a ring.
pub fn guide_points(spec: &TextSpec) -> Option<(Vec<[f32; 2]>, bool)> {
    let shape = spec.along.as_ref()?;
    match shape {
        VectorShape::Path { closed, .. } => {
            let flat = crate::flatten_shape(shape);
            let VectorShape::Path { points, .. } = flat.as_ref() else {
                return None;
            };
            (points.len() >= 2).then(|| (points.clone(), *closed))
        }
        _ => crate::shape_rings(shape)
            .into_iter()
            .next()
            .filter(|ring| ring.len() >= 2)
            .map(|ring| (ring, true)),
    }
}

/// A guide with its arc length tabulated, so a distance along it finds
/// a point and the direction there.
struct Guide {
    points: Vec<[f32; 2]>,
    /// Arc length at each point, and at the closing segment's end.
    at: Vec<f32>,
    closed: bool,
}

impl Guide {
    fn new(points: Vec<[f32; 2]>, closed: bool, scale: f32) -> Guide {
        let points: Vec<[f32; 2]> = points
            .iter()
            .map(|p| [p[0] * scale, p[1] * scale])
            .collect();
        let mut at = vec![0.0];
        let n = points.len();
        let segments = if closed { n } else { n - 1 };
        for i in 0..segments {
            let (a, b) = (points[i], points[(i + 1) % n]);
            at.push(at[i] + ((b[0] - a[0]).powi(2) + (b[1] - a[1]).powi(2)).sqrt());
        }
        Guide { points, at, closed }
    }

    fn length(&self) -> f32 {
        *self.at.last().unwrap_or(&0.0)
    }

    /// The point `s` along the guide and the unit direction there, or
    /// nothing when an open guide has ended.
    fn at(&self, s: f32) -> Option<([f32; 2], [f32; 2])> {
        let total = self.length();
        if total <= 0.0 {
            return None;
        }
        let s = if self.closed {
            s.rem_euclid(total)
        } else if s < 0.0 || s > total {
            return None;
        } else {
            s
        };
        let n = self.points.len();
        let mut i = self.at.partition_point(|&a| a <= s).saturating_sub(1);
        i = i.min(self.at.len() - 2);
        let (a, b) = (self.points[i], self.points[(i + 1) % n]);
        let len = (self.at[i + 1] - self.at[i]).max(1e-6);
        let t = ((s - self.at[i]) / len).clamp(0.0, 1.0);
        let dir = [(b[0] - a[0]) / len, (b[1] - a[1]) / len];
        Some(([a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t], dir))
    }
}

/// One glyph placed along a guide: where its origin lands, which way
/// its baseline runs, and the text it stands for.
struct AlongGlyph {
    /// Which of the block's style runs set this glyph, if any.
    run: Option<usize>,
    /// Made from the block's own face, its cut lacking it (`Shaped::made`).
    made: bool,
    id: ab_glyph::GlyphId,
    origin: [f32; 2],
    angle: f32,
    cluster: usize,
}

/// The text as one run of glyphs along its guide, at `scale`: lines are
/// joined with spaces, since a guide has no lines. Each glyph's middle
/// sits on the guide, `along_offset` in from its start, turned to the
/// direction there; glyphs past an open guide's end are left out.
fn along_glyphs(spec: &TextSpec, scale: f32) -> (Vec<AlongGlyph>, String) {
    let line = spec.text.replace('\n', " ");
    let Some((points, closed)) = guide_points(spec) else {
        return (Vec::new(), line);
    };
    let guide = Guide::new(points, closed, scale);
    // Turning newlines into spaces keeps every byte offset, so the runs
    // still fall where they were written.
    let (shaped, _) = shape_line(&line, 0, spec, scale);
    let mut out = Vec::with_capacity(shaped.len());
    for g in shaped {
        let s = spec.along_offset * scale + g.x + g.advance / 2.0;
        let Some((p, t)) = guide.at(s) else {
            continue;
        };
        // "Up" for the glyph is the left of the direction of travel, in
        // a y-down space; a mark's offset rides along that.
        let n = [t[1], -t[0]];
        let half = g.advance / 2.0;
        out.push(AlongGlyph {
            id: g.id,
            origin: [
                p[0] - t[0] * half - n[0] * g.y,
                p[1] - t[1] * half - n[1] * g.y,
            ],
            angle: t[1].atan2(t[0]),
            cluster: g.cluster,
            run: g.run,
            made: g.made,
        });
    }
    (out, line)
}

/// Where text along a path starts to stand at the path's start, its
/// middle or its end (`to` nought, a half or one), as `along_offset`. A
/// closed path has neither end: it starts, is centred or ends at its top,
/// which is where words round a circle are looked for; at its foot where
/// the words stand inside it, since they read upright there.
pub fn along_start(spec: &TextSpec, to: f32) -> Option<f32> {
    let line = spec.text.replace('\n', " ");
    let (points, closed) = guide_points(spec)?;
    let guide = Guide::new(points, closed, 1.0);
    let total = guide.length();
    let (shaped, _) = shape_line(&line, 0, spec, 1.0);
    let wide = shaped
        .iter()
        .map(|g| g.x + g.advance)
        .fold(0.0f32, f32::max);
    if total <= 0.0 {
        return None;
    }
    if !closed {
        return Some(((total - wide) * to).max(0.0));
    }
    // The highest there is of it, or the middle of a level top: the longest
    // stretch of it, which may go over where the path starts and ends. (A
    // rectangle's start is a corner of its top, and words were centred on
    // the corner.)
    let n = guide.points.len();
    let turns: f32 = (0..n)
        .map(|i| {
            let (a, b) = (guide.points[i], guide.points[(i + 1) % n]);
            a[0] * b[1] - b[0] * a[1]
        })
        .sum();
    let up = if turns < 0.0 { -1.0 } else { 1.0 };
    let high = guide
        .points
        .iter()
        .map(|p| p[1] * up)
        .fold(f32::MAX, f32::min);
    let near = (total * 1e-3).max(1e-3);
    const PARTS: usize = 1000;
    let level = |i: usize| {
        guide
            .at(total * (i % PARTS) as f32 / PARTS as f32)
            .is_some_and(|(p, _)| p[1] * up - high <= near)
    };
    let (mut best, mut run) = ((0usize, 0usize), 0usize);
    for i in 0..PARTS * 2 {
        run = if level(i) { run + 1 } else { 0 };
        if run > best.1 && run <= PARTS {
            best = (i + 1 - run, run);
        }
    }
    let (first, long) = best;
    let top = total * (first as f32 + long.saturating_sub(1) as f32 / 2.0) / PARTS as f32;
    Some((top - wide * to).rem_euclid(total))
}

/// A glyph's outline leaned by `slant` and turned by `angle`, then scaled
/// and placed like any other. The outline is in font units with y up, so
/// a turn of `angle` on the page is a turn of `-angle` here.
fn turned(
    font: &FontRef<'static>,
    glyph: ab_glyph::Glyph,
    slant: f32,
    angle: f32,
    factor: ab_glyph::PxScaleFactor,
) -> Option<ab_glyph::OutlinedGlyph> {
    use ab_glyph::{point, OutlineCurve, Point};
    let (sin, cos) = angle.sin_cos();
    let turn = |p: Point| {
        let x = p.x + slant * p.y;
        point(x * cos + p.y * sin, -x * sin + p.y * cos)
    };
    let mut outline = kept_outline(font, glyph.id)?;
    let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
    let mut note = |p: Point| {
        x0 = x0.min(p.x);
        x1 = x1.max(p.x);
        y0 = y0.min(p.y);
        y1 = y1.max(p.y);
        p
    };
    for curve in &mut outline.curves {
        match curve {
            OutlineCurve::Line(a, b) => {
                *a = note(turn(*a));
                *b = note(turn(*b));
            }
            OutlineCurve::Quad(a, b, c) => {
                *a = note(turn(*a));
                *b = note(turn(*b));
                *c = note(turn(*c));
            }
            OutlineCurve::Cubic(a, b, c, d) => {
                *a = note(turn(*a));
                *b = note(turn(*b));
                *c = note(turn(*c));
                *d = note(turn(*d));
            }
        }
    }
    if x0 > x1 {
        return None;
    }
    // ab_glyph keeps the top edge in `min` and the bottom in `max`.
    outline.bounds = ab_glyph::Rect {
        min: point(x0, y1),
        max: point(x1, y0),
    };
    Some(ab_glyph::OutlinedGlyph::new(glyph, outline, factor))
}

/// The glyphs of a block along its guide as outlines ready to draw, at
/// `scale`, with the box they cover: `(outlines, [x0, y0, x1, y1])`.
///
/// `phase` slides every glyph by that much, in raster pixels, for a
/// raster laid on the grid the block is seen on (see `rasterize_on_grid`).
fn along_outlines(
    spec: &TextSpec,
    scale: f32,
    phase: [f32; 2],
) -> (Vec<(ab_glyph::OutlinedGlyph, u16)>, [f32; 4]) {
    let cuts = Palette::of(spec, scale);
    let (glyphs, _) = along_glyphs(spec, scale);
    let mut out = Vec::with_capacity(glyphs.len());
    let mut bounds = [f32::MAX, f32::MAX, f32::MIN, f32::MIN];
    for g in glyphs {
        let cut = cuts.cut(g.run, g.made);
        let px = cut.px;
        let font = cut.fonts.font.as_scaled(px);
        // A glyph on a guide is turned to follow it, so the thickening
        // runs along its own baseline rather than along the page's.
        let (cos, sin) = (g.angle.cos(), g.angle.sin());
        for shift in &cut.passes {
            let glyph = g.id.with_scale_and_position(
                px,
                ab_glyph::point(
                    g.origin[0] + shift * cos + phase[0],
                    g.origin[1] + shift * sin + phase[1],
                ),
            );
            if let Some(outlined) =
                turned(font.font, glyph, cut.slant, g.angle, font.scale_factor())
            {
                let b = outlined.px_bounds();
                bounds = [
                    bounds[0].min(b.min.x),
                    bounds[1].min(b.min.y),
                    bounds[2].max(b.max.x),
                    bounds[3].max(b.max.y),
                ];
                out.push((outlined, cut.tint));
            }
        }
    }
    if out.is_empty() {
        bounds = [0.0, 0.0, 0.0, 0.0];
    }
    (out, bounds)
}

/// The box a block covers in its own space, `[x0, y0, x1, y1]`: from the
/// origin for text in lines, wherever the glyphs land for text along a
/// guide.
pub fn bounds(spec: &TextSpec) -> [f32; 4] {
    if spec.along.is_some() {
        let (_, b) = along_outlines(spec, 1.0, [0.0, 0.0]);
        [
            b[0].floor(),
            b[1].floor(),
            b[2].ceil().max(b[0].floor() + 1.0),
            b[3].ceil().max(b[1].floor() + 1.0),
        ]
    } else {
        let (w, h) = measure(spec);
        [0.0, 0.0, w, h]
    }
}

/// The file behind the face a block draws with, for an exporter that
/// embeds it, and what an embedder needs to know: the name the face was
/// registered under, its units per em, the ascent-to-descent height in
/// those units — what `size` scales — and the ascent and descent.
#[derive(Clone)]
pub struct FaceFile {
    pub name: String,
    pub bytes: &'static [u8],
    pub units_per_em: f32,
    pub height: f32,
    pub ascent: f32,
    pub descent: f32,
    pub glyph_count: usize,
}

/// Whether a character is one of Unicode's presentation forms — a
/// ligature (ﬃ) or one of Arabic's joined letters (ﻣ) — kept for old
/// encodings, and not what anybody typed.
/// Whether the face in `data` (the `index`th of a collection) has a glyph
/// for `c`.
pub fn face_has_char(data: &[u8], index: u32, c: char) -> bool {
    rustybuzz::ttf_parser::Face::parse(data, index).is_ok_and(|f| f.glyph_index(c).is_some())
}

/// The glyph a face has for each of `chars` that it has one for.
pub fn glyphs_of(data: &[u8], index: u32, chars: &[char]) -> Vec<(u32, u16)> {
    let Ok(face) = rustybuzz::ttf_parser::Face::parse(data, index) else {
        return Vec::new();
    };
    chars
        .iter()
        .filter_map(|&c| Some((c as u32, face.glyph_index(c)?.0)))
        .filter(|&(_, g)| g != 0)
        .collect()
}

/// Whether a face joins whole words to one glyph, as an icon font does:
/// `star` to a star. More letters than any joined for looks — `ffi`, `ffj` —
/// and all of them letters a name is written in.
pub fn joins_words(data: &[u8], index: u32) -> bool {
    use rustybuzz::ttf_parser::{gsub::SubstitutionSubtable, Face, GlyphId};
    let Ok(face) = Face::parse(data, index) else {
        return false;
    };
    let Some(gsub) = face.tables().gsub else {
        return false;
    };
    let letters: std::collections::HashSet<GlyphId> = ('a'..='z')
        .chain('0'..='9')
        .chain(['_'])
        .filter_map(|c| face.glyph_index(c))
        .collect();
    gsub.lookups.into_iter().any(|lookup| {
        lookup
            .subtables
            .into_iter::<SubstitutionSubtable>()
            .any(|sub| {
                let SubstitutionSubtable::Ligature(joins) = sub else {
                    return false;
                };
                joins.ligature_sets.into_iter().any(|set| {
                    set.into_iter().any(|l| {
                        l.components.len() >= 3
                            && l.components.into_iter().all(|g| letters.contains(&g))
                    })
                })
            })
    })
}

/// Whether a character is drawn the same whatever stands beside it, so
/// that it can be taken from another face alone.
pub fn stands_alone(c: char) -> bool {
    use unicode_script::{Script, UnicodeScript};
    matches!(
        c.script(),
        Script::Common
            | Script::Latin
            | Script::Greek
            | Script::Cyrillic
            | Script::Armenian
            | Script::Georgian
    )
}

/// The characters `font` has a glyph for and `other` has none, of those
/// that stand alone, each with `font`'s glyph.
pub fn characters_lacking(font: &[u8], other: &[u8], index: u32) -> Vec<(u32, u16)> {
    let mut out = Vec::new();
    let (Ok(own), Ok(other)) = (
        rustybuzz::ttf_parser::Face::parse(font, 0),
        rustybuzz::ttf_parser::Face::parse(other, index),
    ) else {
        return out;
    };
    for sub in own.tables().cmap.iter().flat_map(|c| c.subtables) {
        if sub.is_unicode() {
            sub.codepoints(|c| {
                let Some(ch) = char::from_u32(c) else { return };
                if let Some(g) = own.glyph_index(ch) {
                    if stands_alone(ch) && other.glyph_index(ch).is_none() {
                        out.push((c, g.0));
                    }
                }
            });
        }
    }
    out
}

pub fn is_presentation_form(c: char) -> bool {
    matches!(c as u32, 0xFB00..=0xFDFF | 0xFE70..=0xFEFF)
}

/// Every (glyph, character) a face's Unicode character maps pair, each
/// glyph at least once with the character ranking first for it.
///
/// Walked by hand where a map is made of ranges of codes (formats 12
/// and 13): a range may say it runs to 0xFFFFFFFF, and walked code by
/// code — as the font reader's own list of codes does — a 2 KB face of
/// fifty such ranges kept a PDF export going for minutes. A range is
/// walked only as far as there are characters, and as there are glyphs
/// for it to reach; a range of codes all given one glyph, only until a
/// character that ranks first for it.
fn each_char_glyph(fonts: &Fonts, mut found: impl FnMut(u16, char)) {
    use rustybuzz::ttf_parser::cmap::Format;
    // The missing glyph stands for no character, whichever reach it.
    let mut put = |g: u16, c: char| {
        if g != 0 {
            found(g, c);
        }
    };
    let face: &rustybuzz::ttf_parser::Face = &fonts.face;
    let glyphs = face.number_of_glyphs() as u32;
    if let Some(cmap) = face.tables().cmap {
        for sub in cmap.subtables {
            if !sub.is_unicode()
                || matches!(
                    sub.format,
                    Format::SegmentedCoverage(_) | Format::ManyToOneRangeMappings(_)
                )
            {
                continue;
            }
            sub.codepoints(|c| {
                if let (Some(ch), Some(g)) = (char::from_u32(c), sub.glyph_index(c)) {
                    put(g.0, ch);
                }
            });
        }
    }
    let Some(raw) = face
        .raw_face()
        .table(rustybuzz::ttf_parser::Tag::from_bytes(b"cmap"))
    else {
        return;
    };
    let be16 = |at: usize| {
        raw.get(at..at + 2)
            .map(|b| u16::from_be_bytes([b[0], b[1]]) as u32)
    };
    let be32 = |at: usize| {
        raw.get(at..at + 4)
            .map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    };
    let Some(records) = be16(2) else { return };
    let mut seen = std::collections::HashSet::new();
    for r in 0..records as usize {
        let at = 4 + r * 8;
        let (Some(platform), Some(encoding), Some(offset)) = (be16(at), be16(at + 2), be32(at + 4))
        else {
            continue;
        };
        let unicode = platform == 0 || (platform == 3 && (encoding == 1 || encoding == 10));
        let sub = offset as usize;
        // Two encodings may share one map.
        if !unicode || !seen.insert(sub) {
            continue;
        }
        let Some(format) = be16(sub) else { continue };
        if format != 12 && format != 13 {
            continue;
        }
        let Some(groups) = be32(sub + 12) else {
            continue;
        };
        for i in 0..groups as usize {
            let g = sub + 16 + i * 12;
            let (Some(start), Some(end), Some(first)) = (be32(g), be32(g + 4), be32(g + 8)) else {
                break;
            };
            let end = end.min(0x10FFFF);
            if start > end || first >= glyphs {
                continue;
            }
            if format == 12 {
                let last = end.min(start + (glyphs - 1 - first));
                for c in start..=last {
                    if let Some(ch) = char::from_u32(c) {
                        put((first + (c - start)) as u16, ch);
                    }
                }
            } else {
                for c in start..=end {
                    if let Some(ch) = char::from_u32(c) {
                        put(first as u16, ch);
                        if !is_presentation_form(ch) {
                            break;
                        }
                    }
                }
            }
        }
    }
}

impl FaceFile {
    /// Each glyph the face's character map reaches, with the character
    /// that reaches it (the lowest, where several share a glyph): the
    /// text a glyph stands for on its own, whatever cluster it was drawn
    /// in.
    pub fn glyph_chars(&self) -> std::collections::HashMap<u16, char> {
        let mut out = std::collections::HashMap::new();
        // A plain character before a presentation form, which a face maps
        // its ligatures and Arabic's joined letters to (`is_presentation_form`).
        let rank = |c: char| (is_presentation_form(c), c);
        let fonts = fonts_named(&self.name);
        each_char_glyph(fonts, |g, c| {
            out.entry(g)
                .and_modify(|was: &mut char| {
                    if rank(c) < rank(*was) {
                        *was = c;
                    }
                })
                .or_insert(c);
        });
        out
    }

    /// A glyph's advance, in thousandths of an em — a PDF width.
    pub fn advance(&self, glyph: u16) -> f32 {
        fonts_named(&self.name)
            .font
            .h_advance_unscaled(ab_glyph::GlyphId(glyph))
            * 1000.0
            / self.units_per_em
    }

    /// A glyph's outline in font units, y up: its contours one after
    /// another, each piece starting where the one before it ended until
    /// a new contour begins somewhere else. Empty for a glyph with no
    /// ink, as a space has none.
    pub fn outline(&self, glyph: u16) -> Vec<GlyphCurve> {
        use ab_glyph::OutlineCurve;
        let p = |q: ab_glyph::Point| [q.x, q.y];
        fonts_named(&self.name)
            .font
            .outline(ab_glyph::GlyphId(glyph))
            .map(|o| {
                o.curves
                    .iter()
                    .map(|c| match *c {
                        OutlineCurve::Line(a, b) => GlyphCurve::Line(p(a), p(b)),
                        OutlineCurve::Quad(a, b, c) => GlyphCurve::Quad(p(a), p(b), p(c)),
                        OutlineCurve::Cubic(a, b, c, d) => {
                            GlyphCurve::Cubic(p(a), p(b), p(c), p(d))
                        }
                    })
                    .collect()
            })
            .unwrap_or_default()
    }
}

/// One piece of a glyph's outline: a line, or a quadratic or cubic
/// curve through its control points, from the first point to the last.
#[derive(Clone, Copy, Debug)]
pub enum GlyphCurve {
    Line([f32; 2], [f32; 2]),
    Quad([f32; 2], [f32; 2], [f32; 2]),
    Cubic([f32; 2], [f32; 2], [f32; 2], [f32; 2]),
}

/// One glyph as placed: which, where its origin sits (document pixels
/// from the block's top-left, on its line's baseline), and the text it
/// stands for — empty for a glyph that shares its text with the one
/// before it, as the pieces of a decomposed character do.
pub struct PlacedGlyph {
    pub id: u16,
    pub x: f32,
    pub y: f32,
    /// Which way the baseline runs, in radians on the page; zero for
    /// text in lines.
    pub angle: f32,
    pub text: String,
}

/// One stretch of a block set in one way, for an exporter that sets type
/// itself: the face, the em it is scaled to, the colour it is drawn in,
/// the lean and the thickening the rasterizer would add (zero when the
/// face carries its own), and the glyphs placed as the raster places
/// them.
pub struct PlacedRun {
    pub face: FaceFile,
    pub em: f32,
    pub fill: AuthoredColor,
    /// Zero when the face leans by itself.
    pub lean: f32,
    /// How much a bold the face cannot supply thickens the outlines, in
    /// document pixels — a stroke of this width around each glyph does
    /// on a page what the smear does in the raster. Zero when the face
    /// carries its own bold.
    pub thicken: f32,
    /// The family the run asked for, as a page names it (the bundled
    /// face's name when it asked for none), and whether bold and italic.
    /// An exporter that names the face rather than drawing it says
    /// these, and the face it was set in is what they stand for.
    pub family: String,
    pub bold: bool,
    pub italic: bool,
    /// Whether these are letters its cut has none for, made from the
    /// family's own face.
    pub made: bool,
    pub glyphs: Vec<PlacedGlyph>,
}

/// A block as glyphs: one entry per stretch set in one way, in the order
/// they are drawn. A block with no style runs has exactly one.
pub struct PlacedText {
    pub runs: Vec<PlacedRun>,
    /// Underline and strike-through bands, `[x0, y0, x1, y1]` in document
    /// pixels, each with the colour to draw it in.
    pub decorations: Vec<([f32; 4], AuthoredColor)>,
}

/// The name of the face a block draws with.
fn face_name(spec: &TextSpec) -> String {
    match setting(spec).twin {
        Some(twin) => twin.to_string(),
        None => own_face_name(spec),
    }
}

/// The name of the face a block asks for by its own, whatever cut of it is
/// drawn.
fn own_face_name(spec: &TextSpec) -> String {
    if !spec.font.is_empty() && spec.font != DEFAULT_FONT && has_font(&spec.font) {
        spec.font.clone()
    } else {
        DEFAULT_FONT.to_string()
    }
}

fn fonts_named(name: &str) -> &'static Fonts {
    if name == DEFAULT_FONT {
        return bundled();
    }
    registry()
        .read()
        .ok()
        .and_then(|r| r.get(name).copied())
        .unwrap_or_else(bundled)
}

/// The text each glyph of a shaped run stands for: from its cluster to
/// the next that differs, so a ligature keeps both its letters and the
/// pieces of a decomposed character share one (the later ones get none).
///
/// A stretch read right to left comes out of the shaper last letter
/// first, so "the next that differs" is the next cluster up the line,
/// wherever its glyph stands.
fn cluster_texts(line: &str, clusters: &[usize]) -> Vec<String> {
    let mut starts: Vec<usize> = clusters.to_vec();
    starts.sort_unstable();
    starts.dedup();
    let mut told = std::collections::HashSet::new();
    clusters
        .iter()
        .map(|&c| {
            if !told.insert(c) {
                return String::new();
            }
            let end = starts
                .get(starts.partition_point(|&d| d <= c))
                .copied()
                .unwrap_or(line.len())
                .max(c);
            line.get(c..end).unwrap_or("").to_string()
        })
        .collect()
}

pub fn placed(spec: &TextSpec) -> PlacedText {
    let l = layout(spec, 1.0);
    // Glyphs are handed over a stretch at a time, a stretch being the
    // glyphs set one way that follow one another, so an exporter switches
    // face and colour once a stretch rather than once a letter — and in
    // the order they are read. Gathered per run instead, a block's plain
    // words came out first and each styled word after them: text copied
    // out of a PDF read "The quick fox … brown", and a search for "brown
    // fox" found nothing.
    let last_run = spec.runs.len();
    let mut by_run: Vec<((usize, bool), Vec<PlacedGlyph>)> = Vec::new();
    let mut push = |run: Option<usize>, made: bool, glyph: PlacedGlyph| {
        let at = (run.map_or(0, |i| i + 1).min(last_run), made);
        match by_run.last_mut() {
            Some((was, glyphs)) if *was == at => glyphs.push(glyph),
            _ => by_run.push((at, vec![glyph])),
        }
    };
    if spec.along.is_some() {
        let (along, line) = along_glyphs(spec, 1.0);
        let clusters: Vec<usize> = along.iter().map(|g| g.cluster).collect();
        for (g, text) in along.iter().zip(cluster_texts(&line, &clusters)) {
            push(
                g.run,
                g.made,
                PlacedGlyph {
                    id: g.id.0,
                    x: g.origin[0],
                    y: g.origin[1],
                    angle: g.angle,
                    text,
                },
            );
        }
    } else {
        let _held = hold_pieces(spec);
        for (line_no, (line, _)) in l.lines.iter().enumerate() {
            let baseline = l.tops[line_no] + l.ascents[line_no];
            let (shaped, start, _) = set_line(spec, &l, line_no, 1.0);
            // A marker stands for no byte of the line: its glyphs say the
            // marker, each its own share of it as a line's glyphs say the
            // line's, and the line's own glyphs say the line.
            let texts_of = |marker: bool, text: &str| {
                let clusters: Vec<usize> = shaped
                    .iter()
                    .filter(|g| g.marker == marker)
                    .map(|g| g.cluster)
                    .collect();
                cluster_texts(text, &clusters).into_iter()
            };
            let mark = l.marks[line_no].as_ref().map_or("", |m| m.text.as_str());
            let (mut marked, mut body) = (texts_of(true, mark), texts_of(false, line));
            let texts: Vec<String> = shaped
                .iter()
                .map(|g| if g.marker { marked.next() } else { body.next() }.unwrap_or_default())
                .collect();
            // (A hyphen put in where a word is broken is a soft one to who
            // copies the words out, or the word comes out in two.)
            let put_in = |g: &Shaped| {
                !g.marker
                    && g.cluster == line.len()
                    && !line.is_empty()
                    && !line.ends_with('\u{AD}')
            };
            for (g, text) in shaped.iter().zip(texts) {
                let text = if put_in(g) {
                    "\u{AD}".to_string()
                } else {
                    text
                };
                push(
                    g.run,
                    g.made,
                    PlacedGlyph {
                        id: g.id.0,
                        x: start + g.x,
                        y: baseline + g.y,
                        angle: 0.0,
                        text,
                    },
                );
            }
        }
    }

    let mut runs = Vec::new();
    for ((at, made), glyphs) in by_run {
        let which = (at > 0).then(|| &spec.runs[at - 1]);
        let styling = spec.styling_under(which);
        let set = setting(&styling);
        let (fonts, lean, thicken) = match set.made {
            Some(own) if made => own,
            _ => (set.fonts, set.lean, set.thicken),
        };
        let name = match set.made {
            Some(_) if made => own_face_name(&styling),
            _ => face_name(&styling),
        };
        let upem = fonts.font.units_per_em().unwrap_or(1000.0);
        runs.push(PlacedRun {
            face: FaceFile {
                bytes: fonts.bytes,
                units_per_em: upem,
                height: fonts.font.height_unscaled(),
                ascent: fonts.font.ascent_unscaled(),
                descent: fonts.font.descent_unscaled(),
                glyph_count: fonts.font.glyph_count(),
                name,
            },
            em: styling.size.max(0.1) * upem / fonts.font.height_unscaled(),
            fill: styling.fill.clone(),
            lean: if lean { SLANT } else { 0.0 },
            thicken: if thicken {
                WEIGHT * styling.size.max(0.1)
            } else {
                0.0
            },
            family: if styling.font.is_empty() {
                DEFAULT_FONT.to_string()
            } else {
                styling.font.clone()
            },
            bold: styling.bold,
            italic: styling.italic,
            made: made && set.made.is_some(),
            glyphs,
        });
    }
    PlacedText {
        decorations: if spec.along.is_some() {
            Vec::new()
        } else {
            decoration_bands(spec, &l, 1.0)
                .into_iter()
                .map(|(band, run)| (band, spec.styling_under(run.map(|i| &spec.runs[i])).fill))
                .collect()
        },
        runs,
    }
}

/// Where a block's caret stands and what a pick in it covers, line by line,
/// for an editor that draws them over the block itself: each line as
/// `[from, to, top, height, carets.., lefts.., rights..]` in the block's own
/// pixels, its text from `from` to `to` counted as a page's script counts
/// (UTF-16), a caret before each letter and one past the last, and each
/// letter's two sides. Nothing for text along a path.
pub fn caret_lines(spec: &TextSpec) -> Vec<f32> {
    if spec.along.is_some() {
        return Vec::new();
    }
    let l = layout(spec, 1.0);
    let mut out = Vec::new();
    // How many of the script's letters come before a line's first.
    let (mut counted, mut units) = (0usize, 0usize);
    let mut units_to = |at: usize| {
        units += spec.text[counted..at].encode_utf16().count();
        counted = at;
        units
    };
    let _held = hold_pieces(spec);
    for (line_no, (line, at)) in l.lines.iter().enumerate() {
        // With the space it was broken at, which the line leaves out.
        let next = match l.lines.get(line_no + 1) {
            Some((_, n)) if spec.text.as_bytes().get(n - 1) == Some(&b'\n') => n - 1,
            Some((_, n)) => *n,
            None => spec.text.len(),
        };
        let from = units_to(*at);
        let letters: Vec<(usize, char)> = spec.text[*at..next].char_indices().collect();
        let (shaped, start, width) = set_line(spec, &l, line_no, 1.0);
        let shaped: Vec<&Shaped> = shaped.iter().filter(|g| !g.marker).collect();
        // Each letter's sides, by the glyphs that stand for it: those of one
        // cluster share what it covers.
        let clusters: std::collections::BTreeSet<usize> =
            shaped.iter().map(|g| g.cluster).collect();
        let mut boxes: std::collections::BTreeMap<usize, (f32, f32, bool)> = Default::default();
        let order = in_reading_order_in(line, *at, spec, None);
        for g in &shaped {
            let leftward = order
                .iter()
                .any(|(f, t, _, rtl)| *rtl && (*f..*t).contains(&g.cluster));
            let (a, b) = (start + g.x, start + g.x + g.advance);
            let one = boxes
                .entry(g.cluster)
                .or_insert((f32::MAX, f32::MIN, leftward));
            *one = (one.0.min(a), one.1.max(b), one.2 || leftward);
        }
        let rtl = paragraph_reads_leftward(spec, *at, line);
        let end = if rtl { start } else { start + width };
        let mut sides: Vec<(f32, f32, bool)> = Vec::with_capacity(letters.len());
        for (i, _) in &letters {
            let Some((&c, &(a, b, leftward))) = boxes.range(..=*i).next_back() else {
                sides.push((end, end, rtl));
                continue;
            };
            if *i >= line.len() {
                sides.push((end, end, rtl));
                continue;
            }
            // Which of its cluster's letters it is.
            let stop = clusters
                .range(c + 1..)
                .next()
                .copied()
                .unwrap_or(line.len());
            let of = line[c..stop].chars().count().max(1) as f32;
            let k = line[c..*i].chars().count() as f32;
            let (a, b) = if leftward {
                (b - (b - a) * (k + 1.0) / of, b - (b - a) * k / of)
            } else {
                (a + (b - a) * k / of, a + (b - a) * (k + 1.0) / of)
            };
            sides.push((a, b, leftward));
        }
        let n: usize = letters.iter().map(|(_, c)| c.len_utf16()).sum();
        let height = l.tops.get(line_no + 1).map_or(l.height, |t| *t) - l.tops[line_no];
        // (An empty line is as tall as what is styled where it stands.)
        let within = line.len().max(usize::from(*at < spec.text.len()));
        let tallest = pieces_in(spec, *at, within)
            .into_iter()
            .map(|(_, _, run)| spec.styling_under(run.map(|r| &spec.runs[r])).size)
            .fold(0f32, f32::max);
        let tallest = if tallest > 0.0 { tallest } else { spec.size };
        let head = [
            from as f32,
            (from + n) as f32,
            l.tops[line_no],
            tallest.max(1.0).min(height.max(1.0) * 2.0),
        ];
        out.extend(head);
        // (A letter past the first plane is two of the script's: its caret
        // and its sides are said twice.)
        let twice = |i: usize| std::iter::repeat_n(i, letters[i].1.len_utf16());
        let each: Vec<usize> = (0..letters.len()).flat_map(twice).collect();
        out.extend(each.iter().map(|i| {
            let (a, b, leftward) = sides[*i];
            if leftward {
                b
            } else {
                a
            }
        }));
        out.push(match sides.last() {
            Some((a, _, true)) => *a,
            Some((_, b, false)) => *b,
            None => end,
        });
        out.extend(each.iter().map(|i| sides[*i].0));
        out.extend(each.iter().map(|i| sides[*i].1));
    }
    out
}

/// A rasterized text block: alpha coverage (0..=1) at natural size.
pub struct TextRaster {
    pub width: u32,
    pub height: u32,
    pub coverage: Vec<f32>,
    /// The colours the block's style runs ask for, when they ask for
    /// more than one. Empty for a block set in a single colour, which
    /// is every block that has no runs — the painter then uses the
    /// block's own fill and never looks here.
    pub colors: Vec<AuthoredColor>,
    /// Which of `colors` inked each pixel. Empty alongside `colors`.
    /// Sixteen bits: at eight the 257th colour of a block was drawn in
    /// the first's.
    pub tint: Vec<u16>,
    /// Where the raster's top-left sits in the block's own space, in
    /// natural (unscaled) pixels: the origin for text in lines, and the
    /// glyphs' extent for text along a guide, which can run anywhere.
    pub origin: (f32, f32),
    /// Where each row's ink is: the first texel with any coverage and
    /// one past the last, `(0, 0)` for a row with none. Most of a block
    /// is not ink — the leading between lines, the short line's end —
    /// and the painter skips what it would only find empty.
    pub ink: Vec<(u32, u32)>,
}

/// Each row's ink, for [`TextRaster::ink`].
pub fn row_ink(width: u32, height: u32, coverage: &[f32]) -> Vec<(u32, u32)> {
    (0..height as usize)
        .map(|j| {
            let row = &coverage[j * width as usize..(j + 1) * width as usize];
            match (
                row.iter().position(|c| *c > 0.0),
                row.iter().rposition(|c| *c > 0.0),
            ) {
                (Some(a), Some(b)) => (a as u32, b as u32 + 1),
                _ => (0, 0),
            }
        })
        .collect()
}

impl TextRaster {
    pub fn sample(&self, x: u32, y: u32) -> f32 {
        if x >= self.width || y >= self.height {
            return 0.0;
        }
        self.coverage[(y * self.width + x) as usize]
    }

    /// Coverage at a fractional position, interpolated between the four
    /// texels around it. Off the edge reads as no ink, so glyphs fade out
    /// rather than smearing their border row.
    pub fn sample_at(&self, x: f32, y: f32) -> f32 {
        let (u, v) = (x - 0.5, y - 0.5);
        let (u0, v0) = (u.floor(), v.floor());
        let (fx, fy) = (u - u0, v - v0);
        let at = |i: f32, j: f32| {
            if i < 0.0 || j < 0.0 {
                0.0
            } else {
                self.sample(i as u32, j as u32)
            }
        };
        let top = at(u0, v0) * (1.0 - fx) + at(u0 + 1.0, v0) * fx;
        let bottom = at(u0, v0 + 1.0) * (1.0 - fx) + at(u0 + 1.0, v0 + 1.0) * fx;
        top * (1.0 - fy) + bottom * fy
    }

    /// The two rows a sample at height `y` reads, picked once for a whole
    /// row of samples: what [`sample_at`](Self::sample_at) works out
    /// again for every one of them, along with four bounds checks, when
    /// a block standing square on the page samples one row of the raster
    /// pair across a whole row of the window. The same arithmetic in the
    /// same order, so a sample read through these is the sample read
    /// directly, to the bit (`a_row_of_samples_is_the_samples`).
    pub fn rows_at(&self, y: f32) -> RasterRows<'_> {
        let v = y - 0.5;
        let v0 = v.floor();
        let w = self.width as usize;
        // `sample` reads nothing below the top or past the bottom, and
        // takes a NaN's row as the first, which `as` does too.
        let row = |j: f32| -> &[f32] {
            if j < 0.0 || j >= self.height as f32 {
                &[]
            } else {
                let j = j as usize;
                &self.coverage[j * w..(j + 1) * w]
            }
        };
        RasterRows {
            top: row(v0),
            bottom: row(v0 + 1.0),
            fy: v - v0,
        }
    }

    /// Which of `colors` inked the pixel `x, y` falls in, or nothing when
    /// the block is all one colour. Nearest rather than mixed: a colour
    /// is a choice, not a quantity, and blending two of them across the
    /// pixel where a red word meets a black one would put a colour on
    /// the page that nothing asked for.
    pub fn tint_at(&self, x: f32, y: f32) -> Option<usize> {
        if self.tint.is_empty() {
            return None;
        }
        let (i, j) = (x.floor(), y.floor());
        if i < 0.0 || j < 0.0 || i >= self.width as f32 || j >= self.height as f32 {
            return None;
        }
        let at = |x: u32, y: u32| (y * self.width + x) as usize;
        let (i, j) = (i as u32, j as u32);
        if self.coverage[at(i, j)] > 0.0 {
            return Some(self.tint[at(i, j)] as usize);
        }
        // No ink there, but some was read beside it, as turned text's edge
        // is: whose that is, and not the first colour's, which put specks
        // of the block's own round every coloured word.
        let near = (j.saturating_sub(1)..=(j + 1).min(self.height - 1))
            .flat_map(|y| {
                (i.saturating_sub(1)..=(i + 1).min(self.width - 1)).map(move |x| at(x, y))
            })
            .max_by(|a, b| self.coverage[*a].total_cmp(&self.coverage[*b]))?;
        Some(self.tint[near] as usize)
    }
}

/// Two rows of a raster and where between them a row of samples falls
/// (`TextRaster::rows_at`).
pub struct RasterRows<'a> {
    top: &'a [f32],
    bottom: &'a [f32],
    fy: f32,
}

impl RasterRows<'_> {
    /// [`TextRaster::sample_at`] at `x` on these rows.
    #[inline]
    pub fn sample_at(&self, x: f32) -> f32 {
        let u = x - 0.5;
        let u0 = u.floor();
        let fx = u - u0;
        let at = |row: &[f32], i: f32| {
            if i < 0.0 {
                0.0
            } else {
                row.get(i as usize).copied().unwrap_or(0.0)
            }
        };
        let top = at(self.top, u0) * (1.0 - fx) + at(self.top, u0 + 1.0) * fx;
        let bottom = at(self.bottom, u0) * (1.0 - fx) + at(self.bottom, u0 + 1.0) * fx;
        top * (1.0 - self.fy) + bottom * self.fy
    }
}

/// A block as it is set, for an exporter that places text itself: each
/// line as the wrapping left it, with its shaped width; where the first
/// baseline sits below the block's top and how far each next one is
/// below it; the block's size, the width lines are aligned within and
/// where that starts (a synthesized lean takes room on the left); and the
/// em size the face is scaled to — all in document pixels.
pub struct SetLine {
    pub text: String,
    /// Where the line starts in the block's own text, so an exporter can
    /// ask which style runs govern it.
    pub at: usize,
    /// The width the line shaped to.
    pub width: f32,
    /// What a justified line puts after each of its spaces — SVG's
    /// `word-spacing` — and nothing on any other line.
    pub gap: f32,
    /// Where the line's top sits below the block's: its line steps and
    /// the paragraph spacing before it.
    pub top: f32,
    /// How far below its top the line's baseline sits: the tallest
    /// ascent among the sizes set on it.
    pub ascent: f32,
    /// Where the line starts: the x its first glyph's origin lands on,
    /// given the alignment, a lean's room and a list's indent.
    pub x: f32,
    /// Where in a line read left to right its writing turns to a script
    /// that is shaped by rules of its own, or from one, and to italic or
    /// from it: the byte, and the x its first glyph's origin lands on.
    pub turns: Vec<(usize, f32)>,
    /// A list item's first line's marker.
    pub marker: Option<SetMarker>,
    /// Whether the line's paragraph reads right to left — its first
    /// strong letter is Hebrew or Arabic — which is how the line's mixed
    /// stretches are ordered (`in_reading_order_in`), and what a reader of
    /// an exported line has to be told to order them the same.
    pub rtl: bool,
    /// Whether the line ends with a hyphen that is not in its text: a word
    /// of it goes on in the next.
    pub hyphen: bool,
}

/// A list item's marker as an exporter writes it: what it says, the x it
/// starts at on its item's first baseline, and the style run whose look
/// it takes — the one where its paragraph begins.
pub struct SetMarker {
    pub text: String,
    pub x: f32,
    pub run: Option<usize>,
}

pub struct SetBlock {
    pub lines: Vec<SetLine>,
    pub width: f32,
    pub height: f32,
    pub ascent: f32,
    pub step: f32,
    pub inset: f32,
    pub inner: f32,
    pub em: f32,
}

/// The em a block's face is really scaled to at its size: `size` is the
/// ascent-to-descent height, and the em is what a font size means
/// everywhere else — an SVG's `font-size`, a PDF's `Tf`.
pub fn em_of(spec: &TextSpec) -> f32 {
    let fonts = fonts_for(spec);
    spec.size.max(0.1) * fonts.font.units_per_em().unwrap_or(1000.0) / fonts.font.height_unscaled()
}

/// Where across a block, in its own space, it is held as its words change:
/// the middle of one set to the middle, the right edge of one set to the
/// right. None for one held at its left, as every other is, for one with a
/// width of its own to be set in, and for one along a path.
pub fn held_at(spec: &TextSpec) -> Option<f32> {
    if spec.width > 0.0 || spec.along.is_some() {
        return None;
    }
    let share = match spec.align {
        chitrakar_doc::TextAlign::Center => 0.5,
        chitrakar_doc::TextAlign::Right => 1.0,
        _ => return None,
    };
    let l = layout(spec, 1.0);
    let at = l.room.0 + (l.width - l.room.0 - l.room.1) * share;
    at.is_finite().then_some(at)
}

/// The em a face is set at for each unit of a text's size (`em_of`): what a
/// size typed in points is divided by.
pub fn em_share(font: &str, bold: bool, italic: bool) -> f32 {
    let black = AuthoredColor::Srgb {
        r: 0.0,
        g: 0.0,
        b: 0.0,
        a: 1.0,
    };
    let mut spec = TextSpec::new("", 100.0, black);
    spec.font = font.to_string();
    (spec.bold, spec.italic) = (bold, italic);
    let share = em_of(&spec) / 100.0;
    if share.is_finite() && share > 0.0 {
        share
    } else {
        1.0
    }
}

/// What a block's own words are set in, for the box typed in over them: the
/// face drawn from and the block's own, by the names they are registered
/// under, the em, and whether the letters are leaned and thickened here.
pub struct WordsFace {
    pub face: String,
    pub own: String,
    pub em: f32,
    pub lean: bool,
    /// How much wider each letter stands for being thickened here, which a
    /// browser's own does not: none where the face is bold itself.
    pub wider: f32,
    /// From one baseline to the next, a face's own gap between lines in it.
    pub step: f32,
    /// The room its leaned letters have at its left and its right, which is in
    /// the block's width and is no part of its lines.
    pub room: (f32, f32),
}

pub fn words_face(spec: &TextSpec) -> WordsFace {
    let set = setting(spec);
    let font = set.fonts.font.as_scaled(spec.size.max(0.1));
    WordsFace {
        face: face_name(spec),
        own: own_face_name(spec),
        em: em_of(spec),
        lean: set.lean,
        wider: smear(spec, 1.0),
        step: line_step(&font, spec),
        room: lean_room(spec, &font),
    }
}

/// [`SetLine::turns`]. None in a line with anything read right to left in
/// it, whose places on the page are not in the order it is written.
fn script_turns(spec: &TextSpec, l: &Layout, line_no: usize) -> Vec<(usize, f32)> {
    use unicode_script::{Script, UnicodeScript};
    let (line, _) = &l.lines[line_no];
    if !line.is_ascii() && unicode_bidi::BidiInfo::new(line, None).has_rtl() {
        return Vec::new();
    }
    // The page leans a face's own letters, and shapes across the edge of
    // an italic word as one: "Yes, *T*omato" keeps its kerning. To a reader
    // the italic is another face, which it does not kern across, and the
    // rest of the line stood several pixels out of its place, off its own
    // underline.
    let leans = |run: Option<usize>| spec.styling_under(run.map(|i| &spec.runs[i])).italic;
    let mut at: Vec<usize> = pieces_in(spec, l.lines[line_no].1, line.len())
        .windows(2)
        .filter(|w| leans(w[0].2) != leans(w[1].2))
        .map(|w| w[1].0)
        .collect();
    // And where a tab carries it to the next column.
    if line.contains('\t') && tab_stops(line, l.lines[line_no].1, spec, 1.0).is_some() {
        at.extend(
            line.char_indices()
                .filter(|(_, c)| *c == '\t')
                .map(|(i, _)| i + 1)
                .filter(|i| line[*i..].chars().next().is_some_and(|c| c != '\t')),
        );
    }
    let runs = script_runs(line);
    let own_rules = |(a, b): &(usize, usize)| {
        line[*a..*b].chars().any(|c| {
            !matches!(
                c.script(),
                Script::Common
                    | Script::Inherited
                    | Script::Unknown
                    | Script::Latin
                    | Script::Greek
                    | Script::Cyrillic
                    | Script::Armenian
                    | Script::Georgian
                    | Script::Han
                    | Script::Hiragana
                    | Script::Katakana
                    | Script::Bopomofo
            )
        })
    };
    if runs.len() > 1 {
        at.extend(
            runs.windows(2)
                .filter(|w| own_rules(&w[0]) || own_rules(&w[1]))
                .map(|w| w[1].0),
        );
    }
    if at.is_empty() {
        return Vec::new();
    }
    at.sort_unstable();
    at.dedup();
    let (glyphs, start, _) = set_line(spec, l, line_no, 1.0);
    at.into_iter()
        .filter_map(|at| {
            glyphs
                .iter()
                .find(|g| !g.marker && g.cluster == at)
                .map(|g| (at, start + g.x))
        })
        .collect()
}

pub fn set(spec: &TextSpec) -> SetBlock {
    let l = layout(spec, 1.0);
    let fonts = fonts_for(spec);
    let px = spec.size.max(0.1);
    let font = fonts.font.as_scaled(px);
    SetBlock {
        inner: l.width - l.room.0 - l.room.1,
        inset: l.room.0,
        lines: (0..l.lines.len())
            .map(|k| SetLine {
                text: l.lines[k].0.clone(),
                at: l.lines[k].1,
                width: l.widths[k],
                gap: word_gap(spec, &l, k),
                top: l.tops[k],
                ascent: l.ascents[k],
                x: line_start(spec, &l, k),
                turns: script_turns(spec, &l, k),
                marker: l.marks[k].as_ref().map(|m| SetMarker {
                    text: m.text.clone(),
                    x: line_start(spec, &l, k) - m.width - list_gap(spec, 1.0),
                    run: m.glyphs.first().and_then(|g| g.run),
                }),
                rtl: paragraph_reads_leftward(spec, l.lines[k].1, &l.lines[k].0),
                hyphen: hyphened(spec, &l.lines[k].0, l.lines[k].1),
            })
            .collect(),
        width: l.width,
        height: l.height,
        ascent: font.ascent(),
        step: line_step(&font, spec),
        // `size` is the ascent-to-descent height; the em is what a font
        // size means everywhere else.
        em: px * fonts.font.units_per_em().unwrap_or(1000.0) / fonts.font.height_unscaled(),
    }
}

/// Natural (untransformed) size of a text block in document pixels.
pub fn measure(spec: &TextSpec) -> (f32, f32) {
    measure_at(spec, 1.0)
}

/// The same, for a block rasterized at `scale`. Metrics are linear in the
/// font size, so this is the natural measure times the scale — but taken
/// from the scaled font, so it agrees with the raster to the pixel.
fn measure_at(spec: &TextSpec, scale: f32) -> (f32, f32) {
    let l = layout(spec, scale);
    (l.width, l.height)
}

/// A block set in lines: the lines themselves, each one's shaped width,
/// and the block's size. Computed once and used by measure and raster
/// alike, so a rasterize does not shape everything twice over.
struct Layout {
    /// Each line as the wrapping left it, with where it starts in the
    /// block's own text — which is what says who styles it.
    lines: Vec<(String, usize)>,
    widths: Vec<f32>,
    /// Where each line's top sits, in raster pixels: a line step after
    /// the one before, and a paragraph's spacing more after the last line
    /// of a paragraph.
    tops: Vec<f32>,
    /// How far below its top each line's baseline sits: the tallest ascent
    /// among the sizes set on it.
    ascents: Vec<f32>,
    width: f32,
    /// The width it was told to wrap at, or nought.
    wrap: f32,
    height: f32,
    /// Room a synthesized lean takes inside `width`, left and right of
    /// the lines: where the first glyph's origin sits, and what the block
    /// holds past the last one's.
    room: (f32, f32),
    /// How far each line is set in, past its markers: those of a list's
    /// items, all as far; nothing for a line that is in none.
    indents: Vec<f32>,
    /// How each line is set across the block: as its paragraph is.
    aligns: Vec<chitrakar_doc::TextAlign>,
    /// The marker each line starts with: a list item's first line has its
    /// item's, every other line none.
    marks: Vec<Option<Mark>>,
}

/// The last few blocks laid out, by all that says how: a letter typed has its
/// block asked for its size, its raster, its boxes and its carets, and each
/// laid all its lines out afresh, ten times over a key.
fn layout(spec: &TextSpec, scale: f32) -> std::rc::Rc<Layout> {
    type Kept = (TextSpec, u32, u64, std::rc::Rc<Layout>);
    const MOST: usize = 4;
    thread_local! {
        static KEPT: std::cell::RefCell<Vec<Kept>> = const { std::cell::RefCell::new(Vec::new()) };
    }
    let changed = faces_changed();
    let found = KEPT.with(|k| {
        let mut k = k.borrow_mut();
        let at = k.iter().position(|(s, by, faces, _)| {
            *by == scale.to_bits() && *faces == changed && s == spec
        })?;
        let one = k.remove(at);
        let l = one.3.clone();
        k.push(one);
        Some(l)
    });
    if let Some(l) = found {
        return l;
    }
    let l = std::rc::Rc::new(laid_out(spec, scale));
    // (A few words are laid out as soon as looked for, and would put the
    // long blocks out of it.)
    if spec.text.len() > 200 {
        KEPT.with(|k| {
            let mut k = k.borrow_mut();
            if k.len() >= MOST {
                k.remove(0);
            }
            k.push((spec.clone(), scale.to_bits(), changed, l.clone()));
        });
    }
    l
}

fn laid_out(spec: &TextSpec, scale: f32) -> Layout {
    let _held = hold_pieces(spec);
    let font = fonts_for(spec).font.as_scaled(spec.size.max(0.1) * scale);
    let step = line_step(&font, spec);
    let (paragraph_marks, indent) = list_marks(spec, scale);
    let lines = lines_of(spec, scale);
    let widths: Vec<f32> = lines
        .iter()
        .map(|(l, at)| {
            let w = line_width(l, *at, spec, scale);
            w + hyphen_set(spec, l, *at, scale).map_or(0.0, |(_, wide)| wide)
        })
        .collect();
    let lists = spec.paragraph_lists();
    let indents: Vec<f32> = lines
        .iter()
        .map(|(_, at)| {
            let paragraph = match lists.len() {
                1 => 0,
                _ => spec.text.as_bytes()[..*at]
                    .iter()
                    .filter(|b| **b == b'\n')
                    .count(),
            };
            match lists.get(paragraph) {
                Some(chitrakar_doc::TextList::None) | None => 0.0,
                Some(_) => indent,
            }
        })
        .collect();
    let widest = widths
        .iter()
        .zip(&indents)
        .map(|(w, i)| w + i)
        .fold(0f32, f32::max);
    // A wrapping block is as wide as it was told to be, so its right edge
    // holds still while the words inside it change; only a word too long
    // to fit pushes past that.
    let width = if spec.width > 0.0 {
        widest.max(spec.width * scale)
    } else {
        widest
    };
    // A paragraph's marker goes on its first line, which is the one that
    // starts where the paragraph does.
    let marks = lines
        .iter()
        .map(|(_, at)| {
            let starts = *at == 0 || spec.text.as_bytes().get(at - 1) == Some(&b'\n');
            if !starts {
                return None;
            }
            let paragraph = spec.text[..*at].bytes().filter(|b| *b == b'\n').count();
            paragraph_marks.get(paragraph).cloned().flatten()
        })
        .collect();
    let room = lean_room(spec, &font);
    let gap = spec.paragraph_gap() * spec.size.max(0.1) * scale;
    let mut tops = Vec::with_capacity(lines.len());
    let mut ascents = Vec::with_capacity(lines.len());
    let mut y = 0f32;
    let mut last = step;
    for (line, at) in &lines {
        let (ascent, line_step) = line_metrics(spec, line, *at, scale);
        tops.push(y);
        ascents.push(ascent);
        y += line_step;
        last = line_step;
        if gap > 0.0 && ends_paragraph(spec, line, *at) && at + line.len() < spec.text.len() {
            y += gap;
        }
    }
    // (Of a line that goes on the paragraph before, what that is.)
    let mut aligns: Vec<chitrakar_doc::TextAlign> = Vec::with_capacity(lines.len());
    for (_, at) in &lines {
        let begins = *at == 0 || spec.text.as_bytes()[at - 1] == b'\n';
        aligns.push(match aligns.last() {
            Some(last) if !begins => *last,
            _ => spec.align_at(*at),
        });
    }
    Layout {
        height: tops.last().map_or(step, |t| t + last).max(1.0),
        tops,
        ascents,
        lines,
        widths,
        width: (width + room.0 + room.1).max(1.0),
        wrap: spec.width.max(0.0) * scale,
        room,
        indents,
        aligns,
        marks,
    }
}

/// The lines the block is set in: each paragraph (a run between newlines)
/// wrapped to the block's width when it has one, greedily, at spaces.
///
/// Each word is shaped once and the break decided from the words' widths
/// plus a space's, which ignores kerning across a space — a fraction of a
/// pixel, and only for the decision; the line is then shaped whole, so the
/// kerning that shows is the font's. Lines are cut out of the paragraph as
/// it was typed, so a run of spaces stays a run of spaces, an indent stays
/// an indent, and only the single space at a cut is dropped.
fn lines_of(spec: &TextSpec, scale: f32) -> Vec<(String, usize)> {
    // A list's lines are set in past its markers, so they wrap that much
    // sooner.
    let indent = if spec.has_list() {
        list_marks(spec, scale).1
    } else {
        0.0
    };
    let lists = spec.paragraph_lists();
    // The tracking after the letter at a byte: of the run it is in, where any
    // is spaced or sized by itself.
    let uneven = spec
        .runs
        .iter()
        .any(|r| r.letter_spacing.is_some() || r.size.is_some());
    let even = tracking(spec, scale);
    let track_at = |at: usize| {
        if !uneven {
            return even;
        }
        let run = pieces_in(spec, at.min(spec.text.len().saturating_sub(1)), 1)
            .first()
            .and_then(|p| p.2);
        track_of(spec, run, scale)
    };
    let mut out = Vec::new();
    let mut para_at = 0usize; // where the paragraph begins in the block
    for (paragraph, list) in spec.text.split('\n').zip(lists) {
        let indent = match list {
            chitrakar_doc::TextList::None => 0.0,
            _ => indent,
        };
        let limit = if spec.width > 0.0 {
            (spec.width * scale - indent).max(1.0)
        } else {
            0.0
        };
        if limit <= 0.0 {
            out.push((paragraph.to_string(), para_at));
            para_at += paragraph.len() + 1;
            continue;
        }
        let mut start = 0usize; // where the current line begins, in bytes
        let mut used = 0f32; // its width so far
        let mut first = true;
        let mut pos = 0usize; // where the current word begins
        let way = Some(ParagraphWay::of(paragraph));
        // How many lines one after another have ended in a hyphen: no more
        // than three do, as no typesetter leaves a ladder of them.
        let mut ladder = 0;
        for word in paragraph.split(' ') {
            let w = shape_line_in(word, para_at + pos, spec, scale, way).1;
            // A space is measured where it stands, since the styling
            // there is what sets its width.
            let space = if pos == 0 {
                0.0
            } else {
                shape_line_in(" ", para_at + pos - 1, spec, scale, way).1
            };
            // Tracking follows every letter but a line's last, so a word
            // and the space before it bring their own after the line's
            // last letter and after the space: measured without it, a
            // tracked paragraph wrapped past its width and was right- and
            // centre-aligned against the wider block.
            let (before, after) = if pos == 0 {
                (0.0, 0.0)
            } else {
                let space = para_at + pos - 1;
                (track_at(space.saturating_sub(1)), track_at(space))
            };
            let joined = space
                + if word.is_empty() {
                    before
                } else {
                    w + before + after
                };
            let end = pos + word.len();
            let width = |from: usize, to: usize| {
                shape_line_in(&paragraph[from..to], para_at + from, spec, scale, way).1
            };
            // Where a line may end inside this word: between letters,
            // beside a Chinese, Japanese or Korean character, as a browser
            // breaks them, and not where their punctuation forbids it.
            // Or where its language breaks it.
            let broken = std::cell::OnceCell::new();
            let breaks_at = |i: usize| {
                i > pos
                    && !spec.hyphens.is_empty()
                    && broken
                        .get_or_init(|| crate::hyphens::places(word, &spec.hyphens))
                        .contains(&(i - pos))
            };
            let may_ladder = std::cell::Cell::new(ladder < 3);
            let cut_at = |i: usize| {
                may_end_between(&paragraph[..i], &paragraph[i..])
                    || (may_ladder.get() && breaks_at(i))
            };
            // What a hyphen takes, where one is shown at that place.
            let hyphen = |i: usize| {
                let Some((last, c)) = paragraph[..i].char_indices().next_back() else {
                    return 0.0;
                };
                if c == '\u{AD}' || breaks_at(i) {
                    hyphen_after(spec, para_at + last, scale).1
                } else {
                    0.0
                }
            };
            // How much of the word from `from` goes in `room`: all of it,
            // or up to the furthest place it may end that fits, read off
            // a stretch of the word about twice as long as fits rather
            // than the whole rest of it — measured to its end at every
            // line, a paragraph of ten thousand characters took seconds.
            let fill = |from: usize, room: f32| -> Fill {
                let mut n = 16usize;
                let to = loop {
                    let to = paragraph[from..end]
                        .char_indices()
                        .nth(n)
                        .map_or(end, |(i, _)| from + i);
                    let wide = width(from, to) > room;
                    if !wide && to == end {
                        return Fill::All;
                    }
                    if wide || to == end {
                        break to;
                    }
                    n *= 2;
                };
                let mut cuts: Vec<usize> = paragraph[from..to]
                    .char_indices()
                    .skip(1)
                    .map(|(i, _)| from + i)
                    .chain((to < end).then_some(to))
                    .filter(|&i| cut_at(i))
                    .collect();
                if cuts.is_empty() {
                    // None in reach: the first there is, past it, for a
                    // line that has to hold at least one piece.
                    cuts.extend(
                        paragraph[to..end]
                            .char_indices()
                            .skip(1)
                            .map(|(i, _)| to + i)
                            .find(|&i| cut_at(i)),
                    );
                    return cuts.first().map_or(Fill::Nowhere, |&c| Fill::Over(c));
                }
                // The furthest that fits, found by halving.
                let (mut lo, mut hi) = (0usize, cuts.len());
                while lo < hi {
                    let mid = (lo + hi).div_ceil(2);
                    // A space it may end at hangs past the edge, as the
                    // plain one does: counted, a line that just fit up to
                    // its tab was cut a word short.
                    let cut = cuts[mid - 1];
                    if width(from, hung(paragraph, cut).max(from)) + hyphen(cut) <= room {
                        lo = mid;
                    } else {
                        hi = mid - 1;
                    }
                }
                if lo == 0 {
                    Fill::Over(cuts[0])
                } else {
                    Fill::At(cuts[lo - 1])
                }
            };
            if first {
                used = w;
                first = false;
            } else if word.is_empty() {
                // A second space after the first — two after a full stop —
                // hangs on the line it follows, as a browser's does, and is
                // never where a line ends: broken there, the next line
                // began with a space, indented, and a line cut just after
                // one kept it on its end, which justify and right-set
                // lines counted as width.
                used += joined;
            } else if used + joined <= limit {
                used += joined;
            } else {
                // A word with places to end a line in it fills what is
                // left of this one first, as a browser's does: "Hello"
                // and then a run of Chinese left the rest of the line
                // empty.
                let room = limit - used - space - before - after;
                // (Not at a tab: a price goes down with the last word of its
                // dish, and not by itself to the start of a line.)
                let held = word.contains('\t') && w <= limit;
                match (room > 0.0 && !held).then(|| fill(pos, room)) {
                    Some(Fill::At(c)) => {
                        out.push((
                            paragraph[start..hung(paragraph, c)].to_string(),
                            para_at + start,
                        ));
                        ladder = if breaks_at(c) { ladder + 1 } else { 0 };
                        start = c;
                    }
                    _ => {
                        ladder = 0;
                        // Without the spaces it ended on: they hang.
                        let line = paragraph[start..pos - 1].trim_end_matches(' ');
                        out.push((line.to_string(), para_at + start));
                        start = pos;
                    }
                }
                used = width(start, end);
            }
            // A word wider than the line on a line of its own is broken
            // where it fills it: written without spaces, a paragraph of
            // Chinese was one word, and ran off the block as a single
            // line however narrow it was. A long Latin word still runs
            // past the edge, as it does in a browser.
            if start >= pos && used > limit {
                may_ladder.set(true);
                loop {
                    match fill(start, limit) {
                        Fill::All | Fill::Nowhere => break,
                        // At least one piece a line, however narrow.
                        Fill::At(c) | Fill::Over(c) => {
                            out.push((
                                paragraph[start..hung(paragraph, c)].to_string(),
                                para_at + start,
                            ));
                            start = c;
                        }
                    }
                }
                used = width(start, end);
            }
            pos += word.len() + 1;
        }
        out.push((paragraph[start..].to_string(), para_at + start));
        para_at += paragraph.len() + 1;
    }
    out
}

/// How much of a word goes on a line (`lines_of`).
/// A space a line may end after that is not the plain one the paragraph
/// is split at: the typographer's spaces (en, em, thin, hair and the
/// rest, but not the figure space, which keeps numbers together), the
/// ideographic space, a tab and the zero-width space.
fn breaking_space(c: char) -> bool {
    matches!(c,
        '\t' | '\u{1680}' | '\u{2000}'..='\u{2006}' | '\u{2008}'..='\u{200B}'
        | '\u{205F}' | '\u{3000}')
}

/// Whether a line may end between `before` and `after` with no plain space
/// there: beside Chinese, Japanese or Korean, or as [`breaks_between`]
/// says, and nowhere their punctuation, a mark or a space forbids it.
fn may_end_between(before: &str, after: &str) -> bool {
    let (Some(last), Some(next)) = (before.chars().next_back(), after.chars().next()) else {
        return false;
    };
    // Beside Chinese, Japanese or Korean, but for the signs that hold to
    // what stands before or after them there as anywhere: a hyphen or a
    // slash after it, and a quotation mark, unless it opens or closes words
    // of the same writing (他说“你好”吗).
    let opens = "“‘«‹".contains(next) && after.chars().nth(1).is_some_and(ideographic);
    let closes = "”’»›".contains(last) && before.chars().rev().nth(1).is_some_and(ideographic);
    let beside = (ideographic(last) || ideographic(next))
        && !(ideographic(last) && "-/\u{2010}".contains(next))
        && (!quotes(next) || opens)
        && (!quotes(last) || closes);
    // (A space hangs on the line it follows, the ideographic one too.)
    (beside || breaks_between(before, after))
        && !breaking_space(next)
        && may_break_before(before, after)
        && !no_line_start(next)
        && !no_line_end(last)
}

/// Whether a line may end between `before` and `after` other than at a
/// plain space or beside Chinese, Japanese or Korean, where a browser ends
/// one: after another kind of space, after a soft hyphen, a hyphen, a dash,
/// an ellipsis or a question mark ("mother-in-law", "words—joined",
/// "wait…what"), before an em dash, and beside an emoji. The box typed in
/// over a block breaks its lines so, and where the page broke them
/// otherwise its caret stood in another word than the one it seemed to.
/// (Measured of Chromium, sign by sign.)
fn breaks_between(before: &str, after: &str) -> bool {
    let (Some(last), Some(next)) = (before.chars().next_back(), after.chars().next()) else {
        return false;
    };
    if breaking_space(last) && !breaking_space(next) && next != ' ' {
        return true;
    }
    if last == '\u{00AD}' {
        return next.is_alphanumeric();
    }
    if last == ' ' || next == ' ' {
        return false;
    }
    if last.is_ascii() && next.is_ascii() {
        return match last {
            // Not before a figure where it may be a minus ("-5"), which it
            // is not after a letter or another figure ("555-1234").
            '-' if next.is_ascii_digit() => {
                let prev = before.chars().rev().nth(1);
                prev.is_some_and(|c| c.is_ascii_alphanumeric())
            }
            '-' => !"!$),./:;?]}".contains(next),
            '?' => !"!\"'),./:;?]}".contains(next),
            '(' | '<' | '[' | '{' | '$' | '\'' | '/' | '@' | '^' | '_' | '`' => false,
            _ => !last.is_ascii_alphanumeric() && "(<[{".contains(next),
        };
    }
    // What no line begins with, whatever stands before it.
    let held = quotes(next)
        || no_line_start(next)
        || "-/–\u{2010}\u{2011}\u{00A0}\u{202F}\u{2007}\u{00AD}\u{2060}\u{FEFF}".contains(next);
    if held || quotes(last) || no_line_end(last) {
        return false;
    }
    if next == '\u{2014}' {
        return last != '\u{2014}';
    }
    // The letter or picture a mark, a selector or a skin tone sits on.
    let drawn = before.chars().rev().find(|c| !joins_the_last(*c));
    let flag = |c: char| matches!(c, '\u{1F1E6}'..='\u{1F1FF}');
    if flag(next) && drawn.is_some_and(flag) {
        // A flag is two of these: between flags, and not inside one.
        return before.chars().rev().take_while(|c| flag(*c)).count() % 2 == 0;
    }
    if emoji(next) {
        return !"$+€№".contains(last);
    }
    if drawn.is_some_and(emoji) {
        return next != '′';
    }
    match last {
        // (A hyphen that begins a word is the word's: "-ér".)
        '\u{2010}' | '-' => before
            .chars()
            .rev()
            .nth(1)
            .is_some_and(|c| c != ' ' && !breaking_space(c)),
        '\u{2013}' | '\u{2014}' | '…' | '?' | '!' => true,
        // (Hebrew is written on after a slash.)
        '/' => !matches!(next, '\u{0590}'..='\u{05FF}'),
        _ => false,
    }
}

/// A quotation mark, which stays with the word it stands against.
fn quotes(c: char) -> bool {
    "\"'“”‘’«»‹›„‚".contains(c)
}

/// The pictures a line may end on either side of, as a browser takes them:
/// the emoji, and the few signs among the older symbols that go with them.
fn emoji(c: char) -> bool {
    matches!(c,
        '\u{231A}'..='\u{231B}'
        | '\u{23F0}'..='\u{23F3}'
        | '\u{2600}'..='\u{2603}'
        | '\u{2614}'..='\u{2615}'
        | '\u{2618}'
        | '\u{261A}'..='\u{261F}'
        | '\u{2639}'..='\u{263B}'
        | '\u{2668}'
        | '\u{267F}'
        | '\u{26BD}'..='\u{26C8}'
        | '\u{26CD}'
        | '\u{26CF}'..='\u{26D1}'
        | '\u{26D3}'..='\u{26D4}'
        | '\u{26D8}'..='\u{26D9}'
        | '\u{26DC}'
        | '\u{26DF}'..='\u{26E1}'
        | '\u{26EA}'
        | '\u{26F1}'..='\u{26F5}'
        | '\u{26F7}'..='\u{26FA}'
        | '\u{26FD}'..='\u{2704}'
        | '\u{2708}'..='\u{270D}'
        | '\u{2764}'
        | '\u{1F000}'..='\u{1F0FF}'
        | '\u{1F1AE}'..='\u{1F39B}'
        | '\u{1F39E}'..='\u{1F3B4}'
        | '\u{1F3B7}'..='\u{1F3BB}'
        | '\u{1F3BD}'..='\u{1F49F}'
        | '\u{1F4A1}'
        | '\u{1F4A3}'
        | '\u{1F4A5}'..='\u{1F4AE}'
        | '\u{1F4B0}'
        | '\u{1F4B3}'..='\u{1F4FF}'
        | '\u{1F507}'..='\u{1F516}'
        | '\u{1F525}'..='\u{1F531}'
        | '\u{1F54A}'..='\u{1F5D3}'
        | '\u{1F5DC}'..='\u{1F5F3}'
        | '\u{1F5FA}'..='\u{1F64F}'
        | '\u{1F680}'..='\u{1F6FF}'
        | '\u{1F774}'..='\u{1F776}'
        | '\u{1F77B}'..='\u{1F77F}'
        | '\u{1F7D5}'..='\u{1F7FF}'
        | '\u{1F90C}'..='\u{1F9FF}'
        | '\u{1FA58}'..='\u{1FAFF}')
}

/// Where a line cut at `c` ends: before the one space it was cut after,
/// as at a plain space, so a right-set or centred line is not pushed in
/// by an en space hanging at its end.
fn hung(paragraph: &str, c: usize) -> usize {
    match paragraph[..c].chars().next_back() {
        Some(ch) if breaking_space(ch) => c - ch.len_utf8(),
        _ => c,
    }
}

enum Fill {
    /// All of what is left of it.
    All,
    /// Up to this place, the furthest it may end that fits.
    At(usize),
    /// Not even its first piece fits; this is where that piece ends.
    Over(usize),
    /// It has nowhere to end inside it.
    Nowhere,
}

/// Punctuation a line does not begin with in Chinese or Japanese: the
/// closing brackets and stops (kinsoku shori), which a browser keeps on
/// the line before.
fn no_line_start(c: char) -> bool {
    matches!(
        c,
        '、' | '。'
            | '，'
            | '．'
            | '・'
            | '：'
            | '；'
            | '？'
            | '！'
            | '‼'
            | '⁇'
            | '⁈'
            | '⁉'
            | '」'
            | '』'
            | '）'
            | '】'
            | '〕'
            | '〉'
            | '》'
            | '〙'
            | '〗'
            | '〟'
            | '］'
            | '｝'
            | '｠'
            | '｣'
            | '’'
            | '”'
            | '〜'
            | '゠'
            // The marks that say the last again, and the half-width ones
            // for a sound, a comma and a stop.
            | '々'
            | '〻'
            | 'ゝ'
            | 'ゞ'
            | 'ヽ'
            | 'ヾ'
            | '\u{FF9E}'
            | '\u{FF9F}'
            | '\u{FF61}'
            | '\u{FF64}'
            | '…'
            | '‥'
            | '!'
            | '?'
            | ','
            | '.'
            | ')'
            | ']'
            | '}'
            | ':'
            | ';'
            | '%'
            | '％'
            | '°'
            | '℃'
    )
}

/// Punctuation a line does not end with: the opening brackets, which a
/// browser carries over to the line after with what they open.
fn no_line_end(c: char) -> bool {
    matches!(
        c,
        '「' | '『'
            | '（'
            | '【'
            | '〔'
            | '〈'
            | '《'
            | '〘'
            | '〖'
            | '〝'
            | '［'
            | '｛'
            | '｟'
            | '｢'
            | '￥'
            | '＄'
            | '￡'
            | '‘'
            | '“'
            | '('
            | '['
            | '{'
    )
}

/// Whether a character is one a line may break beside with no space:
/// Chinese, Japanese and Korean ideographs, kana and their punctuation.
fn ideographic(c: char) -> bool {
    matches!(c,
        '\u{2E80}'..='\u{2FDF}'
        | '\u{3000}'..='\u{303F}'
        | '\u{3040}'..='\u{30FF}'
        | '\u{3100}'..='\u{31BF}'
        | '\u{31F0}'..='\u{31FF}'
        | '\u{3400}'..='\u{4DBF}'
        | '\u{4E00}'..='\u{9FFF}'
        | '\u{AC00}'..='\u{D7AF}'
        | '\u{F900}'..='\u{FAFF}'
        | '\u{FF00}'..='\u{FFEF}'
        | '\u{20000}'..='\u{3FFFF}')
}

/// A mark that sits on the letter before it, a variation selector, a skin
/// tone or a joiner.
fn joins_the_last(c: char) -> bool {
    matches!(c,
        '\u{0300}'..='\u{036F}'
        | '\u{0483}'..='\u{0489}'
        | '\u{0591}'..='\u{05BD}'
        | '\u{0610}'..='\u{061A}'
        | '\u{064B}'..='\u{065F}'
        | '\u{0E31}'
        | '\u{0E34}'..='\u{0E3A}'
        | '\u{0E47}'..='\u{0E4E}'
        | '\u{0900}'..='\u{0903}'
        | '\u{093A}'..='\u{094F}'
        | '\u{1AB0}'..='\u{1AFF}'
        | '\u{1DC0}'..='\u{1DFF}'
        | '\u{200C}'..='\u{200D}'
        | '\u{20D0}'..='\u{20FF}'
        | '\u{3099}'..='\u{309A}'
        | '\u{FE00}'..='\u{FE0F}'
        | '\u{FE20}'..='\u{FE2F}'
        | '\u{1F3FB}'..='\u{1F3FF}'
        | '\u{E0020}'..='\u{E007F}'
        | '\u{E0100}'..='\u{E01EF}')
}

/// Whether a line may end between `before` and `after` inside a word:
/// not before a mark that sits on the letter before it, a variation
/// selector, a skin tone or a joiner, and not after a joiner.
fn may_break_before(before: &str, after: &str) -> bool {
    let joins = joins_the_last;
    let next = after.chars().next();
    let last = before.chars().next_back();
    !(next.is_some_and(joins) || last == Some('\u{200D}'))
}

/// Baseline-to-baseline distance: the font's own line height, scaled by
/// whatever the block asks for.
fn line_step(font: &impl ScaleFont<&'static FontRef<'static>>, spec: &TextSpec) -> f32 {
    (font.ascent() - font.descent() + font.line_gap()) * spec.line_scale()
}

/// Tracking in raster pixels. Quoted in ems, so it follows the size.
fn tracking(spec: &TextSpec, scale: f32) -> f32 {
    spec.letter_spacing * spec.size.max(0.1) * scale
}

/// The same of what one of the block's runs sets, or the block itself.
fn track_of(spec: &TextSpec, run: Option<usize>, scale: f32) -> f32 {
    match run {
        Some(i) => tracking(&spec.styling_under(Some(&spec.runs[i])), scale),
        None => tracking(spec, scale),
    }
}

fn line_width(line: &str, at: usize, spec: &TextSpec, scale: f32) -> f32 {
    shape_line(line, at, spec, scale).1
}

/// Everything the rasterizer needs to know about one style run, worked
/// out once rather than per glyph: the face it draws from, the lean and
/// the thickening it has to add itself, and which colour its ink is.
struct Cut {
    fonts: &'static Fonts,
    /// The size its glyphs are drawn at, in raster pixels.
    px: f32,
    slant: f32,
    passes: Vec<f32>,
    tint: u16,
}

/// The cuts a block is set in, indexed by run — entry zero is the
/// block's own styling, which is what a piece under no run uses.
struct Palette {
    cuts: Vec<Cut>,
    /// What each cut's letters that it has none for are made of, where that
    /// is another face.
    made: Vec<Option<Cut>>,
    /// The colour each cut inks in, in the same order.
    colors: Vec<AuthoredColor>,
}

impl Palette {
    fn of(spec: &TextSpec, scale: f32) -> Palette {
        let mut cuts = Vec::with_capacity(spec.runs.len() + 1);
        let mut made = Vec::with_capacity(spec.runs.len() + 1);
        let mut colors: Vec<AuthoredColor> = Vec::new();
        for run in std::iter::once(None).chain(spec.runs.iter().map(Some)) {
            let styling = spec.styling_under(run);
            // Colours are pooled: two runs asking for the same red share
            // one entry, so a block coloured in two shades keeps two.
            let tint = colors
                .iter()
                .position(|c| *c == styling.fill)
                .unwrap_or_else(|| {
                    colors.push(styling.fill.clone());
                    colors.len() - 1
                });
            let px = styling.size.max(0.1) * scale;
            let cut = |fonts: &'static Fonts, lean: bool, thicken: bool| Cut {
                fonts,
                px,
                slant: if lean { SLANT } else { 0.0 },
                passes: smear_passes(if thicken { WEIGHT * px } else { 0.0 }),
                tint: tint.min(u16::MAX as usize) as u16,
            };
            let set = setting(&styling);
            cuts.push(cut(set.fonts, set.lean, set.thicken));
            made.push(set.made.map(|(own, lean, thicken)| cut(own, lean, thicken)));
        }
        Palette { cuts, made, colors }
    }

    /// The cut a glyph is drawn from: its run's, or what stands in for that
    /// where it has no such letter.
    fn cut(&self, run: Option<usize>, made: bool) -> &Cut {
        // A run index past the end cannot happen — the pieces come from
        // the block's own runs — but reading the block's styling is the
        // right answer if it ever did.
        let at = run.map_or(0, |i| i + 1).min(self.cuts.len() - 1);
        match &self.made[at] {
            Some(cut) if made => cut,
            _ => &self.cuts[at],
        }
    }

    /// Whether the block is set in more than one colour, and so needs
    /// the raster to say which is which.
    fn many(&self) -> bool {
        self.colors.len() > 1
    }

    fn colors(&self) -> Vec<AuthoredColor> {
        if self.many() {
            self.colors.clone()
        } else {
            Vec::new()
        }
    }
}

/// The most pixels a block is rasterized into: the renderer's ceiling
/// keeps a block's longer side to 8192 at the scale it asks for, so this
/// is only ever met by a block whose own measurements are past anything a
/// page holds — which a file can say — and the answer then is nothing
/// drawn rather than an allocation that stops the program.
const MOST_PIXELS: f64 = 8192.0 * 8192.0;

fn fits(w: f32, h: f32) -> bool {
    w.is_finite() && h.is_finite() && (w.max(1.0) as f64) * (h.max(1.0) as f64) <= MOST_PIXELS
}

impl TextRaster {
    /// A raster with nothing in it.
    fn nothing() -> Self {
        TextRaster {
            width: 1,
            height: 1,
            coverage: vec![0.0],
            colors: Vec::new(),
            tint: Vec::new(),
            origin: (0.0, 0.0),
            ink: vec![(0, 0)],
        }
    }
}

/// Rasterize the block at natural size.
pub fn rasterize(spec: &TextSpec) -> TextRaster {
    rasterize_at(spec, 1.0)
}

/// Rasterize the block at `scale` times its natural size.
///
/// Text is outlines, not pixels, so it should be rasterized at the size it
/// will actually be seen at: rendering at natural size and then magnifying
/// the bitmap is the one thing that makes vector type look like a scanned
/// letter. Callers pass the scale their transform imposes and index the
/// result by natural-size coordinates times the same scale.
pub fn rasterize_at(spec: &TextSpec, scale: f32) -> TextRaster {
    rasterize_on_grid(spec, scale, [0.0, 0.0])
}

/// Rasterize the block at `scale`, with its grid slid by `phase` raster
/// pixels (each in `0..1`): where the block's origin falls between the
/// pixels it will be seen on. A raster laid on that grid is read at its
/// texel centres, so a block placed a fraction off the page's pixels is
/// drawn as sharp as one on them — read off a grid of its own it was
/// interpolated between texels, and every stem was smeared across two
/// pixels at half strength. `origin` says where the slid grid starts.
/// How far a letter's ink may reach past the block's box either way, in
/// the block's own pixels: half an em of its largest size. A J's hook
/// sits left of where the line starts and a leaning f's arm right of
/// where it ends; the raster was cut at the box, and those were drawn
/// sliced flat where text made into shapes drew them whole. The box the
/// layer is said to be stays the letters' advances; the raster, and
/// what the page repaints for it, reach this much further.
pub fn ink_overhang(spec: &TextSpec) -> f32 {
    if spec.along.is_some() {
        return 0.0;
    }
    let most = spec
        .runs
        .iter()
        .filter_map(|r| r.size)
        .fold(spec.size, f32::max);
    if most.is_finite() {
        (most.max(0.0) * 0.5).min(4096.0)
    } else {
        0.0
    }
}

pub fn rasterize_on_grid(spec: &TextSpec, scale: f32, phase: [f32; 2]) -> TextRaster {
    if !(scale > 0.0 && scale.is_finite()) {
        return TextRaster::nothing();
    }
    if spec.along.is_some() {
        return rasterize_along(spec, scale, phase);
    }
    let l = layout(spec, scale);
    // Room either side for ink past the box, in whole raster pixels so
    // the grid the glyphs are laid on is not slid by it.
    let pad = (ink_overhang(spec) * scale).ceil();
    // And above and below: a descender under lines set tighter than the
    // letters (a line height of a half) reaches past the box's bottom,
    // and an accent past its top.
    let (w, h) = (
        l.width + 2.0 * pad + phase[0],
        l.height + 2.0 * pad + phase[1],
    );
    if !fits(w, h) {
        return TextRaster::nothing();
    }
    let (width, height) = (w.ceil().max(1.0) as u32, h.ceil().max(1.0) as u32);
    let mut coverage = vec![0f32; (width * height) as usize];
    // Every metric below is in raster pixels already: the layout's for
    // where lines sit, each run's cut for the size its glyphs are drawn.
    let cuts = Palette::of(spec, scale);
    let mut tint = vec![0u16; if cuts.many() { coverage.len() } else { 0 }];
    // Lay ink down and remember whose it is: where two pieces overlap —
    // a leaned glyph reaching over its neighbour — the one that covers
    // the pixel more is the one whose colour shows.
    let mut ink = |x: i32, y: i32, c: f32, whose: u16| {
        if x >= 0 && y >= 0 && (x as u32) < width && (y as u32) < height {
            let i = (y as u32 * width + x as u32) as usize;
            if c > coverage[i] {
                coverage[i] = c;
                if !tint.is_empty() {
                    tint[i] = whose;
                }
            }
        }
    };

    let _held = hold_pieces(spec);
    for line_no in 0..l.lines.len() {
        let baseline = l.tops[line_no] + l.ascents[line_no] + phase[1] + pad;
        // Alignment is within the block's own width, which is the widest
        // line: a short line is pushed right by the slack it leaves.
        let (glyphs, start, _) = set_line(spec, &l, line_no, scale);
        let start = start + phase[0] + pad;
        for g in glyphs {
            let cut = cuts.cut(g.run, g.made);
            let face = cut.fonts.font.as_scaled(cut.px);
            for shift in &cut.passes {
                let glyph = g.id.with_scale_and_position(
                    cut.px,
                    ab_glyph::point(start + g.x + shift, baseline + g.y),
                );
                let outlined = if cut.slant > 0.0 {
                    leaned(face.font, glyph, cut.slant, face.scale_factor())
                } else {
                    // What `outline_glyph` does, from a kept outline.
                    kept_outline(face.font, glyph.id)
                        .map(|o| ab_glyph::OutlinedGlyph::new(glyph, o, face.scale_factor()))
                };
                if let Some(outlined) = outlined {
                    let bounds = outlined.px_bounds();
                    outlined.draw(|gx, gy, c| {
                        ink(
                            bounds.min.x as i32 + gx as i32,
                            bounds.min.y as i32 + gy as i32,
                            c,
                            cut.tint,
                        )
                    });
                }
            }
        }
    }
    // Underline and strike-through: solid bands, clipped to the raster,
    // that also draw the space a line is spaced with. Each covers what
    // its rectangle covers of a pixel — rounded to whole pixels, a band
    // lay a row away from where every exporter puts it — and the pieces
    // a line's bands are cut into by its runs add up where they meet, so
    // the seam between two colours is not a notch.
    // Kept by pixel, since bands are thin and the raster can be huge.
    let mut laid: std::collections::HashMap<u32, (f32, f32, u16)> = Default::default();
    let share = |p: u32, lo: f32, hi: f32| (hi.min(p as f32 + 1.0) - lo.max(p as f32)).max(0.0);
    for (band, whose) in decoration_bands(spec, &l, scale) {
        let [x0, y0, x1, y1] = [
            band[0] + phase[0] + pad,
            band[1] + phase[1] + pad,
            band[2] + phase[0] + pad,
            band[3] + phase[1] + pad,
        ];
        let tint = cuts.cut(whose, false).tint;
        for y in (y0.floor().max(0.0) as u32)..(y1.ceil().max(0.0) as u32).min(height) {
            let cy = share(y, y0, y1);
            for x in (x0.floor().max(0.0) as u32)..(x1.ceil().max(0.0) as u32).min(width) {
                let c = share(x, x0, x1) * cy;
                let (sum, most, by) = laid.entry(y * width + x).or_default();
                *sum += c;
                if c > *most {
                    (*most, *by) = (c, tint);
                }
            }
        }
    }
    for (i, (sum, _, by)) in laid {
        if sum > 0.0 {
            ink((i % width) as i32, (i / width) as i32, sum.min(1.0), by);
        }
    }
    let colors = cuts.colors();
    let ink = row_ink(width, height, &coverage);
    TextRaster {
        width,
        height,
        coverage,
        colors,
        tint,
        origin: ((-phase[0] - pad) / scale, (-phase[1] - pad) / scale),
        ink,
    }
}

/// Text along its guide: the turned outlines, drawn into a raster just
/// big enough for where they land.
fn rasterize_along(spec: &TextSpec, scale: f32, phase: [f32; 2]) -> TextRaster {
    let (outlines, b) = along_outlines(spec, scale, phase);
    let (x0, y0) = (b[0].floor(), b[1].floor());
    if !fits(b[2].ceil() - x0, b[3].ceil() - y0) {
        return TextRaster::nothing();
    }
    let (width, height) = (
        (b[2].ceil() - x0).max(1.0) as u32,
        (b[3].ceil() - y0).max(1.0) as u32,
    );
    let mut coverage = vec![0f32; (width * height) as usize];
    let colors = Palette::of(spec, scale).colors();
    let mut tint = vec![0u16; if colors.is_empty() { 0 } else { coverage.len() }];
    for (outlined, whose) in outlines {
        let bounds = outlined.px_bounds();
        outlined.draw(|gx, gy, c| {
            let x = (bounds.min.x - x0) as i32 + gx as i32;
            let y = (bounds.min.y - y0) as i32 + gy as i32;
            if x >= 0 && y >= 0 && (x as u32) < width && (y as u32) < height {
                let i = (y as u32 * width + x as u32) as usize;
                if c > coverage[i] {
                    coverage[i] = c;
                    if !tint.is_empty() {
                        tint[i] = whose;
                    }
                }
            }
        });
    }
    let ink = row_ink(width, height, &coverage);
    TextRaster {
        width,
        height,
        coverage,
        colors,
        tint,
        origin: ((x0 - phase[0]) / scale, (y0 - phase[1]) / scale),
        ink,
    }
}

#[cfg(test)]
mod tests {

    /// Beside a coloured word's ink, where none is, the colour read is that
    /// word's and not the block's own.
    #[test]
    fn no_ink_beside_a_word_is_the_words_colour() {
        let ink = |r: f32, b: f32| AuthoredColor::Srgb {
            r,
            g: 0.0,
            b,
            a: 1.0,
        };
        let mut spec = TextSpec::new("HHH", 40.0, ink(0.0, 1.0));
        let mut red = chitrakar_doc::StyleRun::over(0, 3);
        red.fill = Some(ink(1.0, 0.0));
        spec.runs = vec![red];
        let r = rasterize_at(&spec, 1.0);
        assert!(!r.tint.is_empty() && r.tint.contains(&1));
        for y in 1..r.height - 1 {
            for x in 1..r.width - 1 {
                let near = (y - 1..=y + 1)
                    .any(|v| (x - 1..=x + 1).any(|u| r.coverage[(v * r.width + u) as usize] > 0.0));
                if near {
                    assert_eq!(
                        r.tint_at(x as f32 + 0.5, y as f32 + 0.5),
                        Some(1),
                        "{x},{y}"
                    );
                }
            }
        }
    }

    /// What a browser may ask of a face, past what this set: each letter
    /// on its own (tracked text drops the ligatures) and the ligatures
    /// of the text taken whole (a run of colour does not stop a browser
    /// making one).
    #[test]
    fn a_reader_may_ask_for_the_letters_and_the_ligatures() {
        let face = rustybuzz::Face::from_slice(FONT_BYTES, 0).unwrap();
        let asked = glyphs_a_reader_may_ask(FONT_BYTES, "Office fluff");
        for c in "Officeflu".chars() {
            assert!(asked.contains(&face.glyph_index(c).unwrap().0), "{c}");
        }
        let mut buffer = rustybuzz::UnicodeBuffer::new();
        buffer.push_str("Office fluff");
        let whole = rustybuzz::shape(&face, &[], buffer);
        for g in whole.glyph_infos() {
            assert!(asked.contains(&(g.glyph_id as u16)));
        }
    }

    use super::*;

    /// The lines a block wraps to, without the offsets that say which
    /// style runs govern each — what most of these tests are about.
    fn lines_only(spec: &TextSpec, scale: f32) -> Vec<String> {
        lines_of(spec, scale).into_iter().map(|(l, _)| l).collect()
    }
    use chitrakar_color::AuthoredColor;

    #[test]
    fn justified_right_to_left_lines_reach_both_edges_without_overlap() {
        for text in [
            "שלום עולם זה טקסט ארוך שצריך להתיישר לשני הצדדים יפה",
            "the quick brown fox jumps over the lazy dog and keeps on running",
        ] {
            let mut s = spec(text, 20.0);
            s.width = 240.0;
            s.align = chitrakar_doc::TextAlign::Justify;
            let l = layout(&s, 1.0);
            assert!(l.lines.len() > 2, "{text}: wraps");
            for line_no in 0..l.lines.len() - 1 {
                let (glyphs, start, _) = set_line(&s, &l, line_no, 1.0);
                let (line, _) = &l.lines[line_no];
                let ink: Vec<&Shaped> = glyphs
                    .iter()
                    .filter(|g| line.as_bytes().get(g.cluster) != Some(&b' '))
                    .collect();
                let left = ink.iter().map(|g| start + g.x).fold(f32::MAX, f32::min);
                let right = ink
                    .iter()
                    .map(|g| start + g.x + g.advance)
                    .fold(f32::MIN, f32::max);
                assert!(left.abs() < 1.5, "{text} line {line_no}: starts at {left}");
                assert!(
                    (right - 240.0).abs() < 1.5,
                    "{text} line {line_no}: ends at {right}"
                );
                // No two letters stand on one another.
                let mut by_x: Vec<(f32, f32)> =
                    ink.iter().map(|g| (g.x, g.x + g.advance)).collect();
                by_x.sort_by(|a, b| a.0.total_cmp(&b.0));
                for w in by_x.windows(2) {
                    assert!(
                        w[1].0 >= w[0].1 - 0.5,
                        "{text} line {line_no}: {w:?} overlap"
                    );
                }
            }
        }
    }

    #[test]
    fn a_line_mixing_the_two_directions_reads_as_a_browser_draws_it() {
        // Hebrew first: the line reads right to left, and the Latin and
        // the number inside it keep reading left to right.
        let text = "שלום abc 2026";
        let (glyphs, _) = shape_line(text, 0, &spec(text, 40.0), 1.0);
        let mut by_x: Vec<(f32, usize)> = glyphs.iter().map(|g| (g.x, g.cluster)).collect();
        by_x.sort_by(|a, b| a.0.total_cmp(&b.0));
        let at = |needle: &str| text.find(needle).unwrap();
        let x_of = |c: usize| by_x.iter().find(|g| g.1 == c).unwrap().0;
        assert_eq!(by_x[0].1, at("abc"), "the Latin starts the line's left");
        assert!(x_of(at("a")) < x_of(at("b")) && x_of(at("b")) < x_of(at("c")));
        assert!(x_of(at("2")) < x_of(at("6")), "the number reads forward");
        assert!(x_of(at("6")) < x_of(0), "and stands left of the Hebrew");
        assert_eq!(
            by_x.last().unwrap().1,
            0,
            "the first Hebrew letter is rightmost"
        );
        // Latin first: the Hebrew inside reads leftward, in its place.
        let text = "abc שלום def";
        let (glyphs, _) = shape_line(text, 0, &spec(text, 40.0), 1.0);
        let x_of = |c: usize| glyphs.iter().find(|g| g.cluster == c).unwrap().x;
        let hebrew = text.find('ש').unwrap();
        let last = text.find('ם').unwrap();
        assert!(x_of(0) < x_of(last) && x_of(last) < x_of(hebrew));
        assert!(x_of(hebrew) < x_of(text.find("def").unwrap()));
        // What an exporter is told each glyph stands for says every
        // letter once, whichever way it reads.
        let placed = placed(&spec(text, 40.0));
        let mut said: Vec<char> = placed
            .runs
            .iter()
            .flat_map(|r| r.glyphs.iter().flat_map(|g| g.text.chars()))
            .collect();
        said.sort_unstable();
        let mut all: Vec<char> = text.chars().collect();
        all.sort_unstable();
        assert_eq!(said, all);
    }

    fn spec(text: &str, size: f32) -> TextSpec {
        TextSpec::new(
            text,
            size,
            AuthoredColor::Srgb {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 1.0,
            },
        )
    }

    /// A list of prices with a tab before each lines up, as wide as its widest
    /// name; a line with none between two such lists parts them; and a block
    /// set to a width has its tabs the spaces they were.
    #[test]
    fn what_comes_after_a_tab_lines_up() {
        let text = "Tea\t2.40\nEspresso doppio\t3.10\tnew\nCake\nA\t1\nBcd\t2";
        let s = spec(text, 30.0);
        let l = layout(&s, 1.0);
        let starts = |k: usize, word: &str| {
            let (line, at) = &l.lines[k];
            let b = line.find(word).unwrap();
            let (glyphs, _) = shape_line(line, *at, &s, 1.0);
            glyphs.iter().find(|g| g.cluster == b).unwrap().x
        };
        let (tea, espresso) = (starts(0, "2.40"), starts(1, "3.10"));
        assert!((tea - espresso).abs() < 1e-3, "{tea} {espresso}");
        let name = line_width("Espresso doppio", 0, &spec("Espresso doppio", 30.0), 1.0);
        assert!(
            (espresso - name - 30.0).abs() < 0.5,
            "{espresso} past {name}"
        );
        let (a, b) = (starts(3, "1"), starts(4, "2"));
        assert!((a - b).abs() < 1e-3 && a < tea - 50.0, "{a} {b}");
        // As wide as what is in it, and an exporter told where each starts.
        assert!(l.widths[1] > espresso + 60.0);
        let block = super::set(&s);
        let turn = |k: usize| block.lines[k].turns.iter().map(|t| t.1).collect::<Vec<_>>();
        assert!(
            turn(0).iter().any(|x| (x - tea).abs() < 0.5),
            "{:?}",
            turn(0)
        );
        assert_eq!(block.lines[2].turns.len(), 0);
        let mut set = s.clone();
        set.width = 900.0;
        let two = |set: &TextSpec| {
            let l = layout(set, 1.0);
            let (glyphs, _) = shape_line(&l.lines[0].0, 0, set, 1.0);
            glyphs.iter().find(|g| g.cluster == 4).unwrap().x
        };
        // In a box with room for the columns they are columns, and in one
        // without, the lines are broken as any are.
        assert!((two(&set) - tea).abs() < 1e-3, "{}", two(&set));
        set.width = 200.0;
        assert!(two(&set) < tea - 100.0, "{}", two(&set));
        // Set to the middle or the right, the table goes as one.
        for (align, width) in [
            (chitrakar_doc::TextAlign::Center, 0.0),
            (chitrakar_doc::TextAlign::Right, 0.0),
            (chitrakar_doc::TextAlign::Center, 900.0),
        ] {
            let mut set = s.clone();
            (set.align, set.width) = (align, width);
            let l = layout(&set, 1.0);
            let at = |k| line_start(&set, &l, k);
            assert!((at(0) - at(1)).abs() < 1e-2, "{} {}", at(0), at(1));
            assert!(at(2) > at(0) + 50.0, "a line with none by itself");
        }
    }

    /// One row of a table too long for its block is broken into lines and the
    /// others keep their columns, its own price in the same one where the
    /// line it ends on has room; a paragraph begun with a tab leaves them be.
    #[test]
    fn one_long_row_leaves_the_others_their_columns() {
        let long = "Slow roast shoulder of lamb with quite a lot said about it\t24";
        let text = format!("Tea\t2.40\nEspresso\t3.10\n{long}\nWater\t1");
        let mut s = spec(&text, 20.0);
        s.width = 260.0;
        let l = layout(&s, 1.0);
        let after_tab = |k: usize| {
            let (line, at) = &l.lines[k];
            let b = line.find('\t').unwrap() + 1;
            let (glyphs, _) = shape_line(line, *at, &s, 1.0);
            glyphs.iter().find(|g| g.cluster == b).unwrap().x
        };
        let with: Vec<usize> = (0..l.lines.len())
            .filter(|k| l.lines[*k].0.contains('\t'))
            .collect();
        assert_eq!(with.len(), 4, "{:?}", l.lines);
        let at: Vec<f32> = with.iter().map(|k| after_tab(*k)).collect();
        assert!((at[0] - at[1]).abs() < 1e-3 && (at[0] - at[3]).abs() < 1e-3);
        assert!(at[0] > 90.0, "{at:?}");
        assert!(l.widths.iter().all(|w| *w <= 260.5), "{:?}", l.widths);
        let begun = format!("Tea\t2.40\nEspresso\t3.10\n\t{}", "word ".repeat(20));
        let mut t = spec(&begun, 20.0);
        t.width = 260.0;
        let (glyphs, _) = shape_line(&layout(&t, 1.0).lines[0].0, 0, &t, 1.0);
        assert!((glyphs.iter().find(|g| g.cluster == 4).unwrap().x - at[0]).abs() < 1e-3);
    }

    /// The caret stands before each letter where the page has it, counted as
    /// a script counts, a line's end past its last, and in a word read
    /// leftward on each letter's right.
    #[test]
    fn a_caret_stands_where_the_letters_are() {
        type Line = (usize, usize, f32, f32, Vec<f32>, Vec<f32>, Vec<f32>);
        let read = |s: &TextSpec| -> Vec<Line> {
            let v = caret_lines(s);
            let (mut out, mut at) = (Vec::new(), 0);
            while at < v.len() {
                let n = (v[at + 1] - v[at]) as usize;
                let part = |k: usize, m: usize| v[at + k..at + k + m].to_vec();
                out.push((
                    v[at] as usize,
                    v[at + 1] as usize,
                    v[at + 2],
                    v[at + 3],
                    part(4, n + 1),
                    part(5 + n, n),
                    part(5 + n * 2, n),
                ));
                at += 5 + n * 3;
            }
            out
        };
        let mut s = spec("Heading\nan item 😀 of a list\n\nTea\t2.40", 20.0);
        let mut run = chitrakar_doc::StyleRun::over(0, 7);
        run.size = Some(48.0);
        s.runs.push(run);
        s.width = 120.0;
        let lines = read(&s);
        let whole = s.text.encode_utf16().count();
        assert_eq!((lines[0].0, lines[0].1, lines[0].3), (0, 7, 48.0));
        assert_eq!(lines.last().unwrap().1, whole);
        // Each goes on where the last left off, but for a line break.
        for w in lines.windows(2) {
            assert!(w[1].0 - w[0].1 <= 1 && w[1].2 > w[0].2 + 15.0, "{w:?}");
        }
        for (_, _, _, height, carets, lefts, rights) in &lines {
            assert!(*height > 10.0);
            assert!(carets.windows(2).all(|c| c[1] >= c[0]), "{carets:?}");
            assert!(lefts.iter().zip(rights).all(|(a, b)| b >= a));
        }
        let empty = lines.iter().find(|l| l.0 == l.1).expect("the empty line");
        assert_eq!((empty.3, empty.4.len()), (20.0, 1));
        // A word that reads leftward.
        let lines = read(&spec("ab שלום cd", 20.0));
        let (.., carets, lefts, rights) = &lines[0];
        assert_eq!(carets[3], rights[3]);
        assert!(lefts[3] > lefts[6], "{lefts:?}");
        assert!(read(&spec("", 20.0))[0].4.len() == 1);
    }

    /// How long a long block takes to be laid out, drawn and given its
    /// carets, a letter typed into it each time: run by hand.
    #[test]
    #[ignore = "a timing, not an assertion"]
    fn typing_into_a_long_block() {
        let para = "The quick brown fox jumps over the lazy dog, and then once more for all to see, till the day is done. ".repeat(4);
        for paragraphs in [2usize, 12, 30] {
            let mut s = spec(
                &format!("Heading\n{}", format!("{para}\n").repeat(paragraphs)),
                24.0,
            );
            let mut run = chitrakar_doc::StyleRun::over(0, 7);
            run.size = Some(48.0);
            s.runs.push(run);
            s.width = 600.0;
            let mut took = [0f64; 4];
            for k in 0..10 {
                s.text.insert(60 + k, 'x');
                let mut time = |i: usize, f: &mut dyn FnMut()| {
                    let t = std::time::Instant::now();
                    f();
                    took[i] += t.elapsed().as_secs_f64() * 100.0;
                };
                time(0, &mut || assert!(measure(&s).0 > 0.0));
                time(1, &mut || assert!(measure(&s).0 > 0.0));
                time(2, &mut || drop(caret_lines(&s)));
                time(3, &mut || drop(rasterize_at(&s, 0.5)));
            }
            eprintln!(
                "{} letters: laid out {:.2} ms, again {:.2}, carets {:.2}, drawn {:.2}",
                s.text.len(),
                took[0],
                took[1],
                took[2],
                took[3]
            );
        }
    }

    /// A heading set in the middle over text set left, spread by its own
    /// tracking, and two letters of the text brought together by hand.
    #[test]
    fn a_part_is_set_its_own_way() {
        let text = "Title\nThe body is longer and goes on, AV too";
        let mut s = spec(text, 20.0);
        s.width = 300.0;
        let plain = layout(&s, 1.0);
        let mut run = chitrakar_doc::StyleRun::over(0, 5);
        run.align = Some(chitrakar_doc::TextAlign::Center);
        run.letter_spacing = Some(0.5);
        s.runs.push(run);
        let a = text.find("AV").unwrap();
        let mut run = chitrakar_doc::StyleRun::over(a, a + 1);
        run.letter_spacing = Some(-0.1);
        s.runs.push(run);
        let l = layout(&s, 1.0);
        // Four gaps of half the size, none after the last letter.
        assert!(
            (l.widths[0] - plain.widths[0] - 40.0).abs() < 0.6,
            "{:?}",
            l.widths
        );
        let middle = line_start(&s, &l, 0) + l.widths[0] / 2.0;
        assert!((middle - 150.0).abs() < 0.6, "{middle}");
        assert_eq!(line_start(&s, &l, 1), 0.0);
        let (line, at) = l.lines.iter().find(|l| l.0.contains("AV")).unwrap();
        let x = |c: usize| {
            let (glyphs, _) = shape_line(line, *at, &s, 1.0);
            glyphs.iter().find(|g| g.cluster == c).unwrap().x
        };
        let k = line.find("AV").unwrap();
        let wide = line_width("A", 0, &spec("A", 20.0), 1.0);
        assert!((x(k + 1) - x(k) - (wide - 2.0)).abs() < 0.1);
        // Justified under it, only the heading has no gaps.
        s.align = chitrakar_doc::TextAlign::Justify;
        let l = layout(&s, 1.0);
        assert!(word_gap(&s, &l, 1) > 0.0 && word_gap(&s, &l, 0) == 0.0);
    }

    /// Some paragraphs of a block items of a list and the rest not: a heading
    /// over them stands where it would with no list, the items hang past their
    /// markers, and a list after it is counted from one.
    #[test]
    fn a_list_can_be_some_of_a_blocks_paragraphs() {
        let text = "Heading\nOne\nTwo\nBetween\nAgain";
        let mut s = spec(text, 24.0);
        for word in ["One\nTwo", "Again"] {
            let start = text.find(word).unwrap();
            let mut run = chitrakar_doc::StyleRun::over(start, start + word.len());
            run.list = Some(chitrakar_doc::TextList::Numbered);
            s.runs.push(run);
        }
        let said: Vec<Option<String>> = s.markers();
        let said: Vec<&str> = said.iter().map(|m| m.as_deref().unwrap_or("-")).collect();
        assert_eq!(said, ["-", "1.", "2.", "-", "1."]);
        let l = layout(&s, 1.0);
        let at: Vec<f32> = (0..5).map(|k| line_start(&s, &l, k)).collect();
        assert!(at[0] == at[3] && at[1] == at[2] && at[1] == at[4]);
        assert!(at[1] > at[0] + 10.0, "{at:?}");
        // Wrapped, only an item's lines are shorter for it.
        let mut narrow = s.clone();
        narrow.width = 90.0;
        assert!(layout(&narrow, 1.0).lines.len() >= 5);
        // And a file says it, and one without it is as it was.
        let run = chitrakar_doc::StyleRun::over(0, 3);
        assert_eq!(run.list, None);
        // What a size is said as is the em, whatever the face says of itself.
        let share = em_share("", false, false);
        assert!((em_of(&spec("x", 80.0)) - 80.0 * share).abs() < 1e-3);
        assert!(share > 0.5 && share < 1.2, "{share}");
    }

    /// A list: each item's marker in the margin, and every line of the
    /// block — an item's wrapped lines too — set in one column past the
    /// widest marker, so numbers end together whatever their width. An
    /// empty paragraph is a gap, neither marked nor counted. The markers
    /// are drawn, said once each to an exporter, and never underlined.
    #[test]
    fn a_list_hangs_its_items_beside_their_markers() {
        let mut plain = spec("One\nTwo", 24.0);
        let mut list = plain.clone();
        list.list = chitrakar_doc::TextList::Bullet;
        let (pw, _) = measure(&plain);
        let (lw, _) = measure(&list);
        let l = layout(&list, 1.0);
        assert!(
            l.indents[0] > 0.0 && (lw - pw - l.indents[0]).abs() < 0.5,
            "wider by the indent"
        );
        let starts: Vec<f32> = (0..2).map(|k| line_start(&list, &l, k)).collect();
        assert_eq!(starts[0], starts[1]);
        assert!((starts[0] - l.room.0 - l.indents[0]).abs() < 1e-4);
        // The bullet is inked in the margin, left of where the text starts.
        let r = rasterize(&list);
        let margin: f32 = (0..r.height)
            .flat_map(|y| (0..(starts[0] as u32)).map(move |x| (x, y)))
            .map(|(x, y)| r.coverage[(y * r.width + x) as usize])
            .sum();
        assert!(margin > 5.0, "the bullet is drawn in the margin: {margin}");
        // Numbers: nine and ten end together, and an empty paragraph is
        // a gap between items rather than one.
        let mut numbered = spec(
            &(1..=10)
                .map(|n| format!("item {n}"))
                .collect::<Vec<_>>()
                .join("\n"),
            20.0,
        );
        numbered.text.insert_str(0, "first\n\n");
        numbered.list = chitrakar_doc::TextList::Numbered;
        let markers = numbered.markers();
        assert_eq!(markers[0].as_deref(), Some("1."));
        assert_eq!(markers[1], None, "the empty paragraph is not an item");
        assert_eq!(markers[11].as_deref(), Some("11."));
        let block = set(&numbered);
        let ends: Vec<f32> = block
            .lines
            .iter()
            .filter_map(|line| line.marker.as_ref().map(|m| (m, line.x)))
            .map(|(m, x)| x - m.x)
            .collect();
        assert_eq!(ends.len(), 11);
        let text_x: Vec<f32> = block.lines.iter().map(|line| line.x).collect();
        assert!(
            text_x.windows(2).all(|w| (w[0] - w[1]).abs() < 1e-4),
            "one column of text"
        );
        // "first" is 1., the gap is no item, so line nine says 9.
        assert_eq!(block.lines[9].marker.as_ref().unwrap().text, "9.");
        let nine = block.lines[9].marker.as_ref().unwrap().x;
        let ten = block.lines[10].marker.as_ref().unwrap().x;
        assert!(
            ten < nine - 1.0,
            "\"10.\" starts further left than \"9.\" so the two end together"
        );
        // An item that wraps hangs its second line beside the marker.
        plain = spec("a long item that wraps\nshort", 20.0);
        plain.width = 140.0;
        plain.list = chitrakar_doc::TextList::Bullet;
        let block = set(&plain);
        assert!(block.lines.len() >= 3, "{}", block.lines.len());
        assert!(block.lines[0].marker.is_some() && block.lines[1].marker.is_none());
        assert_eq!(block.lines[0].x, block.lines[1].x);
        assert!(
            block
                .lines
                .iter()
                .all(|line| line.x + line.width <= 140.0 + 1.0),
            "within the width"
        );
        // Placed for an exporter: each bullet said once, and an underline
        // starting where the text does — with a run on the line, so the
        // band is measured glyph by glyph, as styled text is.
        list.underline = true;
        let mut red = chitrakar_doc::StyleRun::over(0, 2);
        red.fill = Some(AuthoredColor::Srgb {
            r: 1.0,
            g: 0.0,
            b: 0.0,
            a: 1.0,
        });
        list.runs = vec![red];
        let placed = placed(&list);
        let said: Vec<&str> = placed
            .runs
            .iter()
            .flat_map(|r| r.glyphs.iter().map(|g| g.text.as_str()))
            .filter(|t| *t == "\u{2022}")
            .collect();
        assert_eq!(said.len(), 2);
        // A number is said a glyph at a time, as any text is.
        let placed_numbers = super::placed(&numbered);
        let said: String = placed_numbers.runs[0]
            .glyphs
            .iter()
            .take(6)
            .map(|g| g.text.as_str())
            .collect();
        assert!(said.starts_with("1.first"), "{said:?}");
        assert!(
            placed
                .decorations
                .iter()
                .all(|(band, _)| band[0] >= starts[0] - 0.5),
            "no band under a bullet: {:?}",
            placed.decorations
        );
        // Not a list: no indent, no markers, the block it always was.
        let l = layout(&spec("One\nTwo", 24.0), 1.0);
        assert!(l.indents.iter().all(|i| *i == 0.0) && l.marks.iter().all(Option::is_none));
    }

    /// A run raised off the baseline inks higher than it would on it,
    /// and lowered, lower; the line makes room either way, so nothing is
    /// cut off the raster, and a run with no shift is the run it was.
    #[test]
    fn a_raised_run_sits_above_the_line_and_the_line_makes_room() {
        let with = |baseline: Option<f32>| {
            let mut s = spec("x2 y", 30.0);
            // At the block's own size, so a raise is past the line's own
            // ascent and the line has to grow for it; a small superscript
            // tucks under the ascent and leaves the line as it is.
            let mut run = chitrakar_doc::StyleRun::over(1, 2);
            run.baseline = baseline;
            s.runs = vec![run];
            s
        };
        // The topmost and bottommost rows the "2" inks, from the baseline.
        let rows = |s: &TextSpec| {
            let r = rasterize(s);
            let l = layout(s, 1.0);
            let (glyphs, start, _) = set_line(s, &l, 0, 1.0);
            let two = glyphs.iter().find(|g| g.cluster == 1).unwrap();
            let (x0, x1) = (
                (start + two.x - r.origin.0).floor().max(0.0) as u32,
                (start + two.x + two.advance - r.origin.0).ceil() as u32,
            );
            let inked: Vec<u32> = (0..r.height)
                .filter(|&y| {
                    (x0..x1.min(r.width)).any(|x| r.coverage[(y * r.width + x) as usize] > 0.5)
                })
                .collect();
            // Measured from the baseline, which a raise moves down to make
            // room: from the block's top a raised glyph is where it was.
            let base = l.tops[0] + l.ascents[0];
            (
                inked[0] as f32 + r.origin.1 - base,
                *inked.last().unwrap() as f32 + r.origin.1 - base,
                r,
                l,
            )
        };
        let (top0, bottom0, _, l0) = rows(&with(None));
        let (top_up, _, up, l_up) = rows(&with(Some(0.4)));
        let (_, bottom_down, _, l_down) = rows(&with(Some(-0.3)));
        assert!(top_up < top0 - 4.0, "raised: {top0} -> {top_up}");
        assert!(
            bottom_down > bottom0 + 3.0,
            "lowered: {bottom0} -> {bottom_down}"
        );
        assert!(
            l_up.ascents[0] > l0.ascents[0] + 4.0 && l_up.height > l0.height + 4.0,
            "the line grows for it"
        );
        assert!(l_down.height > l0.height + 3.0 && l_down.ascents[0] == l0.ascents[0]);
        let first_row: f32 = (0..up.width).map(|x| up.coverage[x as usize]).sum();
        assert!(first_row < 0.5, "nothing is cut off the top: {first_row}");
        assert_eq!(rows(&with(Some(0.0))).0, top0, "no shift is no shift");
    }

    #[test]
    fn measure_grows_with_content_and_size() {
        let (w1, h1) = measure(&spec("Hi", 24.0));
        let (w2, _) = measure(&spec("Hi there", 24.0));
        let (w3, h3) = measure(&spec("Hi", 48.0));
        let (_, h4) = measure(&spec("Hi\nHo", 24.0));
        assert!(w2 > w1, "longer text is wider");
        assert!(w3 > w1 && h3 > h1, "bigger size scales both axes");
        assert!(h4 > h1 * 1.8, "two lines roughly double the height");
    }

    #[test]
    fn rasterized_glyphs_produce_ink() {
        let raster = rasterize(&spec("I", 32.0));
        let total: f32 = raster.coverage.iter().sum();
        assert!(total > 10.0, "the glyph left ink, got {total}");
        // Ink stays inside the measured box.
        assert!(raster.width >= 2 && raster.height >= 20);
    }

    #[test]
    fn alignment_moves_the_short_line_not_the_long_one() {
        // Alignment is within the block's own width, so the widest line
        // never moves and a shorter one shifts by its slack.
        let ink_columns = |raster: &TextRaster| {
            // Where the second line's ink starts, in raster columns.
            let start = raster.height / 2;
            (0..raster.width)
                .find(|&x| (start..raster.height).any(|y| raster.sample(x, y) > 0.1))
                .unwrap_or(raster.width)
        };
        let mut left = spec("Wide line here\nx", 24.0);
        let block = measure(&left).0;
        let at_left = ink_columns(&rasterize(&left));
        left.align = chitrakar_doc::TextAlign::Right;
        let at_right = ink_columns(&rasterize(&left));
        left.align = chitrakar_doc::TextAlign::Center;
        let at_center = ink_columns(&rasterize(&left));
        assert!(
            at_left < at_center && at_center < at_right,
            "{at_left} {at_center} {at_right}"
        );
        assert!(
            (at_right as f32) > block * 0.8,
            "right-aligned, the short line ends up against the far edge"
        );
        // The block is the same size whichever way it is aligned.
        left.align = chitrakar_doc::TextAlign::Right;
        assert_eq!(measure(&left).0, block);
    }

    #[test]
    fn a_justified_line_reaches_both_edges_and_a_paragraphs_last_does_not() {
        // Each line's ink, as the first and last column inked in its band
        // of rows.
        let ink = |s: &TextSpec| -> Vec<Option<(u32, u32)>> {
            let r = rasterize(s);
            let block = set(s);
            // The raster has room above the block for ink past its top.
            let pad = ink_overhang(s).ceil();
            (0..block.lines.len())
                .map(|k| {
                    let (y0, y1) = (
                        pad + k as f32 * block.step,
                        pad + (k + 1) as f32 * block.step,
                    );
                    let rows = (y0.ceil() as u32)..(y1.floor() as u32).min(r.height);
                    let inked = |x: u32| rows.clone().any(|y| r.sample(x, y) > 0.3);
                    let first = (0..r.width).find(|&x| inked(x))?;
                    let last = (0..r.width).rev().find(|&x| inked(x))?;
                    Some((first, last))
                })
                .collect()
        };
        let text = "The quick brown fox jumps over the lazy dog\nend of it\nUnbreakable stuff";
        let mut s = spec(text, 20.0);
        s.width = 150.0;
        let aligned = |align| {
            let mut t = s.clone();
            t.align = align;
            t
        };
        let (left, right, justified) = (
            ink(&aligned(chitrakar_doc::TextAlign::Left)),
            ink(&aligned(chitrakar_doc::TextAlign::Right)),
            ink(&aligned(chitrakar_doc::TextAlign::Justify)),
        );
        let lines = set(&s).lines;
        assert!(lines.len() >= 5, "the paragraph wraps: {}", lines.len());
        let mut spread = 0;
        for (k, line) in lines.iter().enumerate() {
            let end = line.at + line.text.len();
            let last = end >= text.len() || text.as_bytes()[end] == b'\n';
            let (j, l, r) = (justified[k].unwrap(), left[k].unwrap(), right[k].unwrap());
            if last || !line.text.contains(' ') {
                assert_eq!(j, l, "line {k} ({:?}) is set to the left", line.text);
            } else {
                assert!(
                    j.0.abs_diff(l.0) <= 1 && j.1.abs_diff(r.1) <= 1,
                    "line {k} ({:?}) reaches both edges: {j:?}, left {l:?}, right {r:?}",
                    line.text
                );
                spread += 1;
            }
        }
        assert!(spread >= 2, "some lines were spread: {spread}");
        assert_eq!(
            measure(&aligned(chitrakar_doc::TextAlign::Justify)),
            measure(&s),
            "the block is the size it was"
        );
        // Under it, the band runs edge to edge as the letters do.
        let mut ruled = aligned(chitrakar_doc::TextAlign::Justify);
        ruled.underline = true;
        let bands = placed(&ruled).decorations;
        let edge = set(&ruled).inset + set(&ruled).inner;
        assert!(
            (bands[0].0[2] - edge).abs() < 0.5,
            "the first line's underline reaches the right edge: {:?} against {edge}",
            bands[0].0
        );
        // With no width there are no edges, and justified is left.
        let mut free = spec("two words\nand three more", 20.0);
        let plain = rasterize(&free).coverage;
        free.align = chitrakar_doc::TextAlign::Justify;
        assert_eq!(
            rasterize(&free).coverage,
            plain,
            "no width, nothing to justify to"
        );
    }

    #[test]
    fn paragraph_spacing_opens_a_gap_after_each_paragraph_and_nowhere_else() {
        // Two paragraphs, the first wrapping.
        let mut s = spec("one two three four\nword", 20.0);
        s.width = 80.0;
        let plain = set(&s);
        let n = plain.lines.len();
        assert!(
            n >= 3 && plain.lines[n - 1].text == "word",
            "a paragraph wrapped, then one of its own"
        );
        s.paragraph_spacing = 0.5;
        let spaced = set(&s);
        let gap = 0.5 * 20.0;
        for k in 0..n - 1 {
            assert!(
                (spaced.lines[k].top - plain.lines[k].top).abs() < 1e-4,
                "a wrapped line moves nothing: line {k}"
            );
        }
        assert!(
            (spaced.lines[n - 1].top - plain.lines[n - 1].top - gap).abs() < 1e-4,
            "after the paragraph, half the size: {} -> {}",
            plain.lines[n - 1].top,
            spaced.lines[n - 1].top
        );
        assert!(
            (spaced.height - plain.height - gap).abs() < 1e-3,
            "and the block is that much taller, with nothing after its last line"
        );
        // Every glyph of the second paragraph goes down with it, the
        // first paragraph's stay.
        let ys = |s: &TextSpec| -> Vec<f32> {
            placed(s)
                .runs
                .iter()
                .flat_map(|r| r.glyphs.iter().map(|g| g.y))
                .collect()
        };
        let (before, after) = (
            ys(&{
                let mut p = s.clone();
                p.paragraph_spacing = 0.0;
                p
            }),
            ys(&s),
        );
        let moved = before
            .iter()
            .zip(&after)
            .filter(|(b, a)| (*a - *b - gap).abs() < 1e-3)
            .count();
        let stayed = before
            .iter()
            .zip(&after)
            .filter(|(b, a)| (*a - *b).abs() < 1e-3)
            .count();
        assert_eq!(
            moved,
            "word".len(),
            "the second paragraph's letters move down"
        );
        assert_eq!(stayed + moved, before.len(), "and nothing else moves");
        // The ink moves with them.
        assert!(
            rasterize(&s).height as f32
                >= rasterize(&{
                    let mut p = s.clone();
                    p.paragraph_spacing = 0.0;
                    p
                })
                .height as f32
                    + gap
                    - 1.0
        );
        // Nonsense is no spacing.
        s.paragraph_spacing = f32::NAN;
        assert_eq!(set(&s).height, plain.height);
        s.paragraph_spacing = -3.0;
        assert_eq!(set(&s).height, plain.height);
    }

    #[test]
    fn a_tracked_paragraph_wraps_inside_its_width() {
        let mut s = spec("The quick brown fox jumps over the lazy dog", 20.0);
        s.width = 200.0;
        s.letter_spacing = 0.1;
        let lines = lines_of(&s, 1.0);
        assert!(lines.len() > 1);
        for (line, at) in &lines {
            let w = line_width(line, *at, &s, 1.0);
            assert!(
                w <= 200.0 + 0.01 || !line.contains(' '),
                "{line:?} is {w} wide, past the 200 it wraps at"
            );
        }
    }

    /// Tracking comes once a letter, not once a glyph: an "x" with a
    /// combining tilde, which the shipped face sets as two glyphs, is as
    /// wide tracked as the bare "x", and a synthesized bold widens it as
    /// much. The tilde was pushed off its letter by the tracking.
    /// A line under spaced letters runs on through a word in another colour,
    /// or another weight: it broke a letter's spacing wide at each end.
    #[test]
    fn a_line_under_spaced_letters_runs_through_a_styled_word() {
        let alone = {
            let mut s = spec("GRAND SALES TODAY", 60.0);
            s.letter_spacing = 0.2;
            let mut run = chitrakar_doc::StyleRun::over(6, 11);
            run.underline = Some(true);
            s.runs = vec![run];
            let bands = decoration_bands(&s, &layout(&s, 1.0), 1.0);
            assert_eq!(bands.len(), 1);
            bands[0].0
        };
        // A word with both lines among words with one: that one runs on, and
        // the other ends with the word.
        {
            let mut s = spec("GRAND SALES TODAY", 60.0);
            s.letter_spacing = 0.2;
            s.underline = true;
            let mut run = chitrakar_doc::StyleRun::over(6, 11);
            run.strike = Some(true);
            s.runs = vec![run];
            let bands = decoration_bands(&s, &layout(&s, 1.0), 1.0);
            assert_eq!(bands.len(), 4);
            let (under, strike) = (bands[1].0, bands[2].0);
            assert!((under[2] - bands[3].0[0]).abs() < 0.05);
            assert!((strike[2] - alone[2]).abs() < 0.05, "{strike:?} {alone:?}");
        }
        for (bold, strike) in [(None, false), (Some(true), false), (None, true)] {
            let mut s = spec("GRAND SALES TODAY", 60.0);
            s.letter_spacing = 0.2;
            s.underline = !strike;
            s.strike = strike;
            let mut run = chitrakar_doc::StyleRun::over(6, 11);
            run.bold = bold;
            run.fill = Some(chitrakar_color::AuthoredColor::Srgb {
                r: 1.0,
                g: 0.0,
                b: 0.0,
                a: 1.0,
            });
            s.runs = vec![run];
            let l = layout(&s, 1.0);
            let bands = decoration_bands(&s, &l, 1.0);
            assert_eq!(bands.len(), 3);
            if bold.is_none() && !strike {
                let past = bands[1].0[2] - alone[2];
                assert!(
                    (past - 12.0).abs() < 0.1,
                    "a word's own ends with it: {past}"
                );
            }
            for pair in bands.windows(2) {
                let (end, next) = (pair[0].0[2], pair[1].0[0]);
                assert!((next - end).abs() < 0.05, "{end} then {next}");
            }
        }
    }

    #[test]
    fn tracking_comes_once_a_letter() {
        for bold in [false, true] {
            let width = |text: &str| {
                let mut s = spec(text, 36.0);
                s.letter_spacing = 0.5;
                s.bold = bold;
                line_width(text, 0, &s, 1.0)
            };
            let (bare, marked) = (width("xxxx"), width("x\u{303}x\u{303}x\u{303}x\u{303}"));
            assert!(
                (bare - marked).abs() < 0.5,
                "bold {bold}: four x's set {bare} wide, four x\u{303}'s {marked}"
            );
        }
    }

    #[test]
    fn line_height_and_tracking_stretch_the_block() {
        let plain = spec("ab\ncd", 24.0);
        let (w0, h0) = measure(&plain);

        let mut tall = plain.clone();
        tall.line_height = 2.0;
        let (w1, h1) = measure(&tall);
        assert_eq!(w1, w0, "line spacing does not change the width");
        assert!(
            (h1 - h0 * 2.0).abs() < 1.0,
            "double spacing doubles the height: {h0} -> {h1}"
        );

        let mut tracked = plain.clone();
        tracked.letter_spacing = 0.25;
        let (w2, h2) = measure(&tracked);
        assert_eq!(h2, h0, "tracking does not change the height");
        // Two glyphs a line, so one gap a line: a quarter em at 24px.
        assert!(
            (w2 - w0 - 6.0).abs() < 0.5,
            "a quarter-em of tracking widens each line by six pixels: {w0} -> {w2}"
        );
        assert!(rasterize(&tracked).width >= w2.ceil() as u32 - 1);

        // A nonsense line height cannot collapse the block onto one line.
        let mut broken = plain.clone();
        broken.line_height = 0.0;
        assert!(measure(&broken).1 > 1.0);
    }

    #[test]
    fn a_minified_raster_keeps_every_line_and_every_alignment() {
        // Rasterizing below natural size is what happens whenever the
        // canvas is zoomed out, and it must not lose the parts of the
        // block that sit against its right and bottom edges.
        let mut block = spec("Hello there!\nhi", 48.0);
        for scale in [1.0f32, 0.779] {
            for align in [
                chitrakar_doc::TextAlign::Left,
                chitrakar_doc::TextAlign::Right,
            ] {
                block.align = align;
                let r = rasterize_at(&block, scale);
                let ink: f32 = (r.height / 2..r.height)
                    .flat_map(|y| (0..r.width).map(move |x| (x, y)))
                    .map(|(x, y)| r.sample(x, y))
                    .sum();
                assert!(
                    ink > 5.0,
                    "scale {scale}, {align:?}: the second line has {ink} ink"
                );
            }
        }
    }

    #[test]
    fn the_font_shapes_the_line_rather_than_the_characters() {
        // Shaping is the font's say over what the text becomes: two
        // letters can be one glyph, a pair can sit closer than their
        // advances add up to, and a base plus a combining mark is the same
        // as the precomposed letter. None of that falls out of walking
        // characters one at a time.
        let at = |t: &str| shape_line(t, 0, &spec(t, 40.0), 1.0);
        assert_eq!(at("fi").0.len(), 1, "fi is a ligature in DejaVu Sans");
        assert_eq!(at("office").0.len(), 4, "and so is ffi");
        let (_, av) = at("AV");
        let apart = at("A").1 + at("V").1;
        assert!(av < apart - 1.0, "AV is kerned closer: {av} vs {apart}");
        let composed = at("\u{e9}");
        let decomposed = at("e\u{301}");
        assert_eq!(decomposed.0.len(), 1, "e + combining acute is one glyph");
        assert_eq!(
            decomposed.0[0].id, composed.0[0].id,
            "and it is the same glyph as the precomposed letter"
        );
        // Spaced out, a line sets its letters apart, ligatures and all,
        // as a browser does (CSS turns them off under letter-spacing): a
        // ligature tracked as one glyph left the page narrower than the
        // same text in its own SVG.
        let mut tracked = spec("fi", 40.0);
        tracked.letter_spacing = 0.5;
        assert_eq!(shape_line("fi", 0, &tracked, 1.0).0.len(), 2);
    }

    #[test]
    fn the_shaper_and_the_rasterizer_agree_on_the_scale() {
        // Both read the same font, but each has its own idea of what one
        // pixel of "size" is. Set the shaper's advance against ab_glyph's
        // for the same glyph at the same size: they have to be the same
        // number, or every line is set loose against its own ink.
        let s = spec("", 40.0);
        let scaled = bundled().font.as_scaled(40.0);
        for ch in ['H', 'i', 'W', '.'] {
            let (glyphs, w) = shape_line(&ch.to_string(), 0, &s, 1.0);
            assert_eq!(glyphs.len(), 1);
            let expected = scaled.h_advance(scaled.glyph_id(ch));
            assert!(
                (w - expected).abs() < 0.05,
                "{ch}: shaped {w} vs ab_glyph {expected}"
            );
        }
    }

    /// Wrapping a block costs as much as its words, not its words times
    /// its paragraph: each word measured read the whole paragraph for a
    /// letter read leftward, and a page of text took seconds a keystroke.
    #[test]
    fn wrapping_a_long_paragraph_costs_its_length() {
        let timed = |words: usize| {
            let text = "lorem ipsum dolor sit amet ".repeat(words / 5);
            let mut s = spec(&text, 16.0);
            s.width = 500.0;
            let at = std::time::Instant::now();
            let lines = lines_of(&s, 1.0);
            assert!(lines.len() > 1);
            at.elapsed()
        };
        let _ = timed(500);
        // The least of some of each, taken turn about: a machine busy with
        // the rest of the workspace's tests only ever adds time, and taken
        // in turn both sizes share whatever else is running. Read three
        // times one size and then the other, a full run of the gate put
        // the ratio past its ceiling twice; five of each on a machine with
        // three times the work it has cores for did again, so it goes on
        // until both have had it to themselves for once.
        let (mut small, mut large) = (std::time::Duration::MAX, std::time::Duration::MAX);
        for _ in 0..60 {
            small = small.min(timed(1500));
            large = large.min(timed(6000));
            if large < small * 8 {
                break;
            }
        }
        let ratio = large.as_secs_f64() / small.as_secs_f64().max(1e-9);
        assert!(
            ratio < 8.0,
            "four times the words cost {ratio:.1} times as much ({small:?} against {large:?})"
        );
    }

    /// Any width between the least and the most breaks the block where its
    /// own wrap does, and one past either does not.
    #[test]
    fn a_wrap_says_the_room_it_has() {
        let black = AuthoredColor::Srgb {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 1.0,
        };
        let words = "The quick brown fox jumps over the lazy dog, and then it sleeps for a well-earned while under the old oak tree.";
        for (width, tracked) in (180..700)
            .step_by(37)
            .flat_map(|w| [(w, 0.0), (w, 0.05), (w, -0.02)])
        {
            let mut spec = chitrakar_doc::TextSpec::new(words, 32.0, black.clone());
            spec.width = width as f32;
            spec.letter_spacing = tracked;
            let breaks = |w: f32| {
                let at = chitrakar_doc::TextSpec {
                    width: w,
                    ..spec.clone()
                };
                lines_of(&at, 1.0)
                    .into_iter()
                    .map(|l| l.1)
                    .collect::<Vec<_>>()
            };
            // As a browser counts it, with the tracking after the last
            // letter in the line.
            let after = tracked * 32.0;
            let (least, most, _) = wrap_room(&spec).unwrap();
            let (least, most) = (least - after, most - after);
            let own = breaks(spec.width);
            assert!(least <= spec.width && spec.width <= most, "{width}");
            assert_eq!(breaks(least + 0.5), own, "{width}: {least}");
            assert_ne!(breaks(least - 0.5), own, "{width}: under {least}");
            if own.len() > 1 {
                assert_eq!(breaks(most - 0.5), own, "{width}: {most}");
                assert_ne!(breaks(most + 0.5), own, "{width}: over {most}");
            }
        }
    }

    /// And in a paragraph that reads leftward every line ends at the one
    /// right edge, the long word running out to the left of it.
    #[test]
    fn a_long_word_does_not_step_a_leftward_blocks_edge() {
        let black = AuthoredColor::Srgb {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 1.0,
        };
        let long = "שלום".repeat(7);
        let words = format!("שלום עולם טוב מאד לכל מי שקורא {long} עוד מילה טובה אחת ועוד");
        let mut spec = chitrakar_doc::TextSpec::new(&words, 48.0, black);
        spec.width = 330.0;
        spec.align = chitrakar_doc::TextAlign::Justify;
        let set = set(&spec);
        assert!(set.width > 390.0, "the word runs past: {}", set.width);
        let ends: Vec<f32> = set
            .lines
            .iter()
            .map(|l| l.x + l.width + l.gap * spread_spaces(&l.text) as f32)
            .collect();
        assert!(ends.len() > 3, "{ends:?}");
        for e in &ends {
            assert!((e - ends[0]).abs() < 0.5, "{ends:?}");
        }
    }

    /// A word too long for a justified block runs past its edge alone: the
    /// other lines are spread to the width it was given.
    #[test]
    fn a_long_word_does_not_widen_a_justified_block() {
        let black = AuthoredColor::Srgb {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 1.0,
        };
        let words = "We all met in our old internationalization hall and we ate a lot";
        let mut spec = chitrakar_doc::TextSpec::new(words, 48.0, black);
        spec.width = 330.0;
        spec.align = chitrakar_doc::TextAlign::Justify;
        let set = set(&spec);
        assert!(set.width > 390.0, "the word runs past: {}", set.width);
        let first = &set.lines[0];
        let end = first.width + first.gap * spread_spaces(&first.text) as f32;
        assert!((end - 330.0).abs() < 0.5, "{:?} ends at {end}", first.text);
        assert!(wrap_room(&spec).unwrap().2 > 390.0);
    }

    /// A line ends at a wide space as at a plain one, the space hanging past
    /// its edge: counted in it, a line that just fit came out a word short.
    #[test]
    fn a_wide_space_at_a_lines_end_hangs() {
        let black = AuthoredColor::Srgb {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 1.0,
        };
        let lines = |text: &str, width: f32| {
            let mut spec = chitrakar_doc::TextSpec::new(text, 48.0, black.clone());
            spec.width = width;
            let set = lines_of(&spec, 1.0);
            set.into_iter().map(|l| l.0).collect::<Vec<_>>()
        };
        let whole = chitrakar_doc::TextSpec::new("Soup of the day", 48.0, black.clone());
        let fits = measure(&whole).0 + 1.0;
        assert_eq!(
            lines("Soup of the day\t4.50 euro", fits),
            ["Soup of the", "day\t4.50 euro"],
            "a price goes down with the last word of its dish"
        );
        assert_eq!(
            lines("Soup of the day\u{2003}4.50 euro", fits),
            ["Soup of the day", "4.50 euro"]
        );
    }

    /// A no-break space takes its share of a justified line.
    #[test]
    fn a_no_break_space_spreads_with_the_rest() {
        let black = AuthoredColor::Srgb {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 1.0,
        };
        let words = "Le prix est de 1\u{A0}250\u{A0}€ pour les deux billets et le reste";
        let mut spec = chitrakar_doc::TextSpec::new(words, 32.0, black);
        spec.width = 420.0;
        spec.align = chitrakar_doc::TextAlign::Justify;
        let block = set(&spec);
        let line = block
            .lines
            .iter()
            .find(|l| l.text.contains('\u{A0}'))
            .unwrap();
        assert!(line.gap > 0.0);
        let spread = line.width + line.gap * spread_spaces(&line.text) as f32;
        assert!((spread - 420.0).abs() < 0.01, "{spread}");
        let last = placed(&spec);
        let right = last.runs[0].glyphs.iter().map(|g| g.x).fold(0.0, f32::max);
        assert!(right < 420.0, "the last letter starts inside: {right}");
    }

    #[test]
    fn wrapping_keeps_the_spaces_that_were_typed() {
        // Wrapping only ever moves words to the next line. An indent, or a
        // run of spaces inside a line, is what was typed and stays.
        let mut s = spec("    indented start", 20.0);
        s.width = 1000.0;
        assert_eq!(lines_only(&s, 1.0), vec!["    indented start"]);
        let mut runs = spec("a  b c", 20.0);
        runs.width = 1000.0;
        assert_eq!(lines_only(&runs, 1.0), vec!["a  b c"]);
        // At a cut, exactly the one separating space goes.
        let mut cut = spec("aa bb", 20.0);
        cut.width = line_width("aa", 0, &cut, 1.0) + 1.0;
        assert_eq!(lines_only(&cut, 1.0), vec!["aa", "bb"]);
        // Two spaces at a cut — after a full stop — hang on the line they
        // follow: no line begins with one, and none ends with one.
        for extra in [0.5, 4.0, 8.0] {
            let mut two = spec("aa.  bb.  cc", 20.0);
            two.width = line_width("aa.", 0, &two, 1.0) + extra;
            let lines = lines_only(&two, 1.0);
            assert_eq!(
                lines,
                vec!["aa.", "bb.", "cc"],
                "at {extra} past the first word"
            );
        }
    }

    /// Chinese and Japanese, written without spaces, wrap between their
    /// characters; a long Latin word still runs past the edge.
    /// The blocks `reads_leftward` and `arabic_number` look in before
    /// asking the table hold every character the table says reads
    /// leftward or is an Arabic number.
    #[test]
    fn the_quick_answers_for_direction_miss_nothing() {
        use unicode_bidi::BidiClass::*;
        for c in (0..=0x10FFFFu32).filter_map(char::from_u32) {
            let class = unicode_bidi::bidi_class(c);
            assert_eq!(
                reads_leftward(c),
                matches!(class, R | AL | RLE | RLO | RLI),
                "{c:?} U+{:04X}",
                c as u32
            );
            assert_eq!(arabic_number(c), class == AN, "U+{:04X}", c as u32);
        }
    }

    #[test]
    fn text_without_spaces_wraps_between_ideographs() {
        let text = "日本語の文章です。日本語の文章です。日本語の文章です。";
        let mut cjk = spec(text, 20.0);
        cjk.width = 80.0;
        let lines = lines_of(&cjk, 1.0);
        assert!(lines.len() > 2, "{lines:?}");
        let joined: String = lines.iter().map(|(l, _)| l.as_str()).collect();
        assert_eq!(joined, text, "every character on one line or another");
        for (line, at) in &lines {
            assert_eq!(&text[*at..*at + line.len()], line.as_str());
        }
    }

    /// A line neither begins with a closing stop or bracket nor ends
    /// with an opening one, as a browser keeps them (kinsoku shori), at
    /// every width.
    #[test]
    fn chinese_and_japanese_punctuation_keeps_its_side_of_a_break() {
        let text = "東京都は「日本」の首都です。（参考）日本語の文章です、そうです。";
        for width in [40.0, 60.0, 80.0, 100.0, 140.0] {
            let mut cjk = spec(text, 20.0);
            cjk.width = width;
            let lines = lines_of(&cjk, 1.0);
            let joined: String = lines.iter().map(|(l, _)| l.as_str()).collect();
            assert_eq!(joined, text);
            for (i, (line, _)) in lines.iter().enumerate() {
                if i > 0 {
                    assert!(
                        !line.chars().next().is_some_and(no_line_start),
                        "at {width}, a line starts with {line:?}: {lines:?}"
                    );
                }
                if i + 1 < lines.len() {
                    assert!(
                        !line.chars().next_back().is_some_and(no_line_end),
                        "at {width}, a line ends with {line:?}: {lines:?}"
                    );
                }
            }
        }
    }

    /// A word too long for what is left of its line is broken by its
    /// language, with a hyphen that is measured, drawn and placed, and is
    /// none of the text.
    #[test]
    fn words_are_broken_with_a_hyphen() {
        let black = || AuthoredColor::Srgb {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 1.0,
        };
        let mut s = TextSpec::new(
            "An extraordinary representation of international communication, \
             nevertheless characteristically incomprehensible to photographers.",
            20.0,
            black(),
        );
        s.width = 180.0;
        let whole = set(&s);
        assert!(whole.lines.iter().all(|l| !l.hyphen));
        for align in [
            chitrakar_doc::TextAlign::Left,
            chitrakar_doc::TextAlign::Right,
            chitrakar_doc::TextAlign::Justify,
        ] {
            s.align = align;
            s.hyphens = "en".into();
            let block = set(&s);
            let broken = block.lines.iter().filter(|l| l.hyphen).count();
            assert!(broken >= 2, "{align:?}: {broken}");
            assert!(block.lines.len() <= whole.lines.len());
            let told: String = placed(&s)
                .runs
                .iter()
                .flat_map(|r| r.glyphs.iter().map(|g| g.text.clone()))
                .collect();
            assert_eq!(told.matches('\u{AD}').count(), broken);
            let letters = |t: &str| t.replace([' ', '\u{AD}'], "");
            assert_eq!(letters(&told), letters(&s.text));
            let l = layout(&s, 1.0);
            for (k, line) in block.lines.iter().enumerate() {
                let spaces = spread_spaces(&line.text) as f32;
                let (glyphs, start, _) = set_line(&s, &l, k, 1.0);
                let last = glyphs.last().unwrap();
                let end = start + last.x + last.advance;
                let wide = line.x + line.width + line.gap * spaces;
                assert!((end - wide).abs() < 0.01, "{k}: {end} {wide}");
                assert!(wide <= 180.01, "{k}: {wide}");
                if line.hyphen && align == chitrakar_doc::TextAlign::Justify && spaces > 0.0 {
                    assert!((wide - 180.0).abs() < 0.01, "{k}: {wide}");
                }
            }
            // The caret past a broken line's last letter is before its hyphen.
            let carets = caret_lines(&s);
            assert!(carets.iter().all(|v| v.is_finite()));
        }
        // No more than three lines running.
        s.text = "incomprehensibilities ".repeat(40);
        s.width = 130.0;
        s.hyphens = "en".into();
        assert!(set(&s).lines.len() > 20);
        s.text = "photographers representation international ".repeat(20);
        s.width = 210.0;
        let mut ladder = 0;
        for line in set(&s).lines {
            ladder = if line.hyphen { ladder + 1 } else { 0 };
            assert!(ladder <= 3);
        }
        // And a soft hyphen shows one where the line ends at it, in any.
        let mut soft = TextSpec::new("pre extra\u{AD}ordinary", 20.0, black());
        soft.width = 110.0;
        let block = set(&soft);
        assert_eq!(block.lines.len(), 2, "{}", block.lines[0].text);
        assert!(block.lines[0].hyphen && !block.lines[1].hyphen);
    }

    /// A line may end after spaces other than the plain one, after a soft
    /// hyphen, and at hyphens and dashes between words, as a browser
    /// breaks them; a word with nowhere to end still holds together.
    #[test]
    fn lines_end_at_other_spaces_hyphens_and_dashes() {
        let words = [
            "column", "narrow", "booklet", "setting", "typeface", "margins",
        ];
        for join in [
            "\u{2002}", "\u{2009}", "\t", "\u{200B}", "\u{00AD}", "-", "\u{2014}", "\u{2013}",
        ] {
            let text = words.join(join).repeat(2);
            let mut s = spec(&text, 24.0);
            s.width = 200.0;
            let lines = lines_of(&s, 1.0);
            assert!(lines.len() > 2, "{join:?}: {lines:?}");
            for (line, at) in &lines {
                assert_eq!(&text[*at..*at + line.len()], line.as_str());
                let w = line_width(line, *at, &s, 1.0);
                assert!(w <= 200.5, "{join:?}: {line:?} is {w} wide");
            }
        }
        // An en dash ends a line and never begins one.
        let text = "In 1990\u{2013}2000 we grew; from 2001\u{2013}2010 we shrank. Pages 12\u{2013}14, then 15\u{2013}17 and 20\u{2013}25.";
        for width in [79.0, 109.0, 120.0, 178.0, 355.0] {
            let mut s = spec(text, 24.0);
            s.width = width;
            for (line, _) in lines_of(&s, 1.0).iter().skip(1) {
                assert!(!line.starts_with('\u{2013}'), "at {width}: {line:?}");
            }
        }
    }

    /// Where a browser ends a line inside a word, and where it does not:
    /// each of these is what Chromium makes of the word in a box too narrow
    /// for any of it (the box typed in over the block, which has to break
    /// it as the page does or its caret stands in another word).
    #[test]
    fn a_word_ends_a_line_where_a_browser_ends_one() {
        for word in [
            "and/or",
            "why?|no",
            "why?!",
            "yes!no",
            "(maybe)so",
            "so(maybe)",
            "(a)|(b)",
            "http://ab.cd/ef/gh?|x=1&y=2",
            "it's",
            "US$5",
            "well-|known",
            "1990-|2000",
            "555-|1234",
            "-5",
            "a-|5",
            "(-5)",
            "a|—|b",
            "a–|b",
            "1990–|2000",
            "“q”x",
            "«oui»x",
            "—“q”",
            "…|so",
            "wait…|what",
            "word…",
            "word…,",
            "a-|-|b",
            "hello-",
            "é-|è",
            "été/|été",
            "foo\u{2011}bar",
            "😀|😀|😀",
            "x|😀|y",
            "👨‍👩‍👧|👍🏽",
            "❤️|❤️",
            "🇫🇷|🇩🇪|🇮🇳",
            "«😀»",
            "★★★",
            "a→b",
            "日|本|語",
            "a|日|b",
            "様々|な",
            "京|都-|神|戸",
            "日|本/|語",
            "￥5|円",
            "他|说|“你|好”|吗",
            "说“ab”吗",
            "说|«你»|吗",
            "说\"你|好\"吗",
            "ﾊﾞ",
            "x-|é",
            "שלום-|עולם",
        ] {
            let mut s = spec(&word.replace('|', ""), 24.0);
            s.width = 1.0;
            assert_eq!(lines_only(&s, 1.0).join("|"), word);
        }
    }

    /// Chinese after a Latin word fills the rest of that word's line, as
    /// a browser's does, rather than starting a line of its own.
    #[test]
    fn ideographs_after_a_word_fill_its_line() {
        let text = "Hi 日本語の文章です日本語の文章です";
        let mut cjk = spec(text, 20.0);
        let (one, _) = measure(&spec("Hi 日本語", 20.0));
        cjk.width = one + 1.0;
        let lines = lines_of(&cjk, 1.0);
        assert!(lines[0].0.starts_with("Hi 日"), "{lines:?}");
        let joined: String = lines.iter().map(|(l, _)| l.as_str()).collect();
        assert_eq!(
            joined.replacen("Hi ", "Hi", 1),
            text.replacen("Hi ", "Hi", 1)
        );
    }

    /// A long paragraph without spaces is wrapped a line at a time from
    /// what is near the line, and every line but the last is full: the
    /// same lines as measuring the whole rest of it each time gave.
    #[test]
    fn a_long_paragraph_of_ideographs_wraps_line_by_line() {
        let text: String = "日本語の文章です。".repeat(300);
        let mut cjk = spec(&text, 20.0);
        cjk.width = 200.0;
        let lines = lines_of(&cjk, 1.0);
        let joined: String = lines.iter().map(|(l, _)| l.as_str()).collect();
        assert_eq!(joined, text);
        let (one, _) = measure(&spec("日", 20.0));
        for (line, at) in &lines[..lines.len() - 1] {
            let w = line_width(line, *at, &cjk, 1.0);
            assert!(
                w <= 200.0 + 0.01 && w > 200.0 - 3.0 * one,
                "{line:?} is {w} wide"
            );
        }
    }

    #[test]
    fn a_width_wraps_words_and_holds_the_block_to_it() {
        let loose = spec("the quick brown fox jumps over the lazy dog", 20.0);
        let (w0, h0) = measure(&loose);
        let mut wrapped = loose.clone();
        wrapped.width = w0 / 3.0;
        let (w1, h1) = measure(&wrapped);
        assert!(
            (w1 - w0 / 3.0).abs() < 0.01,
            "the block is exactly as wide as it was told: {w1} vs {}",
            w0 / 3.0
        );
        assert!(
            h1 >= h0 * 3.0,
            "and three times as tall, or more: {h0} -> {h1}"
        );
        assert_eq!(lines_only(&wrapped, 1.0).len() as f32 * h0, h1);
        // Every wrapped line fits, and no word was cut in half.
        for line in lines_only(&wrapped, 1.0) {
            assert!(
                line_width(&line, 0, &wrapped, 1.0) <= w1 + 0.01,
                "{line:?} overflows"
            );
            assert!(!line.starts_with(' ') && !line.ends_with(' '));
        }
        assert_eq!(
            lines_only(&wrapped, 1.0).join(" "),
            loose.text,
            "the words are all still there, in order"
        );
        // A word longer than the width stands alone and overhangs.
        let mut narrow = spec("antidisestablishmentarianism ok", 20.0);
        narrow.width = 30.0;
        let lines = lines_only(&narrow, 1.0);
        assert_eq!(lines, vec!["antidisestablishmentarianism", "ok"]);
        assert!(measure(&narrow).0 > 30.0, "the block overhangs for it");
        // Explicit newlines still break, inside a wrapping block too.
        let mut both = spec("a b\nc", 20.0);
        both.width = 1000.0;
        assert_eq!(lines_only(&both, 1.0), vec!["a b", "c"]);
        // And ink lands on the later lines.
        let r = rasterize(&wrapped);
        let lower: f32 = (r.height * 2 / 3..r.height)
            .flat_map(|y| (0..r.width).map(move |x| (x, y)))
            .map(|(x, y)| r.sample(x, y))
            .sum();
        assert!(lower > 5.0, "the last third of the block has ink");
    }

    #[test]
    fn a_registered_face_sets_the_blocks_that_name_it() {
        // Bold is wider than regular for the same words; a name nothing
        // answers to falls back to the bundled face rather than failing.
        let bold = include_bytes!("../../../app/public/fonts/DejaVuSans-Bold.ttf");
        register_font("Test Bold", bold.to_vec()).unwrap();
        assert!(font_names().contains(&"Test Bold".to_string()));
        let regular = spec("Hello there", 32.0);
        let mut heavy = regular.clone();
        heavy.font = "Test Bold".into();
        let (w0, _) = measure(&regular);
        let (w1, _) = measure(&heavy);
        assert!(w1 > w0 * 1.05, "bold is wider: {w0} -> {w1}");
        let mut missing = regular.clone();
        missing.font = "No Such Face".into();
        assert_eq!(measure(&missing), measure(&regular), "unknown falls back");
        assert!(register_font("junk", vec![1, 2, 3]).is_err());
    }

    /// Where a raster's ink sits horizontally, as its centre of mass over
    /// the rows `y0..y1`.
    fn ink_centre(r: &TextRaster, y0: u32, y1: u32) -> f32 {
        let (mut sum, mut n) = (0.0, 0.0);
        for y in y0..y1 {
            for x in 0..r.width {
                let c = r.sample(x, y);
                sum += c * (x as f32 + 0.5);
                n += c;
            }
        }
        sum / n.max(1e-6)
    }

    /// The rows that carry ink, as `first..last + 1`.
    fn ink_rows(r: &TextRaster) -> (u32, u32) {
        let inked = |y: u32| (0..r.width).any(|x| r.sample(x, y) > 0.1);
        let first = (0..r.height).find(|&y| inked(y)).unwrap_or(0);
        let last = (0..r.height).rev().find(|&y| inked(y)).unwrap_or(0);
        (first, last + 1)
    }

    /// A glyph drawn from a kept outline is the glyph drawn from one read
    /// out of the font, to the bit, and the second time a glyph is asked
    /// for (from what was kept) is the first: upright, leaned for an
    /// italic the face has no oblique for, set along a ring so each glyph
    /// is turned, at two sizes and a fraction of a pixel off the grid.
    /// A tab is set as a space, not as the box a missing glyph is.
    /// Arabic-Indic digits read left to right, as every number does:
    /// left to the shaper's guess by their script they were set "٣٢١".
    #[test]
    fn arabic_indic_digits_are_set_left_to_right() {
        let fonts = bundled();
        for digits in ["١٢٣", "۱۲۳", "2026 - ٢٠٢٦"] {
            let out = shaped(fonts, &fonts.face, digits, ("", ""), true, false, &[]);
            let clusters: Vec<u32> = out.iter().map(|g| g.cluster).collect();
            assert!(
                clusters.windows(2).all(|w| w[0] <= w[1]),
                "{digits}: {clusters:?}"
            );
        }
    }

    /// Groups of Arabic-Indic digits with spaces between, in a line that
    /// reads rightward, run leftward as a whole, as the bidi rules (and
    /// every browser, so our own SVG) set them: "١٢ ٣٤" is "٣٤ ١٢" on the
    /// page. Each group still reads rightward inside.
    #[test]
    fn arabic_indic_number_groups_run_leftward() {
        let line = "١٢ ٣٤";
        let s = spec(line, 20.0);
        let order = in_reading_order_in(line, 0, &s, None);
        let starts: Vec<usize> = order.iter().map(|p| p.0).collect();
        assert_eq!(starts, vec![5, 4, 0], "{order:?}");
        assert!(
            !order[0].3 && !order[2].3,
            "each group reads rightward inside"
        );
        // European digits are left as they are.
        let plain = "12 34";
        let order = in_reading_order_in(plain, 0, &spec(plain, 20.0), None);
        assert_eq!(order.len(), 1);
    }

    #[test]
    fn a_tab_is_set_as_a_space() {
        let fonts = bundled();
        let tab = shaped(fonts, &fonts.face, "a\tb", ("", ""), true, false, &[]);
        let space = shaped(fonts, &fonts.face, "a b", ("", ""), true, false, &[]);
        assert!(tab.iter().all(|g| g.glyph != 0), "no missing glyph");
        assert_eq!(
            tab.iter().map(|g| (g.glyph, g.cluster)).collect::<Vec<_>>(),
            space
                .iter()
                .map(|g| (g.glyph, g.cluster))
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn a_glyph_from_a_kept_outline_is_the_glyph() {
        let upright = spec("Kept glyphs, kept again.", 23.0);
        let mut italic = upright.clone();
        italic.italic = true;
        let mut ring = upright.clone();
        ring.along = Some(VectorShape::Ellipse { rx: 60.0, ry: 40.0 });
        // And another face, drawn between the others' turns, so an
        // outline kept for one face is never handed to another: the same
        // glyph number is another letter there.
        const MONO: &[u8] = include_bytes!("../../../app/public/fonts/DejaVuSansMono.ttf");
        register_font("Kept Test Mono", MONO.to_vec()).unwrap();
        let mut mono = upright.clone();
        mono.font = "Kept Test Mono".into();
        let draw = |keep: bool, s: &TextSpec, scale: f32, phase: [f32; 2]| {
            KEEP_OUTLINES.with(|k| k.set(keep));
            let r = rasterize_on_grid(s, scale, phase);
            KEEP_OUTLINES.with(|k| k.set(true));
            r
        };
        let mut inked = 0;
        for (what, s) in [
            ("upright", &upright),
            ("in another face", &mono),
            ("leaned", &italic),
            ("on a ring", &ring),
        ] {
            for (scale, phase) in [(1.0, [0.0, 0.0]), (2.37, [0.31, 0.77])] {
                let read = draw(false, s, scale, phase);
                // Twice kept: the first fills what is kept, the second
                // draws from it.
                for _ in 0..2 {
                    let kept = draw(true, s, scale, phase);
                    assert_eq!(
                        (kept.width, kept.height),
                        (read.width, read.height),
                        "{what}"
                    );
                    for (i, (a, b)) in kept.coverage.iter().zip(&read.coverage).enumerate() {
                        assert_eq!(
                            a.to_bits(),
                            b.to_bits(),
                            "{what} at {scale}: texel {i} is {a} from a kept outline, {b} read"
                        );
                    }
                }
                inked += read.coverage.iter().filter(|c| **c > 0.0).count();
            }
        }
        assert!(inked > 1000, "and glyphs were drawn ({inked})");
    }

    /// A letter whose ink reaches past the block's box — a J's hook left
    /// of where the line starts — is drawn whole: the raster reaches
    /// past the box, and it was cut there, sliced flat.
    #[test]
    fn a_letter_reaching_past_the_box_is_drawn_whole() {
        let j = spec("Jjy", 80.0);
        let r = rasterize(&j);
        let left_of_box = (-r.origin.0).round() as u32;
        assert!(left_of_box > 0, "the raster reaches left of the box");
        let inked_left = (0..r.height)
            .any(|y| (0..left_of_box).any(|x| r.coverage[(y * r.width + x) as usize] > 0.1));
        assert!(inked_left, "and the hook's ink is there, left of the box");
        // The box it is said to be is the letters' advances, as before.
        assert_eq!(bounds(&j)[0], 0.0);
    }

    /// An italic run in an upright block is given the room an italic
    /// block is: asked of the block alone, the top of a leaning "d" at
    /// the end of the line was cut off flat.
    /// An Arabic word with its middle set larger keeps its letters joined:
    /// the larger stretch is shaped apart, and with nothing either side of
    /// it the letters each side took their final and isolated forms.
    #[test]
    fn a_word_styled_in_its_middle_stays_joined() {
        let word = "مرحبا";
        let ids = |s: &TextSpec| -> Vec<u16> {
            // The glyphs, whatever order the runs are drawn in: a letter
            // in another form is another glyph.
            let mut out: Vec<u16> = placed(s)
                .runs
                .iter()
                .flat_map(|r| r.glyphs.iter().map(|g| g.id))
                .collect();
            out.sort();
            out
        };
        let plain = spec(word, 40.0);
        let (from, to) = (
            word.char_indices().nth(2).unwrap().0,
            word.char_indices().nth(4).unwrap().0,
        );
        let mut middle = plain.clone();
        middle.runs = vec![chitrakar_doc::StyleRun {
            size: Some(60.0),
            ..chitrakar_doc::StyleRun::over(from, to)
        }];
        assert_eq!(ids(&middle), ids(&plain), "the same joining forms");
    }

    #[test]
    fn an_italic_run_has_room_for_its_lean() {
        let mut block = spec("Hold", 80.0);
        block.italic = true;
        let mut run = spec("Hold", 80.0);
        run.runs = vec![chitrakar_doc::StyleRun {
            italic: Some(true),
            ..chitrakar_doc::StyleRun::over(0, 4)
        }];
        assert_eq!(
            rasterize(&run).width,
            rasterize(&block).width,
            "the run's block is as wide as the italic block"
        );
    }

    #[test]
    fn italic_leans_the_glyphs_when_no_oblique_face_exists() {
        let upright = spec("l", 48.0);
        let mut italic = upright.clone();
        italic.italic = true;
        let (up, lean) = (rasterize(&upright), rasterize(&italic));
        assert!(
            lean.width > up.width,
            "the block makes room for the lean ({} > {})",
            lean.width,
            up.width
        );
        assert_eq!(
            (measure(&italic).0 + 2.0 * ink_overhang(&italic).ceil()).ceil() as u32,
            lean.width,
            "and measures as wide as it rasterizes, with room either side"
        );
        let tilt = |r: &TextRaster| {
            let (y0, y1) = ink_rows(r);
            let third = (y1 - y0) / 3;
            ink_centre(r, y0, y0 + third) - ink_centre(r, y1 - third, y1)
        };
        assert!(
            tilt(&up).abs() < 0.5,
            "a stem stands straight ({})",
            tilt(&up)
        );
        assert!(
            tilt(&lean) > 3.0,
            "and its top sits right of its foot once italic ({})",
            tilt(&lean)
        );
    }

    #[test]
    fn italic_takes_a_registered_oblique_face_over_a_synthesized_lean() {
        const MONO: &[u8] = include_bytes!("../../../app/public/fonts/DejaVuSansMono.ttf");
        const OBLIQUE: &[u8] =
            include_bytes!("../../../app/public/fonts/DejaVuSansMono-Oblique.ttf");
        register_font("Mono Test", MONO.to_vec()).unwrap();
        register_font("Mono Test Oblique", OBLIQUE.to_vec()).unwrap();

        let mut italic = spec("Slant", 32.0);
        italic.font = "Mono Test".into();
        italic.italic = true;
        let mut oblique = italic.clone();
        oblique.font = "Mono Test Oblique".into();
        oblique.italic = false;
        let drawn = rasterize(&oblique);
        assert_eq!(
            rasterize(&italic).coverage,
            drawn.coverage,
            "the oblique face is used as it is"
        );
        let mut twice = oblique.clone();
        twice.italic = true;
        assert_eq!(
            rasterize(&twice).coverage,
            drawn.coverage,
            "an italic set in the oblique face itself is not leaned again"
        );

        let mut upright = oblique.clone();
        upright.font = "Mono Test".into();
        assert_ne!(
            rasterize(&upright).coverage,
            drawn.coverage,
            "while the upright face is its own face"
        );
        assert_eq!(
            measure(&upright).0.ceil(),
            measure(&oblique).0.ceil(),
            "and a real oblique needs no room past the glyphs' own advances"
        );
    }

    /// Nothing answers to "DejaVu Sans Bold" in this crate's tests, so a
    /// bold block is thickened by the rasterizer: the same letter, wider,
    /// with more ink in it, and measuring as wide as it draws.
    #[test]
    fn bold_thickens_the_glyphs_when_no_bold_face_exists() {
        let plain = spec("lll", 48.0);
        let mut bold = plain.clone();
        bold.bold = true;
        let (light, heavy) = (rasterize(&plain), rasterize(&bold));
        assert!(
            heavy.width > light.width,
            "the block makes room for the weight ({} > {})",
            heavy.width,
            light.width
        );
        assert_eq!(
            (measure(&bold).0 + 2.0 * ink_overhang(&bold).ceil()).ceil() as u32,
            heavy.width,
            "and measures as wide as it rasterizes, with room either side"
        );
        assert_eq!(
            ink_rows(&light),
            ink_rows(&heavy),
            "a bold is no taller: the weight goes on sideways"
        );
        let ink = |r: &TextRaster| r.coverage.iter().sum::<f32>();
        assert!(
            ink(&heavy) > ink(&light) * 1.2,
            "and there is a good deal more of it ({} vs {})",
            ink(&heavy),
            ink(&light)
        );
        // The stems are wider, not just further apart: the widest run of
        // inked pixels across the middle row grows.
        let stem = |r: &TextRaster| {
            let y = r.height / 2;
            let (mut best, mut run) = (0u32, 0u32);
            for x in 0..r.width {
                run = if r.sample(x, y) > 0.5 { run + 1 } else { 0 };
                best = best.max(run);
            }
            best
        };
        assert!(
            stem(&heavy) > stem(&light),
            "stem {} vs {}",
            stem(&heavy),
            stem(&light)
        );
    }

    /// A registered bold cut is used as it is rather than smeared, and a
    /// bold set directly in one is not thickened a second time.
    #[test]
    fn bold_takes_a_registered_bold_face_over_a_thickening() {
        const SANS: &[u8] = include_bytes!("../../../app/public/fonts/DejaVuSansMono.ttf");
        const BOLD: &[u8] = include_bytes!("../../../app/public/fonts/DejaVuSans-Bold.ttf");
        register_font("Weight Test", SANS.to_vec()).unwrap();
        register_font("Weight Test Bold", BOLD.to_vec()).unwrap();

        let mut asked = spec("Heavy", 32.0);
        asked.font = "Weight Test".into();
        asked.bold = true;
        let mut cut = asked.clone();
        cut.font = "Weight Test Bold".into();
        cut.bold = false;
        let drawn = rasterize(&cut);
        assert_eq!(
            rasterize(&asked).coverage,
            drawn.coverage,
            "the bold cut is used as it is"
        );
        let mut twice = cut.clone();
        twice.bold = true;
        assert_eq!(
            rasterize(&twice).coverage,
            drawn.coverage,
            "and a bold set in the bold face itself is not thickened again"
        );
        assert_eq!(
            faces_used(&asked),
            ["Weight Test", "Weight Test Bold"],
            "the twin has to travel with the file"
        );
    }

    /// The cuts of a family named as its files are: "Acme-Regular" is made
    /// bold in "Acme-Bold", which is bold already, and its italic is
    /// "Acme-BoldItalic".
    #[test]
    fn a_family_named_as_its_files_are_finds_its_cuts() {
        const SANS: &[u8] = include_bytes!("../../../app/public/fonts/DejaVuSansMono.ttf");
        const BOLD: &[u8] = include_bytes!("../../../app/public/fonts/DejaVuSans-Bold.ttf");
        const SERIF: &[u8] = include_bytes!("../../../app/public/fonts/DejaVuSerif.ttf");
        register_font("Files-Regular", SANS.to_vec()).unwrap();
        register_font("Files-Bold", BOLD.to_vec()).unwrap();
        let set = |font: &str, bold: bool, italic: bool| {
            let mut spec = spec("Heavy", 32.0);
            spec.font = font.into();
            (spec.bold, spec.italic) = (bold, italic);
            let s = setting(&spec);
            (s.twin.map(|t| t.to_string()), s.lean, s.thicken)
        };
        let twin = |name: &str| Some(name.to_string());
        assert_eq!(
            set("Files-Regular", true, false),
            (twin("Files-Bold"), false, false)
        );
        assert_eq!(set("Files-Bold", true, false), (None, false, false));
        // No bold italic yet: the bold, leaned.
        assert_eq!(set("Files-Bold", false, true), (None, true, false));
        assert_eq!(
            set("Files-Regular", true, true),
            (twin("Files-Bold"), true, false)
        );
        register_font("Files-BoldItalic", SERIF.to_vec()).unwrap();
        for (font, bold, italic) in [
            ("Files-Regular", true, true),
            ("Files-Bold", false, true),
            ("Files-Bold", true, true),
        ] {
            assert_eq!(
                set(font, bold, italic),
                (twin("Files-BoldItalic"), false, false),
                "{font} {bold} {italic}"
            );
        }
        // A letter its cut has none for is made from the face itself, and
        // the rest of the words are the cut's still.
        register_font("Wide", FONT_BYTES.to_vec()).unwrap();
        const OBLIQUE: &[u8] =
            include_bytes!("../../../app/public/fonts/DejaVuSansMono-Oblique.ttf");
        register_font("Wide Italic", OBLIQUE.to_vec()).unwrap();
        let mut words = spec("\u{633}\u{644} ok", 32.0);
        words.font = "Wide".into();
        words.italic = true;
        let faces = |words: &TextSpec| -> Vec<(String, bool, String)> {
            let said = |r: &PlacedRun| r.glyphs.iter().map(|g| g.text.as_str()).collect();
            placed(words)
                .runs
                .iter()
                .map(|r| (r.face.name.clone(), r.lean > 0.0, said(r)))
                .collect()
        };
        let own = |lean: bool, text: &str| ("Wide".to_string(), lean, text.to_string());
        let cut = |text: &str| ("Wide Italic".to_string(), false, text.to_string());
        // (Read leftward, the Arabic stands last.)
        assert_eq!(faces(&words), [cut("ok "), own(true, "\u{644}\u{633}")]);
        assert!(placed(&words).runs[1].glyphs.iter().all(|g| g.id != 0));
        let mut one = words.clone();
        one.text = "a\u{633}b".into();
        let drawn = faces(&one);
        assert_eq!(drawn, [cut("a"), own(true, "\u{633}"), cut("b")]);
        words.runs = vec![chitrakar_doc::StyleRun {
            start: 5,
            end: 7,
            fill: None,
            bold: Some(false),
            italic: None,
            underline: None,
            strike: None,
            font: None,
            size: None,
            baseline: None,
            list: None,
            letter_spacing: None,
            align: None,
        }];
        let last = faces(&words).pop();
        assert_eq!(last, Some(own(true, "\u{644}\u{633}")));
        // A family whose own name ends in none of these is what it is.
        assert_eq!(cut_of("Acme"), ("Acme", false, false));
        assert_eq!(
            cut_of("Acme-SemiBold"),
            ("Acme-SemiBold", false, false),
            "nor is a semi-bold a bold"
        );
        assert_eq!(cut_of(" Bold"), (" Bold", false, false));
    }

    /// A font file cut short is refused, not taken and then drawn from as
    /// though it held no letters.
    #[test]
    fn a_font_file_cut_short_is_refused() {
        const MONO: &[u8] = include_bytes!("../../../app/public/fonts/DejaVuSansMono.ttf");
        for part in [20, 50, 70] {
            let cut = MONO[..MONO.len() * part / 100].to_vec();
            assert!(register_font("Cut short", cut).is_err(), "{part}%");
        }
        assert!(!has_font("Cut short"));
        register_font("Not cut short", MONO.to_vec()).unwrap();
    }

    /// Asked for both when the family has only the italic, the italic cut
    /// is used and the weight is added on top — nearer the request than
    /// falling back to the upright.
    #[test]
    fn bold_italic_takes_what_the_family_has_and_supplies_the_rest() {
        const MONO: &[u8] = include_bytes!("../../../app/public/fonts/DejaVuSansMono.ttf");
        const OBLIQUE: &[u8] =
            include_bytes!("../../../app/public/fonts/DejaVuSansMono-Oblique.ttf");
        register_font("Both Test", MONO.to_vec()).unwrap();
        register_font("Both Test Oblique", OBLIQUE.to_vec()).unwrap();

        let mut both = spec("Wide", 32.0);
        both.font = "Both Test".into();
        both.bold = true;
        both.italic = true;
        assert_eq!(
            faces_used(&both),
            ["Both Test", "Both Test Oblique"],
            "the oblique cut carries the lean"
        );
        let mut italic = both.clone();
        italic.bold = false;
        assert!(
            measure(&both).0 > measure(&italic).0,
            "and the weight is put on over it"
        );
        // Nothing was leaned twice: the oblique face's own lean is all
        // there is, so the block is no wider than the room a real
        // oblique needs plus the weight.
        let mut plain = italic.clone();
        plain.italic = false;
        plain.font = "Both Test Oblique".into();
        assert!(
            (measure(&italic).0 - measure(&plain).0).abs() < 0.01,
            "no synthesized lean on top of a real one"
        );
    }

    /// The weight a synthesized bold puts on is calibrated against a real
    /// cut, not guessed: set beside DejaVu Sans Bold, the thickened
    /// upright sets to the same length and carries most of the extra ink.
    /// A faux bold that is too light reads as a smudge and one that is
    /// too heavy fills in the counters, so this is worth holding.
    #[test]
    fn a_synthesized_bold_is_set_to_the_weight_of_a_real_one() {
        const BOLD: &[u8] = include_bytes!("../../../app/public/fonts/DejaVuSans-Bold.ttf");
        register_font("Weigh Against", BOLD.to_vec()).unwrap();
        let plain = spec("Hamburgefonstiv", 40.0);
        let mut synth = plain.clone();
        synth.bold = true;
        let mut real = plain.clone();
        real.font = "Weigh Against".into();

        let (w_plain, w_synth, w_real) = (measure(&plain).0, measure(&synth).0, measure(&real).0);
        assert!(
            (w_synth - w_real).abs() < w_real * 0.03,
            "sets to the same length: plain {w_plain:.1}, synthesized {w_synth:.1}, real {w_real:.1}"
        );
        let ink = |s: &TextSpec| rasterize(s).coverage.iter().sum::<f32>();
        let (i_plain, i_synth, i_real) = (ink(&plain), ink(&synth), ink(&real));
        let put_on = (i_synth - i_plain) / (i_real - i_plain);
        assert!(
            (0.5..1.0).contains(&put_on),
            "and puts on most of the weight, not all of it and not a hint: \
             {put_on:.2} of it ({i_plain:.0} -> {i_synth:.0} against {i_real:.0})"
        );
    }

    const RED: AuthoredColor = AuthoredColor::Srgb {
        r: 1.0,
        g: 0.0,
        b: 0.0,
        a: 1.0,
    };

    fn coloured(spec: &TextSpec, start: usize, end: usize) -> TextSpec {
        let mut out = spec.clone();
        let mut run = chitrakar_doc::StyleRun::over(start, end);
        run.fill = Some(RED);
        out.runs = vec![run];
        out
    }

    /// Letters coloured one by one still kern with their neighbours: a
    /// colour moves no letter, so the face is asked about the pairs
    /// across where the runs meet. Shaped run by run, "AVATAR" with every
    /// other letter red was a twentieth wider than plain, and a block
    /// just wide enough for it wrapped once coloured.
    #[test]
    fn coloured_letters_keep_their_kerning() {
        let plain = spec("AVATAR WAVE Today", 60.0);
        let mut striped = plain.clone();
        striped.runs = (0..plain.text.len())
            .step_by(2)
            .map(|i| {
                let mut run = chitrakar_doc::StyleRun::over(i, i + 1);
                run.fill = Some(RED);
                run
            })
            .collect();
        let width = |s: &TextSpec| shape_line(&s.text, 0, s, 1.0).1;
        let (was, now) = (width(&plain), width(&striped));
        assert!((was - now).abs() < 0.01, "plain {was}, coloured {now}");
        // And each letter is still drawn in its own colour.
        let (glyphs, _) = shape_line(&striped.text, 0, &striped, 1.0);
        let reds = glyphs.iter().filter(|g| g.run.is_some()).count();
        assert_eq!(reds, 9, "every other of seventeen letters");
        // A rise or another size still sets a run apart.
        let mut raised = plain.clone();
        let mut run = chitrakar_doc::StyleRun::over(1, 2);
        run.size = Some(30.0);
        raised.runs = vec![run];
        assert!(width(&raised) < was - 5.0, "a smaller V is narrower");
    }

    /// A letter of a ligature coloured on its own still shows its colour:
    /// shaped with its neighbour, the face joined "fi" into one glyph,
    /// which wore the f's look, and the red i was nowhere.
    #[test]
    fn a_coloured_letter_of_a_ligature_keeps_its_colour() {
        let plain = spec("fi fl", 40.0);
        let (joined, _) = shape_line(&plain.text, 0, &plain, 1.0);
        assert!(
            joined.len() < 5,
            "the face joins them: {} glyphs",
            joined.len()
        );
        let red_i = coloured(&plain, 1, 2);
        let (glyphs, _) = shape_line(&red_i.text, 0, &red_i, 1.0);
        assert!(
            glyphs.iter().any(|g| g.run == Some(0)),
            "the i is drawn red"
        );
        let red_f = coloured(&plain, 0, 1);
        let (glyphs, _) = shape_line(&red_f.text, 0, &red_f, 1.0);
        let reds = glyphs.iter().filter(|g| g.run == Some(0)).count();
        assert_eq!(reds, 1, "and only the f when the f is");
    }

    /// A change of colour inside a word leaves the word as the script
    /// sets it: Arabic still joins with its vowel marks coloured, and a
    /// line of coloured letters keeps its kerning however its ligatures
    /// fall — shaped apart where a ligature met a change of look, the
    /// word came apart into isolated letters, and every pair before it
    /// lost its kerning, a long line taking seconds to set.
    #[test]
    fn a_change_of_colour_inside_a_word_keeps_the_word_whole() {
        let width = |s: &TextSpec| shape_line(&s.text, 0, s, 1.0).1;
        let red_at = |plain: &TextSpec, at: &[(usize, usize)]| {
            let mut out = plain.clone();
            out.runs = at
                .iter()
                .map(|&(a, b)| {
                    let mut run = chitrakar_doc::StyleRun::over(a, b);
                    run.fill = Some(RED);
                    run
                })
                .collect();
            out
        };
        // كَتَبَ with every fatha red.
        let word = spec("\u{643}\u{64e}\u{62a}\u{64e}\u{628}\u{64e}", 40.0);
        let marks: Vec<(usize, usize)> = word
            .text
            .char_indices()
            .filter(|(_, c)| *c == '\u{64e}')
            .map(|(i, c)| (i, i + c.len_utf8()))
            .collect();
        let (was, now) = (width(&word), width(&red_at(&word, &marks)));
        assert!((was - now).abs() < 0.5, "joined as plain: {was} and {now}");
        // And the marks are drawn red: by default a mark joins its
        // letter's cluster, and took the letter's colour.
        let red = red_at(&word, &marks);
        let (glyphs, _) = shape_line(&red.text, 0, &red, 1.0);
        let reds = glyphs.iter().filter(|g| g.run.is_some()).count();
        assert_eq!(reds, 3, "each fatha red, and no letter");
        // Thai's SARA AM is split round a tone mark and its halves moved,
        // one cluster across both: neither colour leaks into the other —
        // the cluster is its letter's.
        let water = spec("\u{e19}\u{e49}\u{e33}", 40.0);
        for (a, b) in [(3, 6), (6, 9)] {
            let one = red_at(&water, &[(a, b)]);
            let (glyphs, _) = shape_line(&one.text, 0, &one, 1.0);
            let reds = glyphs.iter().filter(|g| g.run.is_some()).count();
            assert_eq!(
                reds,
                0,
                "colouring {a}..{b} of น้ำ coloured {:?}",
                glyphs
                    .iter()
                    .map(|g| (g.cluster, g.run))
                    .collect::<Vec<_>>()
            );
        }
        // A Hebrew vowel under a shin whose dot the shaper folds into it
        // keeps its own colour.
        let shalom = spec("\u{5e9}\u{5b8}\u{5c1}\u{5dc}\u{5d5}\u{5b9}\u{5dd}", 40.0);
        let vowel = red_at(&shalom, &[(2, 4)]);
        let (glyphs, _) = shape_line(&vowel.text, 0, &vowel, 1.0);
        assert!(
            glyphs.iter().any(|g| g.run.is_some()),
            "the qamats is red: {:?}",
            glyphs
                .iter()
                .map(|g| (g.cluster, g.run))
                .collect::<Vec<_>>()
        );
        // Alternate letters red, and the i of the "fi" too.
        let plain = spec("AVAVAVAV fi", 60.0);
        let mut every: Vec<(usize, usize)> = (0..8).step_by(2).map(|i| (i, i + 1)).collect();
        every.push((10, 11));
        let (was, now) = (width(&plain), width(&red_at(&plain, &every)));
        assert!((was - now).abs() < 2.0, "kerned as plain: {was} and {now}");
        // Long, it is set at once.
        let long = spec(&"AV".repeat(1000), 20.0);
        let stripes: Vec<(usize, usize)> = (0..2000).step_by(2).map(|i| (i, i + 1)).collect();
        let striped = red_at(&long, &stripes);
        let started = std::time::Instant::now();
        let _ = width(&striped);
        assert!(
            started.elapsed().as_secs_f32() < 1.0,
            "{:?}",
            started.elapsed()
        );
    }

    /// A run set at its own size: its letters drawn at that size, the
    /// words after it pushed along by the wider advances, the line as
    /// tall as its largest run and every letter on it on one baseline —
    /// and the line under it moved down to make the room.
    #[test]
    fn a_run_can_set_part_of_a_block_larger() {
        let sized = |text: &str, end: usize, size: Option<f32>| {
            let mut s = spec(text, 20.0);
            let mut run = chitrakar_doc::StyleRun::over(0, end);
            run.size = size;
            s.runs = vec![run];
            s
        };
        let plain = sized("Big word", 3, None);
        let big = sized("Big word", 3, Some(40.0));
        let all_big = spec("Big word", 40.0);
        let (p, b) = (placed(&plain), placed(&big));
        // One baseline for the whole line, the big run's.
        let ys: Vec<f32> = b
            .runs
            .iter()
            .flat_map(|r| r.glyphs.iter().map(|g| g.y))
            .collect();
        assert!(
            ys.iter().all(|y| (y - ys[0]).abs() < 1e-3),
            "every letter on one baseline: {ys:?}"
        );
        assert!(
            (ys[0] - set(&all_big).lines[0].ascent).abs() < 1e-3,
            "and it is the big size's baseline"
        );
        assert!(
            (set(&big).height - set(&all_big).height).abs() < 1e-3,
            "the line is as tall as its largest run"
        );
        // The run's em is twice the block's, and the rest is the block's.
        let ems: Vec<f32> = b.runs.iter().map(|r| r.em).collect();
        let plain_em = p.runs[0].em;
        assert!(
            ems.iter().any(|e| (e - 2.0 * plain_em).abs() < 1e-3)
                && ems.iter().any(|e| (e - plain_em).abs() < 1e-3),
            "a run at twice the size, the rest as it was: {ems:?} against {plain_em}"
        );
        // The words after it move along by the room the big letters take.
        let last_x = |t: &PlacedText| {
            t.runs
                .iter()
                .flat_map(|r| r.glyphs.iter())
                .map(|g| g.x)
                .fold(f32::MIN, f32::max)
        };
        assert!(
            last_x(&b) > last_x(&p) + 15.0,
            "{} -> {}",
            last_x(&p),
            last_x(&b)
        );
        // Drawn bigger: the big run's ink stands taller than the rest.
        let r = rasterize(&big);
        let ink_top = |x0: u32, x1: u32| {
            (0..r.height)
                .find(|&y| (x0..x1).any(|x| r.sample(x, y) > 0.3))
                .unwrap_or(r.height)
        };
        let x_of = |text: &str| {
            b.runs
                .iter()
                .flat_map(|r| r.glyphs.iter())
                .find(|g| g.text == text)
                .unwrap()
                .x as u32
        };
        // Everything up to the small "r" against what follows it.
        let split = x_of("r");
        assert!(
            ink_top(0, split) + 8 < ink_top(split + 4, r.width),
            "the big letters reach higher: {} against {}",
            ink_top(0, split),
            ink_top(split + 4, r.width)
        );
        // The line under a big run moves down to make room.
        let two = sized("Big\nword", 3, Some(40.0));
        let lines = set(&two).lines;
        assert!(
            (lines[1].top - set(&all_big).lines[0].top - set(&spec("x", 40.0)).height).abs() < 1e-3,
            "the second line starts a big line down: {}",
            lines[1].top
        );
        // A size that is no size is the block's.
        for nonsense in [Some(0.0), Some(-4.0), Some(f32::NAN)] {
            let odd = sized("Big word", 3, nonsense);
            assert_eq!(set(&odd).height, set(&plain).height, "{nonsense:?}");
        }
    }

    /// A block of three hundred colours keeps each: counted in a byte,
    /// the 257th was inked in the first's colour.
    #[test]
    fn a_block_of_hundreds_of_colours_keeps_each() {
        let text: String = "x".repeat(300);
        let mut many = spec(&text, 20.0);
        many.runs = (0..300)
            .map(|i| {
                let mut run = chitrakar_doc::StyleRun::over(i, i + 1);
                run.fill = Some(AuthoredColor::Srgb {
                    r: i as f32 / 300.0,
                    g: 0.0,
                    b: 1.0,
                    a: 1.0,
                });
                run
            })
            .collect();
        let r = rasterize(&many);
        let last = r.colors.len() - 1;
        assert!(r.colors.len() > 256, "{}", r.colors.len());
        assert!(
            r.tint
                .iter()
                .zip(&r.coverage)
                .any(|(t, c)| *c > 0.5 && *t as usize == last),
            "the last colour inks its letter"
        );
    }

    /// A run that only changes colour changes nothing about where the
    /// letters go: the same glyphs in the same places, with the raster
    /// saying per pixel which of the two colours inked it.
    #[test]
    fn a_run_can_colour_part_of_a_block() {
        let plain = spec("abcdef", 40.0);
        let split = coloured(&plain, 3, 6);
        let (one, two) = (rasterize(&plain), rasterize(&split));
        assert_eq!((one.width, one.height), (two.width, two.height));
        assert_eq!(one.coverage, two.coverage, "the letters have not moved");

        assert!(one.colors.is_empty() && one.tint.is_empty(), "one colour");
        assert_eq!(two.colors.len(), 2, "two: the block's and the run's");
        let black = two.colors.iter().position(|c| *c != RED).unwrap();
        let red = 1 - black;
        // The left half is inked in the block's colour and the right in
        // the run's, so the rightmost inked pixel of each is on its side.
        let last = |want: usize| {
            (0..two.width)
                .rev()
                .find(|&x| {
                    (0..two.height).any(|y| {
                        let i = (y * two.width + x) as usize;
                        two.coverage[i] > 0.5 && two.tint[i] as usize == want
                    })
                })
                .unwrap()
        };
        assert!(
            last(black) < last(red),
            "the run's colour is the one further along: {} vs {}",
            last(black),
            last(red)
        );
        assert!(
            last(black) < two.width * 3 / 5,
            "and the block's stops around where the run starts"
        );
    }

    /// A run that asks for weight or a lean does move the letters, and
    /// only its own: the block is wider, and wider by what the run added.
    #[test]
    fn a_run_can_set_part_of_a_block_in_another_cut() {
        let plain = spec("aaaa aaaa", 40.0);
        let mut half = plain.clone();
        let mut run = chitrakar_doc::StyleRun::over(0, 4);
        run.bold = Some(true);
        half.runs = vec![run];
        let mut all = plain.clone();
        all.bold = true;

        let (w_plain, w_half, w_all) = (measure(&plain).0, measure(&half).0, measure(&all).0);
        assert!(
            w_plain < w_half && w_half < w_all,
            "half bold sits between: {w_plain} < {w_half} < {w_all}"
        );
        // Four of the nine characters are bold, and the weight goes on
        // per glyph, so the block grows by about four glyphs' worth.
        let per_glyph = (w_all - w_plain) / 9.0;
        assert!(
            ((w_half - w_plain) / per_glyph - 4.0).abs() < 0.5,
            "grew by {} glyphs' worth",
            (w_half - w_plain) / per_glyph
        );
    }

    /// An underline asked for by a run runs under that run and no
    /// further, while one asked for by the block runs under the lot.
    #[test]
    fn a_run_underlines_only_its_own_stretch() {
        let plain = spec("aaaaaaaa", 40.0);
        let mut part = plain.clone();
        let mut run = chitrakar_doc::StyleRun::over(0, 4);
        run.underline = Some(true);
        part.runs = vec![run];
        let mut whole = plain.clone();
        whole.underline = true;

        let band = |s: &TextSpec| {
            let bands = decoration_bands(s, &layout(s, 1.0), 1.0);
            assert_eq!(bands.len(), 1, "one line, one band");
            let [x0, _, x1, _] = bands[0].0;
            x1 - x0
        };
        let (short, long) = (band(&part), band(&whole));
        assert!(
            (short / long - 0.5).abs() < 0.05,
            "half the letters, half the line: {short} of {long}"
        );
    }

    /// A raised run's strike goes through its raised letters, and a
    /// lowered run's underline under its lowered ones: ruled from the
    /// line's own baseline, a struck superscript read as underlined.
    #[test]
    fn a_raised_runs_lines_go_where_its_letters_are() {
        let plain = spec("xxxx", 40.0);
        // A level run and a shifted one side by side, both ruled: the
        // shifted one's band moves by its shift against the level one's.
        let ruled = |baseline: f32, strike: bool| {
            let mut s = plain.clone();
            let mut runs = vec![
                chitrakar_doc::StyleRun::over(0, 2),
                chitrakar_doc::StyleRun::over(2, 4),
            ];
            runs[1].baseline = Some(baseline);
            for run in &mut runs {
                if strike {
                    run.strike = Some(true);
                } else {
                    run.underline = Some(true);
                }
            }
            s.runs = runs;
            let bands = decoration_bands(&s, &layout(&s, 1.0), 1.0);
            assert_eq!(bands.len(), 2, "{bands:?}");
            (bands[0].0[1], bands[1].0[1])
        };
        let size = 40.0;
        let (level, up) = ruled(0.33, true);
        assert!(
            (level - up - 0.33 * size).abs() < 1.0,
            "struck: {level} {up}"
        );
        let (level, down) = ruled(-0.25, false);
        assert!(
            (down - level - 0.25 * size).abs() < 1.0,
            "underlined: {level} {down}"
        );
    }

    /// A run that spans a line break underlines both halves — the pieces
    /// are cut per line, so a style crossing a wrap is not lost with it.
    #[test]
    fn a_run_survives_the_line_it_is_wrapped_onto() {
        let mut block = spec("aaaa bbbb", 40.0);
        block.width = line_width("aaaa", 0, &block, 1.0) + 1.0;
        assert_eq!(lines_only(&block, 1.0), ["aaaa", "bbbb"]);
        let mut run = chitrakar_doc::StyleRun::over(2, 7);
        run.underline = Some(true);
        block.runs = vec![run];
        let bands = decoration_bands(&block, &layout(&block, 1.0), 1.0);
        assert_eq!(bands.len(), 2, "a band on each line: {bands:?}");
        assert!(
            bands[0].0[1] < bands[1].0[1],
            "one under each of the two lines"
        );
    }

    /// What an exporter is handed: one stretch per stretch of letters set
    /// one way, in the order they are read, each with the face and colour
    /// it is set in, and every glyph accounted for once.
    #[test]
    fn placed_hands_over_one_stretch_per_run() {
        let plain = spec("abcdef", 20.0);
        assert_eq!(placed(&plain).runs.len(), 1, "no runs is one stretch");

        let split = coloured(&plain, 2, 4);
        let out = placed(&split);
        assert_eq!(
            out.runs.len(),
            3,
            "the letters before the run, the run's, and those after"
        );
        let read: String = out
            .runs
            .iter()
            .flat_map(|r| r.glyphs.iter().map(|g| g.text.as_str()))
            .collect();
        assert_eq!(read, "abcdef", "in the order they are read");
        let total: usize = out.runs.iter().map(|r| r.glyphs.len()).sum();
        assert_eq!(total, 6, "every letter placed once");
        let reds: Vec<_> = out.runs.iter().filter(|r| r.fill == RED).collect();
        assert_eq!(reds.len(), 1);
        assert_eq!(reds[0].glyphs.len(), 2, "the two the run covers");
    }

    #[test]
    fn the_bundled_face_keeps_its_name() {
        let before = font_names();
        assert!(register_font(DEFAULT_FONT, FONT_BYTES.to_vec()).is_err());
        assert!(register_font("  ", FONT_BYTES.to_vec()).is_err());
        assert_eq!(font_names(), before, "and the list is not doubled");
    }

    /// A stretch of two scripts is set a script at a time: each is shaped
    /// as it is alone, whichever comes first.
    #[test]
    fn a_line_of_two_scripts_is_shaped_a_script_at_a_time() {
        assert_eq!(script_runs("plain"), vec![(0, 5)]);
        let mixed = "Привет office 12, да";
        let runs: Vec<&str> = script_runs(mixed)
            .into_iter()
            .map(|(a, b)| &mixed[a..b])
            .collect();
        assert_eq!(runs, ["Привет ", "office 12, ", "да"]);
        assert_eq!(script_runs("漢字かなカナ").len(), 1, "written together");
        let fonts = bundled();
        let glyphs = |s: &str, rtl: bool| -> Vec<u32> {
            shaped(fonts, &fonts.face, s, ("", ""), true, rtl, &[])
                .iter()
                .map(|g| g.glyph)
                .collect()
        };
        // Arabic after Hebrew joins as it does alone (read leftward, it is
        // drawn first).
        let alone = glyphs("السلام", true);
        let after = glyphs("שלום السلام", true);
        assert_eq!(after[..alone.len()], alone[..]);
        // And English after Cyrillic makes the ligatures it makes alone,
        // which an SVG's face is cut to hold.
        let alone = glyphs("office", false);
        let after = glyphs("Привет office", false);
        assert!(after.ends_with(&alone), "{after:?} does not end {alone:?}");
        // Cut in the middle of a ligature, each part is asked on its own.
        let mut spec = chitrakar_doc::TextSpec::new(
            "office",
            32.0,
            AuthoredColor::Srgb {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 1.0,
            },
        );
        spec.runs = vec![chitrakar_doc::StyleRun {
            start: 0,
            end: 3,
            fill: None,
            bold: None,
            italic: Some(true),
            underline: None,
            strike: None,
            font: None,
            size: None,
            baseline: None,
            list: None,
            letter_spacing: None,
            align: None,
        }];
        let by = glyphs_by_stretch(&spec);
        let plain: std::collections::BTreeSet<u16> = "off"
            .chars()
            .flat_map(|c| glyphs_a_reader_may_ask(FONT_BYTES, &c.to_string()))
            .collect();
        let joined = &glyphs_a_reader_may_ask(FONT_BYTES, "off") - &plain;
        assert!(!joined.is_empty());
        assert!(joined.is_subset(&by[DEFAULT_FONT]), "{by:?}, {joined:?}");

        let asked = glyphs_a_reader_may_ask(FONT_BYTES, "Привет office");
        assert!(alone.iter().all(|g| asked.contains(&(*g as u16))));
    }

    /// A face whose rules list one table over and over is refused before
    /// the shaper reads it, which took all the engine's memory.
    #[test]
    fn a_face_of_rules_past_reading_is_refused() {
        assert!(rules_past_reason(FONT_BYTES).is_none(), "a real one is not");
        let n = 3000u16;
        // GSUB: header, no scripts or features, `n` rules all at one
        // place, that rule's `n` tables all at one place.
        let mut gsub = vec![0, 1, 0, 0, 0, 0, 0, 0, 0, 10];
        gsub.extend(n.to_be_bytes());
        for _ in 0..n {
            gsub.extend((2 + 2 * n).to_be_bytes());
        }
        gsub.extend([0, 1, 0, 0]);
        gsub.extend(n.to_be_bytes());
        for _ in 0..n {
            gsub.extend((6 + 2 * n).to_be_bytes());
        }
        gsub.extend([0, 1, 0, 6, 0, 0, 0, 1, 0, 1, 0, 36]);
        let mut face = vec![0, 1, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0];
        face.extend(b"GSUB");
        face.extend([0; 4]);
        face.extend(28u32.to_be_bytes());
        face.extend((gsub.len() as u32).to_be_bytes());
        face.extend(gsub);
        assert!(rules_past_reason(&face).is_some());
    }

    /// A face with a rule that looks at its neighbours by a list that is not
    /// there is refused: the shaper took it to be, and stopped the engine.
    #[test]
    fn a_face_whose_rule_points_nowhere_is_refused() {
        let face = |kind: u8, sub: &[u8]| {
            // One rule of one table, straight and through an extension.
            let mut gsub = vec![0, 1, 0, 0, 0, 0, 0, 0, 0, 10, 0, 1, 0, 4];
            gsub.extend([0, kind, 0, 0, 0, 1, 0, 8]);
            gsub.extend(sub);
            let mut face = vec![0, 1, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0];
            face.extend(b"GSUB");
            face.extend([0; 4]);
            face.extend(28u32.to_be_bytes());
            face.extend((gsub.len() as u32).to_be_bytes());
            face.extend(gsub);
            face
        };
        // A chain of one glyph before, one of its own, none after, whose
        // lists are one of a single glyph at `at`.
        let chain = |before: u8| {
            let mut sub = vec![0, 3, 0, 1, 0, before, 0, 1, 0, 14, 0, 0, 0, 0];
            sub.extend([0, 1, 0, 1, 0, 36]);
            sub
        };
        assert!(rules_past_reason(&face(6, &chain(14))).is_none());
        assert!(rules_past_reason(&face(6, &chain(0))).is_some(), "nought");
        assert!(
            rules_past_reason(&face(6, &chain(200))).is_some(),
            "past the end"
        );
        let mut far = vec![0, 1, 0, 6, 0, 0, 0, 8];
        far.extend(chain(0));
        assert!(rules_past_reason(&face(7, &far)).is_some(), "by extension");
    }

    #[test]
    fn faces_used_names_the_twin_an_italic_block_draws_with() {
        const MONO: &[u8] = include_bytes!("../../../app/public/fonts/DejaVuSansMono.ttf");
        register_font("Twin Test", MONO.to_vec()).unwrap();
        register_font("Twin Test Italic", MONO.to_vec()).unwrap();
        let mut block = spec("x", 12.0);
        assert!(
            faces_used(&block).is_empty(),
            "the bundled face is nobody's to carry"
        );
        block.font = "Twin Test".into();
        assert_eq!(faces_used(&block), ["Twin Test"]);
        block.italic = true;
        assert_eq!(
            faces_used(&block),
            ["Twin Test", "Twin Test Italic"],
            "italic draws with the twin, so the twin is used too"
        );
        block.font = "Twin Test Italic".into();
        assert_eq!(
            faces_used(&block),
            ["Twin Test Italic"],
            "once, when it is the face itself"
        );
        block.font = "Twinless".into();
        assert_eq!(
            faces_used(&block),
            ["Twinless"],
            "a synthesized lean draws with the face alone"
        );
    }

    #[test]
    fn a_set_block_says_where_its_lines_land() {
        let mut block = spec("Hello there!\nhi", 20.0);
        block.align = chitrakar_doc::TextAlign::Center;
        let laid = set(&block);
        assert_eq!(laid.lines.len(), 2);
        assert_eq!(laid.lines[0].text, "Hello there!");
        assert!(
            laid.lines[0].width > laid.lines[1].width,
            "the long line is wider"
        );
        assert!(
            (laid.width - laid.lines[0].width).abs() < 1e-3,
            "the block is as wide as its widest line"
        );
        assert_eq!(laid.inset, 0.0);
        assert!((laid.inner - laid.width).abs() < 1e-3);
        assert!(laid.ascent > 0.0 && laid.ascent < 20.0);
        assert!((laid.height - 2.0 * laid.step).abs() < 1e-3);
        assert!(
            laid.em > 20.0 * 0.8 && laid.em < 20.0,
            "an em is a little under the ascent-to-descent height ({})",
            laid.em
        );
        let (w, h) = measure(&block);
        assert!((w - laid.width).abs() < 1e-3 && (h - laid.height).abs() < 1e-3);
        // A wrap width holds the block to it and folds the words.
        block.width = 60.0;
        let folded = set(&block);
        assert!(folded.lines.len() > 2 && (folded.width - 60.0).abs() < 1e-3);
        // A synthesized lean insets the lines.
        block.italic = true;
        assert!(set(&block).inset > 0.0);
    }

    #[test]
    fn placed_glyphs_carry_their_text_and_land_where_the_raster_puts_them() {
        let mut block = spec("fi AV\nhi", 24.0);
        block.align = chitrakar_doc::TextAlign::Right;
        let typeset = placed(&block);
        assert_eq!(typeset.runs[0].face.name, DEFAULT_FONT);
        assert!(
            typeset.runs[0].face.bytes.len() > 100_000,
            "the whole file, to embed"
        );
        assert!(typeset.runs[0].lean == 0.0);
        let text: String = typeset.runs[0]
            .glyphs
            .iter()
            .map(|g| g.text.as_str())
            .collect();
        assert_eq!(
            text, "fi AVhi",
            "every character is accounted for, ligature or not"
        );
        // Two lines: the second's glyphs sit a line step lower, and being
        // right-aligned the short line starts further right than the long.
        let laid = set(&block);
        let (first, second): (Vec<_>, Vec<_>) =
            typeset.runs[0].glyphs.iter().partition(|g| g.y < laid.step);
        assert!(!first.is_empty() && !second.is_empty());
        assert!((first[0].y - laid.ascent).abs() < 1e-3);
        assert!((second[0].y - laid.ascent - laid.step).abs() < 1e-3);
        assert!(
            second[0].x > first[0].x,
            "right aligned: {} > {}",
            second[0].x,
            first[0].x
        );
        // Widths are in thousandths of an em and an em is what the block
        // is scaled to.
        let h = typeset.runs[0].face.advance(typeset.runs[0].glyphs[3].id);
        assert!(h > 400.0 && h < 900.0, "advance of 'A' in 1/1000 em: {h}");
        assert!((typeset.runs[0].em - laid.em).abs() < 1e-3);
        // A synthesized italic reports its lean; an oblique face does not.
        block.italic = true;
        assert_eq!(placed(&block).runs[0].lean, SLANT);
    }

    #[test]
    fn underline_and_strike_through_paint_bands_the_glyphs_do_not() {
        let plain = spec("Hello\nhi", 24.0);
        let base = rasterize(&plain);
        let mut lined = plain.clone();
        lined.underline = true;
        let under = rasterize(&lined);
        assert_eq!(
            (under.width, under.height),
            (base.width, base.height),
            "the block's size is the same"
        );
        assert_eq!(measure(&lined), measure(&plain));
        // Under the first line's baseline, where 'Hello' has no
        // descender, a full-width band appears.
        let laid = set(&plain);
        // Rows of the raster from the block's top, past the room left
        // above it for ink.
        let pad = ink_overhang(&plain).ceil();
        let y = (pad + laid.ascent + laid.em * 0.1 + 0.5) as u32;
        let inked = |r: &TextRaster, y: u32| (0..r.width).filter(|&x| r.sample(x, y) > 0.5).count();
        let (first_w, second_w) = (laid.lines[0].width, laid.lines[1].width);
        assert!(
            inked(&base, y) < (first_w * 0.2) as usize,
            "little ink there before"
        );
        assert!(
            inked(&under, y) as f32 >= first_w * 0.95,
            "a band as wide as the line ({} of {first_w})",
            inked(&under, y)
        );
        // The second line gets its own, only as wide as itself.
        let y2 = (pad + laid.ascent + laid.step + laid.em * 0.1 + 0.5) as u32;
        let band2 = inked(&under, y2) as f32;
        assert!(
            band2 >= second_w * 0.95 && band2 < first_w * 0.8,
            "{band2} vs {second_w}"
        );
        // Strike-through crosses the x-height instead.
        let mut struck = plain.clone();
        struck.strike = true;
        let through = rasterize(&struck);
        let ys = (pad + laid.ascent - laid.em * 0.3 + 0.5) as u32;
        assert!(inked(&through, ys) as f32 >= first_w * 0.95);
        assert!(
            inked(&through, y) == inked(&base, y),
            "and leaves the underline's row alone"
        );
        // Exporters get the same bands.
        let typeset = placed(&lined);
        assert_eq!(typeset.decorations.len(), 2);
        assert!((typeset.decorations[0].0[2] - typeset.decorations[0].0[0] - first_w).abs() < 1e-3);
    }

    #[test]
    fn text_along_a_guide_follows_it_glyph_by_glyph() {
        // A straight guide running down the page: the glyphs turn a
        // quarter turn and the block's box is tall, not wide.
        let mut down = spec("Hello", 20.0);
        down.along = Some(VectorShape::Path {
            points: vec![[10.0, 0.0], [10.0, 200.0]],
            closed: false,
            smooth: false,
            handles: Vec::new(),
            subpaths: Vec::new(),
        });
        let b = bounds(&down);
        assert!(b[3] - b[1] > (b[2] - b[0]) * 2.0, "tall box {b:?}");
        assert!(
            b[0] > 10.0 - 20.0 && b[2] > 10.0,
            "hangs to the left of the guide? {b:?}"
        );
        let r = rasterize(&down);
        assert!(
            r.origin.0 < 10.0 && r.origin.1 >= -1.0,
            "origin {:?}",
            r.origin
        );
        let ink: f32 = r.coverage.iter().sum();
        assert!(ink > 50.0);
        let typeset = placed(&down);
        assert_eq!(typeset.runs[0].glyphs.len(), 5);
        assert!(
            (typeset.runs[0].glyphs[0].angle - std::f32::consts::FRAC_PI_2).abs() < 1e-3,
            "turned down"
        );
        assert!(
            typeset.runs[0].glyphs[1].y > typeset.runs[0].glyphs[0].y,
            "each glyph further down"
        );
        assert!(typeset.decorations.is_empty());

        // Past an open guide's end nothing is drawn; a closed one wraps.
        let mut short = down.clone();
        short.along = Some(VectorShape::Path {
            points: vec![[10.0, 0.0], [10.0, 30.0]],
            closed: false,
            smooth: false,
            handles: Vec::new(),
            subpaths: Vec::new(),
        });
        assert!(
            placed(&short).runs[0].glyphs.len() < 5,
            "the rest runs off the end"
        );
        let mut ring = down.clone();
        ring.along = Some(VectorShape::Ellipse { rx: 30.0, ry: 30.0 });
        ring.text = "Round and round and round".into();
        let on_ring = placed(&ring);
        assert_eq!(
            on_ring.runs[0].glyphs.len(),
            ring.text.chars().count(),
            "wrapping keeps every glyph"
        );
        let rb = bounds(&ring);
        assert!(
            rb[0] < 0.0 && rb[2] > 60.0,
            "glyphs sit around the ring {rb:?}"
        );
        // An offset slides the text along.
        let mut slid = down.clone();
        slid.along_offset = 40.0;
        assert!(
            (placed(&slid).runs[0].glyphs[0].y - typeset.runs[0].glyphs[0].y - 40.0).abs() < 1e-3
        );
        // The guide reads back flattened for exporters.
        let (pts, closed) = guide_points(&ring).unwrap();
        assert!(closed && pts.len() >= 16);
    }

    /// Words centred on a closed shape stand in the middle of its top,
    /// wherever its outline starts, and between the ends of an open one.
    #[test]
    fn words_on_a_path_are_centred_on_its_top() {
        let middle = |along: VectorShape, to: f32| {
            let mut spec = spec("Round", 24.0);
            spec.along = Some(along);
            spec.along_offset = along_start(&spec, to).unwrap();
            let b = bounds(&spec);
            (b[0] + b[2]) / 2.0
        };
        let rect = VectorShape::Rect {
            width: 400.0,
            height: 200.0,
            radius: 0.0,
        };
        assert!((middle(rect, 0.5) - 200.0).abs() < 4.0);
        let round = VectorShape::Ellipse {
            rx: 100.0,
            ry: 100.0,
        };
        assert!((middle(round, 0.5) - 100.0).abs() < 4.0);
        let line = VectorShape::Path {
            points: vec![[0.0, 0.0], [300.0, 0.0]],
            closed: false,
            smooth: false,
            handles: Vec::new(),
            subpaths: Vec::new(),
        };
        assert!((middle(line.clone(), 0.5) - 150.0).abs() < 4.0);
        assert!(middle(line, 1.0) > 250.0);
    }

    #[test]
    fn empty_text_is_harmless() {
        let raster = rasterize(&spec("", 32.0));
        assert!(raster.width >= 1 && raster.height >= 1);
        assert!(raster.coverage.iter().all(|c| *c == 0.0));
    }
}

#[cfg(test)]
mod composite_bombs {
    use super::*;

    /// A CFF face whose letter is a chain of subroutines each calling the
    /// next twenty times, eight deep — 928 bytes, made for this — held the
    /// engine twenty seconds drawing it; it is refused at once. The same
    /// chain four deep, four times each, is a letter like any other.
    /// Faces made to slip their subroutines past the count by what the
    /// outliner carries that the count once did not: the numbers an
    /// accented letter's base leaves for its accent, the stems it
    /// declares, an `endchar` that ends only a subroutine once a `seac`
    /// has begun, a seac's codes with a fraction, a subroutine named by a
    /// 16.16 number that single precision rounds up, CFF2's stack of 513
    /// and the values its `blend` leaves. Each was let in and stopped the
    /// engine drawing its letter; each is refused, and the same faces
    /// without the trick are letters like any other.
    /// Faces whose DICTs point the count at other subroutines than the
    /// outliner reads: an offset written as a real number, taken for
    /// nought; a key said twice, where the outliner keeps the last; and a
    /// CFF2 face whose locals the outliner takes from its first font DICT
    /// with any, whatever its FDSelect says. Each was let in and held the
    /// engine half a minute at its first letter; each is refused, and the
    /// ordinary faces beside them — a variable CFF2 among them — are let in.
    /// Faces read past their own header, with their outlines' table
    /// listed twice, an INDEX with one bad entry, or a global list said to
    /// hold all ones — each read by the outliner one way and once read
    /// here another, and let in to hold the engine a minute. And a list
    /// whose count wrapped round on a 32-bit engine, which stopped it.
    /// A letter made of many copies of one heavy glyph is refused: four
    /// thousand copies of a glyph of 65,535 points passed as four thousand
    /// pieces, and stopped the engine at its first frame. One such glyph
    /// alone is a letter.
    #[test]
    fn a_letter_of_too_many_points_is_refused() {
        let face = |copies: u16| -> Vec<u8> {
            // Glyph 0: one contour of 65,535 points (its header is all the
            // check reads); glyph 1: `copies` references to it.
            let mut heavy = vec![0u8; 12];
            heavy[0..2].copy_from_slice(&1i16.to_be_bytes());
            heavy[10..12].copy_from_slice(&65534u16.to_be_bytes());
            let mut many = vec![0u8; 10];
            many[0..2].copy_from_slice(&(-1i16).to_be_bytes());
            for i in 0..copies {
                let more: u16 = if i + 1 < copies { 0x0020 } else { 0 };
                many.extend_from_slice(&more.to_be_bytes());
                many.extend_from_slice(&0u16.to_be_bytes());
                many.extend_from_slice(&[0, 0]);
            }
            let glyf: Vec<u8> = [heavy.clone(), many.clone()].concat();
            let mut loca = Vec::new();
            for at in [0u32, heavy.len() as u32, glyf.len() as u32] {
                loca.extend_from_slice(&at.to_be_bytes());
            }
            let mut head = vec![0u8; 54];
            head[50..52].copy_from_slice(&1u16.to_be_bytes());
            let mut maxp = vec![0u8; 6];
            maxp[4..6].copy_from_slice(&2u16.to_be_bytes());
            let tables: [(&[u8; 4], Vec<u8>); 4] = [
                (b"glyf", glyf),
                (b"head", head),
                (b"loca", loca),
                (b"maxp", maxp),
            ];
            let mut out = vec![0, 1, 0, 0, 0, 4, 0, 0, 0, 0, 0, 0];
            let mut at = 12 + 16 * tables.len();
            for (tag, body) in &tables {
                out.extend_from_slice(&tag[..]);
                out.extend_from_slice(&0u32.to_be_bytes());
                out.extend_from_slice(&(at as u32).to_be_bytes());
                out.extend_from_slice(&(body.len() as u32).to_be_bytes());
                at += body.len();
            }
            for (_, body) in &tables {
                out.extend_from_slice(body);
            }
            out
        };
        assert_eq!(
            super::composites_past_reason(&face(1)),
            None,
            "one heavy glyph"
        );
        // Two are past a hundred thousand points: with the substitutions a
        // shaper allows a letter, seven held the page for seconds a frame.
        let why = super::composites_past_reason(&face(2)).expect("refused");
        assert!(why.contains("points"), "{why}");
        assert!(super::composites_past_reason(&face(4096)).is_some());
    }

    /// The faces the editor carries open no letter out past a handful of
    /// glyphs, so asking an SVG's carried face what its substitutions do
    /// leaves out none a person would give it.
    #[test]
    fn real_faces_substitute_a_letter_for_a_handful_of_glyphs() {
        for (name, face) in [
            ("regular", super::FONT_BYTES),
            (
                "bold",
                &include_bytes!("../../../app/public/fonts/DejaVuSans-Bold.ttf")[..],
            ),
            (
                "mono",
                &include_bytes!("../../../app/public/fonts/DejaVuSansMono.ttf")[..],
            ),
        ] {
            assert_eq!(super::substitutes_past_reason(face), None, "{name}");
        }
    }

    #[test]
    fn faces_read_past_their_own_framing_are_refused() {
        let decode = |s: &str| -> Vec<u8> {
            let table: Vec<u8> =
                b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/".to_vec();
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
        };
        let bombs: &[(&str, &str)] = &[
            ("badgsubr", "T1RUTwAJAAAAAAAAQ0ZGIAAAAAAAAACcAAABcE9TLzIAAAAAAAACDAAAAGBjbWFwAAAAAAAAAmwAAAA0aGVhZAAAAAAAAAKgAAAANmhoZWEAAAAAAAAC2AAAACRobXR4AAAAAAAAAvwAAAAIbWF4cAAAAAAAAAMEAAAABm5hbWUAAAAAAAADDAAAAGBwb3N0AAAAAAAAA2wAAAAgAQAEBAABBAAAAAEAAAAFQm9tYgABAQEHHQAAAUQRAAAACQQAAAABAAAAKgAAAFMAAAB8AAAApQAAAM4AAAD3AAAA+AAAAPcAAAD5IR0hHSEdIR0hHSEdIR0hHSEdIR0hHSEdIR0hHSEdIR0hHSEdIR0hHQsiHSIdIh0iHSIdIh0iHSIdIh0iHSIdIh0iHSIdIh0iHSIdIh0iHSIdCyMdIx0jHSMdIx0jHSMdIx0jHSMdIx0jHSMdIx0jHSMdIx0jHSMdIx0LJB0kHSQdJB0kHSQdJB0kHSQdJB0kHSQdJB0kHSQdJB0kHSQdJB0kHQslHSUdJR0lHSUdJR0lHSUdJR0lHSUdJR0lHSUdJR0lHSUdJR0lHSUdCyYdJh0mHSYdJh0mHSYdJh0mHSYdJh0mHSYdJh0mHSYdJh0mHSYdJh0LCwsLAAMEAAAAAQAAAAIAAAAOAAAAGg7v7xXviwWL7wUgHQ7v7xXviwWL7wUgHQ4AAwH0AZAABQAEAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAABAAAAAAAAAAAAAAAAPz8/PwAAAEEAQgAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAgAAAAAAACAAAAAwAAABQAAwABAAAAFAAEACAAAAAEAAQAAQAAAEL//wAAAEH////AAAEAAAAAAAEAAAABAAC5Y/CkXw889QADA+gAAAAA5zUixQAAAADnNSLFAAAAAAAAAAAAAAADAAIAAAAAAAAAAQAAAyD/OAAAAAAAAAAAAAAAAQAAAAAAAAAAAAAAAAAAAAEB9AAAAAAAAAAAUAAAAwAAAAAABAA2AAEAAAAAAAEABwAAAAEAAAAAAAIABwAHAAMAAQQJAAEADgAOAAMAAQQJAAIADgAcQ2ZmQm9tYlJlZ3VsYXIAQwBmAGYAQgBvAG0AYgBSAGUAZwB1AGwAYQByAAMAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA="),
            ("cff2_control", "T1RUTwAJAAAAAAAAQ0ZGMgAAAAAAAACcAAABaU9TLzIAAAAAAAACCAAAAGBjbWFwAAAAAAAAAmgAAAA0aGVhZAAAAAAAAAKcAAAANmhoZWEAAAAAAAAC1AAAACRobXR4AAAAAAAAAvgAAAAIbWF4cAAAAAAAAAMAAAAABm5hbWUAAAAAAAADCAAAAGBwb3N0AAAAAAAAA2gAAAAgAgAFAAwdAAABPhEdAAABJhgAAAAHBAAAAAEAAAApAAAAUQAAAHkAAAChAAAAyQAAAPEAAADxIR0hHSEdIR0hHSEdIR0hHSEdIR0hHSEdIR0hHSEdIR0hHSEdIR0hHSIdIh0iHSIdIh0iHSIdIh0iHSIdIh0iHSIdIh0iHSIdIh0iHSIdIh0jHSMdIx0jHSMdIx0jHSMdIx0jHSMdIx0jHSMdIx0jHSMdIx0jHSMdJB0kHSQdJB0kHSQdJB0kHSQdJB0kHSQdJB0kHSQdJB0kHSQdJB0kHSUdJR0lHSUdJR0lHSUdJR0lHSUdJR0lHSUdJR0lHSUdJR0lHSUdJR0mHSYdJh0mHSYdJh0mHSYdJh0mHSYdJh0mHSYdJh0mHSYdJh0mHSYdABYAAQAAAAwAAQAAABAAAAAAAAAAAAAAAAAAAwQAAAABAAAAAQAAAAwAAAAX7+8V74sFi+8FIB3v7xXviwWL7wUgHQAAAAADAfQBkAAFAAQAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAEAAAAAAAAAAAAAAAA/Pz8/AAAAQQBCAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAACAAAAAAAAIAAAADAAAAFAADAAEAAAAUAAQAIAAAAAQABAABAAAAQv//AAAAQf///8AAAQAAAAAAAQAAAAEAALlj8KRfDzz1AAMD6AAAAADnNSLFAAAAAOc1IsUAAAAAAAAAAAAAAAMAAgAAAAAAAAABAAADIP84AAAAAAAAAAAAAAABAAAAAAAAAAAAAAAAAAAAAQH0AAAAAAAAAABQAAADAAAAAAAEADYAAQAAAAAAAQAHAAAAAQAAAAAAAgAHAAcAAwABBAkAAQAOAA4AAwABBAkAAgAOABxDZmZCb21iUmVndWxhcgBDAGYAZgBCAG8AbQBiAFIAZQBnAHUAbABhAHIAAwAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=="),
            ("cff2_hdr0", "T1RUTwAJAAAAAAAAQ0ZGMgAAAAAAAACcAAABaU9TLzIAAAAAAAACCAAAAGBjbWFwAAAAAAAAAmgAAAA0aGVhZAAAAAAAAAKcAAAANmhoZWEAAAAAAAAC1AAAACRobXR4AAAAAAAAAvgAAAAIbWF4cAAAAAAAAAMAAAAABm5hbWUAAAAAAAADCAAAAGBwb3N0AAAAAAAAA2gAAAAgAgAAAAwdAAABPhEdAAABJhgAAAAHBAAAAAEAAAApAAAAUQAAAHkAAAChAAAAyQAAAPEAAADxIR0hHSEdIR0hHSEdIR0hHSEdIR0hHSEdIR0hHSEdIR0hHSEdIR0hHSIdIh0iHSIdIh0iHSIdIh0iHSIdIh0iHSIdIh0iHSIdIh0iHSIdIh0jHSMdIx0jHSMdIx0jHSMdIx0jHSMdIx0jHSMdIx0jHSMdIx0jHSMdJB0kHSQdJB0kHSQdJB0kHSQdJB0kHSQdJB0kHSQdJB0kHSQdJB0kHSUdJR0lHSUdJR0lHSUdJR0lHSUdJR0lHSUdJR0lHSUdJR0lHSUdJR0mHSYdJh0mHSYdJh0mHSYdJh0mHSYdJh0mHSYdJh0mHSYdJh0mHSYdABYAAQAAAAwAAQAAABAAAAAAAAAAAAAAAAAAAwQAAAABAAAAAQAAAAwAAAAX7+8V74sFi+8FIB3v7xXviwWL7wUgHQAAAAADAfQBkAAFAAQAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAEAAAAAAAAAAAAAAAA/Pz8/AAAAQQBCAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAACAAAAAAAAIAAAADAAAAFAADAAEAAAAUAAQAIAAAAAQABAABAAAAQv//AAAAQf///8AAAQAAAAAAAQAAAAEAALlj8KRfDzz1AAMD6AAAAADnNSLFAAAAAOc1IsUAAAAAAAAAAAAAAAMAAgAAAAAAAAABAAADIP84AAAAAAAAAAAAAAABAAAAAAAAAAAAAAAAAAAAAQH0AAAAAAAAAABQAAADAAAAAAAEADYAAQAAAAAAAQAHAAAAAQAAAAAAAgAHAAcAAwABBAkAAQAOAA4AAwABBAkAAgAOABxDZmZCb21iUmVndWxhcgBDAGYAZgBCAG8AbQBiAFIAZQBnAHUAbABhAHIAAwAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=="),
            ("control", "T1RUTwAJAAAAAAAAQ0ZGIAAAAAAAAACcAAABZk9TLzIAAAAAAAACBAAAAGBjbWFwAAAAAAAAAmQAAAA0aGVhZAAAAAAAAAKYAAAANmhoZWEAAAAAAAAC0AAAACRobXR4AAAAAAAAAvQAAAAIbWF4cAAAAAAAAAL8AAAABm5hbWUAAAAAAAADBAAAAGBwb3N0AAAAAAAAA2QAAAAgAQAEBAABBAAAAAEAAAAFQm9tYgABAQEHHQAAAToRAAAABwQAAAABAAAAKgAAAFMAAAB8AAAApQAAAM4AAAD3AAAA+CEdIR0hHSEdIR0hHSEdIR0hHSEdIR0hHSEdIR0hHSEdIR0hHSEdIR0LIh0iHSIdIh0iHSIdIh0iHSIdIh0iHSIdIh0iHSIdIh0iHSIdIh0iHQsjHSMdIx0jHSMdIx0jHSMdIx0jHSMdIx0jHSMdIx0jHSMdIx0jHSMdCyQdJB0kHSQdJB0kHSQdJB0kHSQdJB0kHSQdJB0kHSQdJB0kHSQdJB0LJR0lHSUdJR0lHSUdJR0lHSUdJR0lHSUdJR0lHSUdJR0lHSUdJR0lHQsmHSYdJh0mHSYdJh0mHSYdJh0mHSYdJh0mHSYdJh0mHSYdJh0mHSYdCwsAAwQAAAABAAAAAgAAAA4AAAAaDu/vFe+LBYvvBSAdDu/vFe+LBYvvBSAdDgAAAAMB9AGQAAUABAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAQAAAAAAAAAAAAAAAD8/Pz8AAABBAEIAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAIAAAAAAAAgAAAAMAAAAUAAMAAQAAABQABAAgAAAABAAEAAEAAABC//8AAABB////wAABAAAAAAABAAAAAQAAuWPwpF8PPPUAAwPoAAAAAOc1IsUAAAAA5zUixQAAAAAAAAAAAAAAAwACAAAAAAAAAAEAAAMg/zgAAAAAAAAAAAAAAAEAAAAAAAAAAAAAAAAAAAABAfQAAAAAAAAAAFAAAAMAAAAAAAQANgABAAAAAAABAAcAAAABAAAAAAACAAcABwADAAEECQABAA4ADgADAAEECQACAA4AHENmZkJvbWJSZWd1bGFyAEMAZgBmAEIAbwBtAGIAUgBlAGcAdQBsAGEAcgADAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"),
            ("dupcff", "T1RUTwAKAAAAAAAAQ0ZGIAAAAAAAAACsAAABYkNGRiAAAAAAAAACEAAAAWZPUy8yAAAAAAAAA3gAAABgY21hcAAAAAAAAAPYAAAANGhlYWQAAAAAAAAEDAAAADZoaGVhAAAAAAAABEQAAAAkaG10eAAAAAAAAARoAAAACG1heHAAAAAAAAAEcAAAAAZuYW1lAAAAAAAABHgAAABgcG9zdAAAAAAAAATYAAAAIAEABAQAAQQAAAABAAAABUJvbWIAAQEBBx0AAAE6EQAAAAcEAAAAAQAAACoAAABTAAAAfAAAAKUAAADOAAAA9wAAAPghHSEdIR0hHSEdIR0hHSEdIR0hHSEdIR0hHSEdIR0hHSEdIR0hHSEdCyIdIh0iHSIdIh0iHSIdIh0iHSIdIh0iHSIdIh0iHSIdIh0iHSIdIh0LIx0jHSMdIx0jHSMdIx0jHSMdIx0jHSMdIx0jHSMdIx0jHSMdIx0jHQskHSQdJB0kHSQdJB0kHSQdJB0kHSQdJB0kHSQdJB0kHSQdJB0kHSQdCyUdJR0lHSUdJR0lHSUdJR0lHSUdJR0lHSUdJR0lHSUdJR0lHSUdJR0LJh0mHSYdJh0mHSYdJh0mHSYdJh0mHSYdJh0mHSYdJh0mHSYdJh0mHQsLAAMEAAAAAQAAAAIAAAAMAAAAFg7v7xXviwWL7wUO7+8V74sFi+8FDgAAAQAEBAABBAAAAAEAAAAFQm9tYgABAQEHHQAAAToRAAAABwQAAAABAAAAKgAAAFMAAAB8AAAApQAAAM4AAAD3AAAA+CEdIR0hHSEdIR0hHSEdIR0hHSEdIR0hHSEdIR0hHSEdIR0hHSEdIR0LIh0iHSIdIh0iHSIdIh0iHSIdIh0iHSIdIh0iHSIdIh0iHSIdIh0iHQsjHSMdIx0jHSMdIx0jHSMdIx0jHSMdIx0jHSMdIx0jHSMdIx0jHSMdCyQdJB0kHSQdJB0kHSQdJB0kHSQdJB0kHSQdJB0kHSQdJB0kHSQdJB0LJR0lHSUdJR0lHSUdJR0lHSUdJR0lHSUdJR0lHSUdJR0lHSUdJR0lHQsmHSYdJh0mHSYdJh0mHSYdJh0mHSYdJh0mHSYdJh0mHSYdJh0mHSYdCwsAAwQAAAABAAAAAgAAAA4AAAAaDu/vFe+LBYvvBSAdDu/vFe+LBYvvBSAdDgAAAAMB9AGQAAUABAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAQAAAAAAAAAAAAAAAD8/Pz8AAABBAEIAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAIAAAAAAAAgAAAAMAAAAUAAMAAQAAABQABAAgAAAABAAEAAEAAABC//8AAABB////wAABAAAAAAABAAAAAQAAuWPwpF8PPPUAAwPoAAAAAOc1IsUAAAAA5zUixQAAAAAAAAAAAAAAAwACAAAAAAAAAAEAAAMg/zgAAAAAAAAAAAAAAAEAAAAAAAAAAAAAAAAAAAABAfQAAAAAAAAAAFAAAAMAAAAAAAQANgABAAAAAAABAAcAAAABAAAAAAACAAcABwADAAEECQABAA4ADgADAAEECQACAA4AHENmZkJvbWJSZWd1bGFyAEMAZgBmAEIAbwBtAGIAUgBlAGcAdQBsAGEAcgADAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"),
            ("hdr0", "T1RUTwAJAAAAAAAAQ0ZGIAAAAAAAAACcAAABZk9TLzIAAAAAAAACBAAAAGBjbWFwAAAAAAAAAmQAAAA0aGVhZAAAAAAAAAKYAAAANmhoZWEAAAAAAAAC0AAAACRobXR4AAAAAAAAAvQAAAAIbWF4cAAAAAAAAAL8AAAABm5hbWUAAAAAAAADBAAAAGBwb3N0AAAAAAAAA2QAAAAgAQAABAABBAAAAAEAAAAFQm9tYgABAQEHHQAAAToRAAAABwQAAAABAAAAKgAAAFMAAAB8AAAApQAAAM4AAAD3AAAA+CEdIR0hHSEdIR0hHSEdIR0hHSEdIR0hHSEdIR0hHSEdIR0hHSEdIR0LIh0iHSIdIh0iHSIdIh0iHSIdIh0iHSIdIh0iHSIdIh0iHSIdIh0iHQsjHSMdIx0jHSMdIx0jHSMdIx0jHSMdIx0jHSMdIx0jHSMdIx0jHSMdCyQdJB0kHSQdJB0kHSQdJB0kHSQdJB0kHSQdJB0kHSQdJB0kHSQdJB0LJR0lHSUdJR0lHSUdJR0lHSUdJR0lHSUdJR0lHSUdJR0lHSUdJR0lHQsmHSYdJh0mHSYdJh0mHSYdJh0mHSYdJh0mHSYdJh0mHSYdJh0mHSYdCwsAAwQAAAABAAAAAgAAAA4AAAAaDu/vFe+LBYvvBSAdDu/vFe+LBYvvBSAdDgAAAAMB9AGQAAUABAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAQAAAAAAAAAAAAAAAD8/Pz8AAABBAEIAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAIAAAAAAAAgAAAAMAAAAUAAMAAQAAABQABAAgAAAABAAEAAEAAABC//8AAABB////wAABAAAAAAABAAAAAQAAuWPwpF8PPPUAAwPoAAAAAOc1IsUAAAAA5zUixQAAAAAAAAAAAAAAAwACAAAAAAAAAAEAAAMg/zgAAAAAAAAAAAAAAAEAAAAAAAAAAAAAAAAAAAABAfQAAAAAAAAAAFAAAAMAAAAAAAQANgABAAAAAAABAAcAAAABAAAAAAACAAcABwADAAEECQABAA4ADgADAAEECQACAA4AHENmZkJvbWJSZWd1bGFyAEMAZgBmAEIAbwBtAGIAUgBlAGcAdQBsAGEAcgADAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"),
            ("hdr2", "T1RUTwAJAAAAAAAAQ0ZGIAAAAAAAAACcAAABZk9TLzIAAAAAAAACBAAAAGBjbWFwAAAAAAAAAmQAAAA0aGVhZAAAAAAAAAKYAAAANmhoZWEAAAAAAAAC0AAAACRobXR4AAAAAAAAAvQAAAAIbWF4cAAAAAAAAAL8AAAABm5hbWUAAAAAAAADBAAAAGBwb3N0AAAAAAAAA2QAAAAgAQACBAABBAAAAAEAAAAFQm9tYgABAQEHHQAAAToRAAAABwQAAAABAAAAKgAAAFMAAAB8AAAApQAAAM4AAAD3AAAA+CEdIR0hHSEdIR0hHSEdIR0hHSEdIR0hHSEdIR0hHSEdIR0hHSEdIR0LIh0iHSIdIh0iHSIdIh0iHSIdIh0iHSIdIh0iHSIdIh0iHSIdIh0iHQsjHSMdIx0jHSMdIx0jHSMdIx0jHSMdIx0jHSMdIx0jHSMdIx0jHSMdCyQdJB0kHSQdJB0kHSQdJB0kHSQdJB0kHSQdJB0kHSQdJB0kHSQdJB0LJR0lHSUdJR0lHSUdJR0lHSUdJR0lHSUdJR0lHSUdJR0lHSUdJR0lHQsmHSYdJh0mHSYdJh0mHSYdJh0mHSYdJh0mHSYdJh0mHSYdJh0mHSYdCwsAAwQAAAABAAAAAgAAAA4AAAAaDu/vFe+LBYvvBSAdDu/vFe+LBYvvBSAdDgAAAAMB9AGQAAUABAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAQAAAAAAAAAAAAAAAD8/Pz8AAABBAEIAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAIAAAAAAAAgAAAAMAAAAUAAMAAQAAABQABAAgAAAABAAEAAEAAABC//8AAABB////wAABAAAAAAABAAAAAQAAuWPwpF8PPPUAAwPoAAAAAOc1IsUAAAAA5zUixQAAAAAAAAAAAAAAAwACAAAAAAAAAAEAAAMg/zgAAAAAAAAAAAAAAAEAAAAAAAAAAAAAAAAAAAABAfQAAAAAAAAAAFAAAAMAAAAAAAQANgABAAAAAAABAAcAAAABAAAAAAACAAcABwADAAEECQABAA4ADgADAAEECQACAA4AHENmZkJvbWJSZWd1bGFyAEMAZgBmAEIAbwBtAGIAUgBlAGcAdQBsAGEAcgADAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"),
            ("cff2_local", "T1RUTwAJAAAAAAAAQ0ZGMgAAAAAAAACcAAABkk9TLzIAAAAAAAACMAAAAGBjbWFwAAAAAAAAApAAAAA0aGVhZAAAAAAAAALEAAAANmhoZWEAAAAAAAAC/AAAACRobXR4AAAAAAAAAyAAAAAIbWF4cAAAAAAAAAMoAAAABm5hbWUAAAAAAAADMAAAAGBwb3N0AAAAAAAAA5AAAAAgAgAFABMdAAAANBEdAAAAHBgdAAAAXwwkAAAAAAAWAAEAAAAMAAEAAAAQAAAAAAAAAAAAAAAAAAMEAAAAAQAAAAEAAAAMAAAAF+/vFe+LBYvvBSAK7+8V74sFi+8FIAoAAAABBAAAAAEAAAAMHQAAAAYdAAAAdxIdAAAABhMAAAAHBAAAAAEAAAApAAAAUQAAAHkAAAChAAAAyQAAAPEAAADxIQohCiEKIQohCiEKIQohCiEKIQohCiEKIQohCiEKIQohCiEKIQohCiIKIgoiCiIKIgoiCiIKIgoiCiIKIgoiCiIKIgoiCiIKIgoiCiIKIgojCiMKIwojCiMKIwojCiMKIwojCiMKIwojCiMKIwojCiMKIwojCiMKJAokCiQKJAokCiQKJAokCiQKJAokCiQKJAokCiQKJAokCiQKJAokCiUKJQolCiUKJQolCiUKJQolCiUKJQolCiUKJQolCiUKJQolCiUKJQomCiYKJgomCiYKJgomCiYKJgomCiYKJgomCiYKJgomCiYKJgomCiYKAAAAAwH0AZAABQAEAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAABAAAAAAAAAAAAAAAAPz8/PwAAAEEAQgAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAgAAAAAAACAAAAAwAAABQAAwABAAAAFAAEACAAAAAEAAQAAQAAAEL//wAAAEH////AAAEAAAAAAAEAAAABAAC5Y/CkXw889QADA+gAAAAA5zUixQAAAADnNSLFAAAAAAAAAAAAAAADAAIAAAAAAAAAAQAAAyD/OAAAAAAAAAAAAAAAAQAAAAAAAAAAAAAAAAAAAAEB9AAAAAAAAAAAUAAAAwAAAAAABAA2AAEAAAAAAAEABwAAAAEAAAAAAAIABwAHAAMAAQQJAAEADgAOAAMAAQQJAAIADgAcQ2ZmQm9tYlJlZ3VsYXIAQwBmAGYAQgBvAG0AYgBSAGUAZwB1AGwAYQByAAMAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA="),
            ("cff2_local_ffff", "T1RUTwAJAAAAAAAAQ0ZGMgAAAAAAAACcAAABk09TLzIAAAAAAAACMAAAAGBjbWFwAAAAAAAAApAAAAA0aGVhZAAAAAAAAALEAAAANmhoZWEAAAAAAAAC/AAAACRobXR4AAAAAAAAAyAAAAAIbWF4cAAAAAAAAAMoAAAABm5hbWUAAAAAAAADMAAAAGBwb3N0AAAAAAAAA5AAAAAgAgAFABMdAAAANREdAAAAHRgdAAAAYAwk/////wEAFgABAAAADAABAAAAEAAAAAAAAAAAAAAAAAADBAAAAAEAAAABAAAADAAAABfv7xXviwWL7wUgCu/vFe+LBYvvBSAKAAAAAQQAAAABAAAADB0AAAAGHQAAAHgSHQAAAAYTAAAABwQAAAABAAAAKQAAAFEAAAB5AAAAoQAAAMkAAADxAAAA8SEKIQohCiEKIQohCiEKIQohCiEKIQohCiEKIQohCiEKIQohCiEKIQoiCiIKIgoiCiIKIgoiCiIKIgoiCiIKIgoiCiIKIgoiCiIKIgoiCiIKIwojCiMKIwojCiMKIwojCiMKIwojCiMKIwojCiMKIwojCiMKIwojCiQKJAokCiQKJAokCiQKJAokCiQKJAokCiQKJAokCiQKJAokCiQKJAolCiUKJQolCiUKJQolCiUKJQolCiUKJQolCiUKJQolCiUKJQolCiUKJgomCiYKJgomCiYKJgomCiYKJgomCiYKJgomCiYKJgomCiYKJgomCgAAAwH0AZAABQAEAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAABAAAAAAAAAAAAAAAAPz8/PwAAAEEAQgAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAgAAAAAAACAAAAAwAAABQAAwABAAAAFAAEACAAAAAEAAQAAQAAAEL//wAAAEH////AAAEAAAAAAAEAAAABAAC5Y/CkXw889QADA+gAAAAA5zUixQAAAADnNSLFAAAAAAAAAAAAAAADAAIAAAAAAAAAAQAAAyD/OAAAAAAAAAAAAAAAAQAAAAAAAAAAAAAAAAAAAAEB9AAAAAAAAAAAUAAAAwAAAAAABAA2AAEAAAAAAAEABwAAAAEAAAAAAAIABwAHAAMAAQQJAAEADgAOAAMAAQQJAAIADgAcQ2ZmQm9tYlJlZ3VsYXIAQwBmAGYAQgBvAG0AYgBSAGUAZwB1AGwAYQByAAMAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA="),
            ("name_last0", "T1RUTwAJAAAAAAAAQ0ZGIAAAAAAAAACcAAABvE9TLzIAAAAAAAACWAAAAGBjbWFwAAAAAAAAArgAAAA0aGVhZAAAAAAAAALsAAAANmhoZWEAAAAAAAADJAAAACRobXR4AAAAAAAAA0gAAAAIbWF4cAAAAAAAAANQAAAABm5hbWUAAAAAAAADWAAAAGBwb3N0AAAAAAAAA7gAAAAgAQAEBAABAQEAAAEEAAAAAQAAAAcdAAABkBEAAAAJBAAAAAEAAAAqAAAAUwAAAHwAAAClAAAAzgAAAPcAAAEgAAABSQAAAUohHSEdIR0hHSEdIR0hHSEdIR0hHSEdIR0hHSEdIR0hHSEdIR0hHSEdCyIdIh0iHSIdIh0iHSIdIh0iHSIdIh0iHSIdIh0iHSIdIh0iHSIdIh0LIx0jHSMdIx0jHSMdIx0jHSMdIx0jHSMdIx0jHSMdIx0jHSMdIx0jHQskHSQdJB0kHSQdJB0kHSQdJB0kHSQdJB0kHSQdJB0kHSQdJB0kHSQdCyUdJR0lHSUdJR0lHSUdJR0lHSUdJR0lHSUdJR0lHSUdJR0lHSUdJR0LJh0mHSYdJh0mHSYdJh0mHSYdJh0mHSYdJh0mHSYdJh0mHSYdJh0mHQsnHScdJx0nHScdJx0nHScdJx0nHScdJx0nHScdJx0nHScdJx0nHScdCygdKB0oHSgdKB0oHSgdKB0oHSgdKB0oHSgdKB0oHSgdKB0oHSgdKB0LCwADBAAAAAEAAAACAAAADgAAABoO7+8V74sFi+8FIB0O7+8V74sFi+8FIB0OAAMB9AGQAAUABAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAQAAAAAAAAAAAAAAAD8/Pz8AAABBAEIAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAIAAAAAAAAgAAAAMAAAAUAAMAAQAAABQABAAgAAAABAAEAAEAAABC//8AAABB////wAABAAAAAAABAAAAAQAAuWPwpF8PPPUAAwPoAAAAAOc1IsUAAAAA5zUixQAAAAAAAAAAAAAAAwACAAAAAAAAAAEAAAMg/zgAAAAAAAAAAAAAAAEAAAAAAAAAAAAAAAAAAAABAfQAAAAAAAAAAFAAAAMAAAAAAAQANgABAAAAAAABAAcAAAABAAAAAAACAAcABwADAAEECQABAA4ADgADAAEECQACAA4AHENmZkJvbWJSZWd1bGFyAEMAZgBmAEIAbwBtAGIAUgBlAGcAdQBsAGEAcgADAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"),
            ("string_last0", "T1RUTwAJAAAAAAAAQ0ZGIAAAAAAAAACcAAAByU9TLzIAAAAAAAACaAAAAGBjbWFwAAAAAAAAAsgAAAA0aGVhZAAAAAAAAAL8AAAANmhoZWEAAAAAAAADNAAAACRobXR4AAAAAAAAA1gAAAAIbWF4cAAAAAAAAANgAAAABm5hbWUAAAAAAAADaAAAAGBwb3N0AAAAAAAAA8gAAAAgAQAEBAABBAAAAAEAAAAFQm9tYgABBAAAAAEAAAAHHQAAAZ0RAAEBAQAACQQAAAABAAAAKgAAAFMAAAB8AAAApQAAAM4AAAD3AAABIAAAAUkAAAFKIR0hHSEdIR0hHSEdIR0hHSEdIR0hHSEdIR0hHSEdIR0hHSEdIR0hHQsiHSIdIh0iHSIdIh0iHSIdIh0iHSIdIh0iHSIdIh0iHSIdIh0iHSIdCyMdIx0jHSMdIx0jHSMdIx0jHSMdIx0jHSMdIx0jHSMdIx0jHSMdIx0LJB0kHSQdJB0kHSQdJB0kHSQdJB0kHSQdJB0kHSQdJB0kHSQdJB0kHQslHSUdJR0lHSUdJR0lHSUdJR0lHSUdJR0lHSUdJR0lHSUdJR0lHSUdCyYdJh0mHSYdJh0mHSYdJh0mHSYdJh0mHSYdJh0mHSYdJh0mHSYdJh0LJx0nHScdJx0nHScdJx0nHScdJx0nHScdJx0nHScdJx0nHScdJx0nHQsoHSgdKB0oHSgdKB0oHSgdKB0oHSgdKB0oHSgdKB0oHSgdKB0oHSgdCwsAAwQAAAABAAAAAgAAAA4AAAAaDu/vFe+LBYvvBSAdDu/vFe+LBYvvBSAdDgAAAAADAfQBkAAFAAQAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAEAAAAAAAAAAAAAAAA/Pz8/AAAAQQBCAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAACAAAAAAAAIAAAADAAAAFAADAAEAAAAUAAQAIAAAAAQABAABAAAAQv//AAAAQf///8AAAQAAAAAAAQAAAAEAALlj8KRfDzz1AAMD6AAAAADnNSLFAAAAAOc1IsUAAAAAAAAAAAAAAAMAAgAAAAAAAAABAAADIP84AAAAAAAAAAAAAAABAAAAAAAAAAAAAAAAAAAAAQH0AAAAAAAAAABQAAADAAAAAAAEADYAAQAAAAAAAQAHAAAAAQAAAAAAAgAHAAcAAwABBAkAAQAOAA4AAwABBAkAAgAOABxDZmZCb21iUmVndWxhcgBDAGYAZgBCAG8AbQBiAFIAZQBnAHUAbABhAHIAAwAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=="),
        ];
        for (name, face) in bombs {
            assert!(
                super::composites_past_reason(&decode(face)).is_some(),
                "{name} is refused"
            );
        }
        let fine: &[(&str, &str)] = &[
            ("benign", "T1RUTwAJAAAAAAAAQ0ZGIAAAAAAAAACcAAABYk9TLzIAAAAAAAACAAAAAGBjbWFwAAAAAAAAAmAAAAA0aGVhZAAAAAAAAAKUAAAANmhoZWEAAAAAAAACzAAAACRobXR4AAAAAAAAAvAAAAAIbWF4cAAAAAAAAAL4AAAABm5hbWUAAAAAAAADAAAAAGBwb3N0AAAAAAAAA2AAAAAgAQAEBAABBAAAAAEAAAAFQm9tYgABAQEHHQAAAToRAAAABwQAAAABAAAAKgAAAFMAAAB8AAAApQAAAM4AAAD3AAAA+CEdIR0hHSEdIR0hHSEdIR0hHSEdIR0hHSEdIR0hHSEdIR0hHSEdIR0LIh0iHSIdIh0iHSIdIh0iHSIdIh0iHSIdIh0iHSIdIh0iHSIdIh0iHQsjHSMdIx0jHSMdIx0jHSMdIx0jHSMdIx0jHSMdIx0jHSMdIx0jHSMdCyQdJB0kHSQdJB0kHSQdJB0kHSQdJB0kHSQdJB0kHSQdJB0kHSQdJB0LJR0lHSUdJR0lHSUdJR0lHSUdJR0lHSUdJR0lHSUdJR0lHSUdJR0lHQsmHSYdJh0mHSYdJh0mHSYdJh0mHSYdJh0mHSYdJh0mHSYdJh0mHSYdCwsAAwQAAAABAAAAAgAAAAwAAAAWDu/vFe+LBYvvBQ7v7xXviwWL7wUOAAAAAwH0AZAABQAEAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAABAAAAAAAAAAAAAAAAPz8/PwAAAEEAQgAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAgAAAAAAACAAAAAwAAABQAAwABAAAAFAAEACAAAAAEAAQAAQAAAEL//wAAAEH////AAAEAAAAAAAEAAAABAAC5Y/CkXw889QADA+gAAAAA5zUixQAAAADnNSLFAAAAAAAAAAAAAAADAAIAAAAAAAAAAQAAAyD/OAAAAAAAAAAAAAAAAQAAAAAAAAAAAAAAAAAAAAEB9AAAAAAAAAAAUAAAAwAAAAAABAA2AAEAAAAAAAEABwAAAAEAAAAAAAIABwAHAAMAAQQJAAEADgAOAAMAAQQJAAIADgAcQ2ZmQm9tYlJlZ3VsYXIAQwBmAGYAQgBvAG0AYgBSAGUAZwB1AGwAYQByAAMAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA="),
            ("cid_3_3", "T1RUTwAJAAAAAAAAQ0ZGIAAAAAAAAACcAAAAdU9TLzIAAAAAAAABFAAAAGBjbWFwAAAAAAAAAXQAAAA0aGVhZAAAAAAAAAGoAAAANmhoZWEAAAAAAAAB4AAAACRobXR4AAAAAAAAAgQAAAAIbWF4cAAAAAAAAAIMAAAABm5hbWUAAAAAAAACFAAAAGBwb3N0AAAAAAAAAnQAAAAgAQAEBAABBAAAAAEAAAAFQm9tYgABAQEsHQAAAAAdAAAAAB0AAAAADB4dAAAAXQ8dAAAARxEdAAAAYgwkHQAAAGcMJQAAAAAAAwQAAAABAAAAAgAAAAMAAAAEDg4OAgABAAEAAQEBAQMAA///AP//AP//AAADAAAAAAMB9AGQAAUABAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAQAAAAAAAAAAAAAAAD8/Pz8AAABBAEIAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAIAAAAAAAAgAAAAMAAAAUAAMAAQAAABQABAAgAAAABAAEAAEAAABC//8AAABB////wAABAAAAAAABAAAAAQAAuWPwpF8PPPUAAwPoAAAAAOc1IsUAAAAA5zUixQAAAAAAAAAAAAAAAwACAAAAAAAAAAEAAAMg/zgAAAAAAAAAAAAAAAEAAAAAAAAAAAAAAAAAAAABAfQAAAAAAAAAAFAAAAMAAAAAAAQANgABAAAAAAABAAcAAAABAAAAAAACAAcABwADAAEECQABAA4ADgADAAEECQACAA4AHENmZkJvbWJSZWd1bGFyAEMAZgBmAEIAbwBtAGIAUgBlAGcAdQBsAGEAcgADAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"),
        ];
        for (name, face) in fine {
            assert_eq!(
                super::composites_past_reason(&decode(face)),
                None,
                "{name} is a letter"
            );
        }
        // A list said to hold all ones, alone, is not a reason to stop.
        let ffff = decode("T1RUTwAJAAAAAAAAQ0ZGMgAAAAAAAACcAAAAWU9TLzIAAAAAAAAA+AAAAGBjbWFwAAAAAAAAAVgAAAA0aGVhZAAAAAAAAAGMAAAANmhoZWEAAAAAAAABxAAAACRobXR4AAAAAAAAAegAAAAIbWF4cAAAAAAAAAHwAAAABm5hbWUAAAAAAAAB+AAAAGBwb3N0AAAAAAAAAlgAAAAgAgAFAAwdAAAALhEdAAAAFhj/////AQAWAAEAAAAMAAEAAAAQAAAAAAAAAAAAAAAAAAMEAAAAAQAAAAEAAAAMAAAAF+/vFe+LBYvvBSAd7+8V74sFi+8FIB0AAAAAAwH0AZAABQAEAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAABAAAAAAAAAAAAAAAAPz8/PwAAAEEAQgAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAgAAAAAAACAAAAAwAAABQAAwABAAAAFAAEACAAAAAEAAQAAQAAAEL//wAAAEH////AAAEAAAAAAAEAAAABAAC5Y/CkXw889QADA+gAAAAA5zUixQAAAADnNSLFAAAAAAAAAAAAAAADAAIAAAAAAAAAAQAAAyD/OAAAAAAAAAAAAAAAAQAAAAAAAAAAAAAAAAAAAAEB9AAAAAAAAAAAUAAAAwAAAAAABAA2AAEAAAAAAAEABwAAAAEAAAAAAAIABwAHAAMAAQQJAAEADgAOAAMAAQQJAAIADgAcQ2ZmQm9tYlJlZ3VsYXIAQwBmAGYAQgBvAG0AYgBSAGUAZwB1AGwAYQByAAMAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=");
        let _ = super::composites_past_reason(&ffff);
    }

    #[test]
    fn faces_that_point_the_count_elsewhere_through_their_dicts_are_refused() {
        let decode = |s: &str| -> Vec<u8> {
            let table: Vec<u8> =
                b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/".to_vec();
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
        };
        let bombs: &[(&str, &str)] = &[
            ("x-cff1-int", "T1RUTwAJABAAAACAQ0ZGIGewqQIAAACcAAABck9TLzJBOEHfAAACEAAAAGBjbWFwAAwAlgAAAnAAAAA0aGVhZDOMAwEAAAKkAAAANmhoZWEDIf86AAAC3AAAACRobXR4AlgAAAAAAwAAAAAKbWF4cAAEUAAAAAMMAAAABm5hbWVTOk90AAADFAAAAFdwb3N0AAMAAAAAA2wAAAAgAQAEBAABBAAAAAEAAAACWAABBAAAAAEAAAASHQAAADARHQAAAAYdAAAAgRIAAAAAAAQEAAAAAQAAAA4AAAAdAAAALAAAADvv7xX3wAb3wAf7wAYOIArv7xX3wAb3wAf7wAYOIArv7xX3wAb3wAf7wAYOIArv7xX3wAb3wAf7wAYOHQAAAAYTAAkEAAAAAQAAABkAAAAxAAAASQAAAGEAAAB5AAAAkQAAAKkAAADBAAAAwSEKIQohCiEKIQohCiEKIQohCiEKIQohCiIKIgoiCiIKIgoiCiIKIgoiCiIKIgoiCiMKIwojCiMKIwojCiMKIwojCiMKIwojCiQKJAokCiQKJAokCiQKJAokCiQKJAokCiUKJQolCiUKJQolCiUKJQolCiUKJQolCiYKJgomCiYKJgomCiYKJgomCiYKJgomCicKJwonCicKJwonCicKJwonCicKJwonCigKKAooCigKKAooCigKKAooCigKKAooCgAAAAMCWAGQAAUABAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAQAAAAAAAAAAAAAAAD8/Pz8AAABBAEMAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAIAAAAAAAAgAAAAMAAAAUAAMAAQAAABQABAAgAAAABAAEAAEAAABD//8AAABB////wAABAAAAAAABAAAAAQAABgonP18PPPUAAwPoAAAAAOc1zXEAAAAA5zXNcQAAAAAAAAAAAAAAAwACAAAAAAAAAAEAAAMg/zgAAAAAAAAAAAAAAAEAAAAAAAAAAAAAAAAAAAABAlgAAAAAAAAAAAAAAABQAAAEAAAAAAAEADYAAQAAAAAAAQAEAAAAAQAAAAAAAgAHAAQAAwABBAkAAQAIAAsAAwABBAkAAgAOABNCb21iUmVndWxhcgBCAG8AbQBiAFIAZQBnAHUAbABhAHIAAAMAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA="),
            ("x-cff1-real-charstrings", "T1RUTwAJABAAAACAQ0ZGIPcoh9MAAACcAAABcU9TLzJBOEHfAAACEAAAAGBjbWFwAAwAlgAAAnAAAAA0aGVhZDOMAwEAAAKkAAAANmhoZWEDIf86AAAC3AAAACRobXR4AlgAAAAAAwAAAAAKbWF4cAAEUAAAAAMMAAAABm5hbWVTOk90AAADFAAAAFdwb3N0AAMAAAAAA2wAAAAgAQAEBAABBAAAAAEAAAACWAABBAAAAAEAAAARHkeg/xEdAAAABh0AAACAEgAAAAAABAQAAAABAAAADgAAAB0AAAAsAAAAO+/vFffABvfAB/vABg4gCu/vFffABvfAB/vABg4gCu/vFffABvfAB/vABg4gCu/vFffABvfAB/vABg4dAAAABhMACQQAAAABAAAAGQAAADEAAABJAAAAYQAAAHkAAACRAAAAqQAAAMEAAADBIQohCiEKIQohCiEKIQohCiEKIQohCiEKIgoiCiIKIgoiCiIKIgoiCiIKIgoiCiIKIwojCiMKIwojCiMKIwojCiMKIwojCiMKJAokCiQKJAokCiQKJAokCiQKJAokCiQKJQolCiUKJQolCiUKJQolCiUKJQolCiUKJgomCiYKJgomCiYKJgomCiYKJgomCiYKJwonCicKJwonCicKJwonCicKJwonCicKKAooCigKKAooCigKKAooCigKKAooCigKAAAAAAMCWAGQAAUABAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAQAAAAAAAAAAAAAAAD8/Pz8AAABBAEMAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAIAAAAAAAAgAAAAMAAAAUAAMAAQAAABQABAAgAAAABAAEAAEAAABD//8AAABB////wAABAAAAAAABAAAAAQAABgonP18PPPUAAwPoAAAAAOc1zXEAAAAA5zXNcQAAAAAAAAAAAAAAAwACAAAAAAAAAAEAAAMg/zgAAAAAAAAAAAAAAAEAAAAAAAAAAAAAAAAAAAABAlgAAAAAAAAAAAAAAABQAAAEAAAAAAAEADYAAQAAAAAAAQAEAAAAAQAAAAAAAgAHAAQAAwABBAkAAQAIAAsAAwABBAkAAgAOABNCb21iUmVndWxhcgBCAG8AbQBiAFIAZQBnAHUAbABhAHIAAAMAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA="),
            ("x-cff1-real-subrs", "T1RUTwAJABAAAACAQ0ZGIG177T8AAACcAAABcE9TLzJBOEHfAAACDAAAAGBjbWFwAAwAlgAAAmwAAAA0aGVhZDOMAwEAAAKgAAAANmhoZWEDIf86AAAC2AAAACRobXR4AlgAAAAAAvwAAAAKbWF4cAAEUAAAAAMIAAAABm5hbWVTOk90AAADEAAAAFdwb3N0AAMAAAAAA2gAAAAgAQAEBAABBAAAAAEAAAACWAABBAAAAAEAAAASHQAAADARHQAAAAQdAAAAgRIAAAAAAAQEAAAAAQAAAA4AAAAdAAAALAAAADvv7xX3wAb3wAf7wAYOIArv7xX3wAb3wAf7wAYOIArv7xX3wAb3wAf7wAYOIArv7xX3wAb3wAf7wAYOHkoPEwAJBAAAAAEAAAAZAAAAMQAAAEkAAABhAAAAeQAAAJEAAACpAAAAwQAAAMEhCiEKIQohCiEKIQohCiEKIQohCiEKIQoiCiIKIgoiCiIKIgoiCiIKIgoiCiIKIgojCiMKIwojCiMKIwojCiMKIwojCiMKIwokCiQKJAokCiQKJAokCiQKJAokCiQKJAolCiUKJQolCiUKJQolCiUKJQolCiUKJQomCiYKJgomCiYKJgomCiYKJgomCiYKJgonCicKJwonCicKJwonCicKJwonCicKJwooCigKKAooCigKKAooCigKKAooCigKKAoAAwJYAZAABQAEAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAABAAAAAAAAAAAAAAAAPz8/PwAAAEEAQwAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAgAAAAAAACAAAAAwAAABQAAwABAAAAFAAEACAAAAAEAAQAAQAAAEP//wAAAEH////AAAEAAAAAAAEAAAABAAAGCic/Xw889QADA+gAAAAA5zXNcQAAAADnNc1xAAAAAAAAAAAAAAADAAIAAAAAAAAAAQAAAyD/OAAAAAAAAAAAAAAAAQAAAAAAAAAAAAAAAAAAAAECWAAAAAAAAAAAAAAAAFAAAAQAAAAAAAQANgABAAAAAAABAAQAAAABAAAAAAACAAcABAADAAEECQABAAgACwADAAEECQACAA4AE0JvbWJSZWd1bGFyAEIAbwBtAGIAUgBlAGcAdQBsAGEAcgAAAwAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=="),
            ("x-cff1-two-charstrings", "T1RUTwAJABAAAACAQ0ZGICyMJJYAAACcAAABw09TLzJBOEHfAAACYAAAAGBjbWFwAAwAlgAAAsAAAAA0aGVhZDOMAwEAAAL0AAAANmhoZWEDIf86AAADLAAAACRobXR4AlgAAAAAA1AAAAAKbWF4cAAEUAAAAANcAAAABm5hbWVTOk90AAADZAAAAFdwb3N0AAMAAAAAA7wAAAAgAQAEBAABBAAAAAEAAAACWAABBAAAAAEAAAAYHQAAAIcRHQAAADYRHQAAAAYdAAAA0hIAAAAAAAQEAAAAAQAAAA4AAAAdAAAALAAAADvv7xX3wAb3wAf7wAYOIArv7xX3wAb3wAf7wAYOIArv7xX3wAb3wAf7wAYOIArv7xX3wAb3wAf7wAYOAAQEAAAAAQAAAA4AAAAbAAAAKAAAADXv7xX3wAb3wAf7wAYO7+8V98AG98AH+8AGDu/vFffABvfAB/vABg7v7xX3wAb3wAf7wAYOHQAAAAYTAAkEAAAAAQAAABkAAAAxAAAASQAAAGEAAAB5AAAAkQAAAKkAAADBAAAAwSEKIQohCiEKIQohCiEKIQohCiEKIQohCiIKIgoiCiIKIgoiCiIKIgoiCiIKIgoiCiMKIwojCiMKIwojCiMKIwojCiMKIwojCiQKJAokCiQKJAokCiQKJAokCiQKJAokCiUKJQolCiUKJQolCiUKJQolCiUKJQolCiYKJgomCiYKJgomCiYKJgomCiYKJgomCicKJwonCicKJwonCicKJwonCicKJwonCigKKAooCigKKAooCigKKAooCigKKAooCgAAAwJYAZAABQAEAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAABAAAAAAAAAAAAAAAAPz8/PwAAAEEAQwAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAgAAAAAAACAAAAAwAAABQAAwABAAAAFAAEACAAAAAEAAQAAQAAAEP//wAAAEH////AAAEAAAAAAAEAAAABAAAGCic/Xw889QADA+gAAAAA5zXNcQAAAADnNc1xAAAAAAAAAAAAAAADAAIAAAAAAAAAAQAAAyD/OAAAAAAAAAAAAAAAAQAAAAAAAAAAAAAAAAAAAAECWAAAAAAAAAAAAAAAAFAAAAQAAAAAAAQANgABAAAAAAABAAQAAAABAAAAAAACAAcABAADAAEECQABAAgACwADAAEECQACAA4AE0JvbWJSZWd1bGFyAEIAbwBtAGIAUgBlAGcAdQBsAGEAcgAAAwAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=="),
            ("x-cff1-two-privates", "T1RUTwAJABAAAACAQ0ZGIOQfpTcAAACcAAABt09TLzJBOEHfAAACVAAAAGBjbWFwAAwAlgAAArQAAAA0aGVhZDOMAwEAAALoAAAANmhoZWEDIf86AAADIAAAACRobXR4AlgAAAAAA0QAAAAKbWF4cAAEUAAAAANQAAAABm5hbWVTOk90AAADWAAAAFdwb3N0AAMAAAAAA7AAAAAgAQAEBAABBAAAAAEAAAACWAABBAAAAAEAAAAdHQAAADsRHQAAAAYdAAAAjBIdAAAABh0AAADGEgAAAAAABAQAAAABAAAADgAAAB0AAAAsAAAAO+/vFffABvfAB/vABg4gCu/vFffABvfAB/vABg4gCu/vFffABvfAB/vABg4gCu/vFffABvfAB/vABg4dAAAABhMACQQAAAABAAAAAgAAAAMAAAAEAAAABQAAAAYAAAAHAAAACAAAAAkAAAAKCwsLCwsLCwsLHQAAAAYTAAkEAAAAAQAAABkAAAAxAAAASQAAAGEAAAB5AAAAkQAAAKkAAADBAAAAwSEKIQohCiEKIQohCiEKIQohCiEKIQohCiIKIgoiCiIKIgoiCiIKIgoiCiIKIgoiCiMKIwojCiMKIwojCiMKIwojCiMKIwojCiQKJAokCiQKJAokCiQKJAokCiQKJAokCiUKJQolCiUKJQolCiUKJQolCiUKJQolCiYKJgomCiYKJgomCiYKJgomCiYKJgomCicKJwonCicKJwonCicKJwonCicKJwonCigKKAooCigKKAooCigKKAooCigKKAooCgAAAwJYAZAABQAEAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAABAAAAAAAAAAAAAAAAPz8/PwAAAEEAQwAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAgAAAAAAACAAAAAwAAABQAAwABAAAAFAAEACAAAAAEAAQAAQAAAEP//wAAAEH////AAAEAAAAAAAEAAAABAAAGCic/Xw889QADA+gAAAAA5zXNcQAAAADnNc1xAAAAAAAAAAAAAAADAAIAAAAAAAAAAQAAAyD/OAAAAAAAAAAAAAAAAQAAAAAAAAAAAAAAAAAAAAECWAAAAAAAAAAAAAAAAFAAAAQAAAAAAAQANgABAAAAAAABAAQAAAABAAAAAAACAAcABAADAAEECQABAAgACwADAAEECQACAA4AE0JvbWJSZWd1bGFyAEIAbwBtAGIAUgBlAGcAdQBsAGEAcgAAAwAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=="),
            ("x-cff1-two-subrs", "T1RUTwAJABAAAACAQ0ZGII6k1d4AAACcAAABrE9TLzJBOEHfAAACSAAAAGBjbWFwAAwAlgAAAqgAAAA0aGVhZDOMAwEAAALcAAAANmhoZWEDIf86AAADFAAAACRobXR4AlgAAAAAAzgAAAAKbWF4cAAEUAAAAANEAAAABm5hbWVTOk90AAADTAAAAFdwb3N0AAMAAAAAA6QAAAAgAQAEBAABBAAAAAEAAAACWAABBAAAAAEAAAASHQAAADARHQAAAAwdAAAAgRIAAAAAAAQEAAAAAQAAAA4AAAAdAAAALAAAADvv7xX3wAb3wAf7wAYOIArv7xX3wAb3wAf7wAYOIArv7xX3wAb3wAf7wAYOIArv7xX3wAb3wAf7wAYOHQAAAAwTHQAAAEATAAkEAAAAAQAAAAIAAAADAAAABAAAAAUAAAAGAAAABwAAAAgAAAAJAAAACgsLCwsLCwsLCwAJBAAAAAEAAAAZAAAAMQAAAEkAAABhAAAAeQAAAJEAAACpAAAAwQAAAMEhCiEKIQohCiEKIQohCiEKIQohCiEKIQoiCiIKIgoiCiIKIgoiCiIKIgoiCiIKIgojCiMKIwojCiMKIwojCiMKIwojCiMKIwokCiQKJAokCiQKJAokCiQKJAokCiQKJAolCiUKJQolCiUKJQolCiUKJQolCiUKJQomCiYKJgomCiYKJgomCiYKJgomCiYKJgonCicKJwonCicKJwonCicKJwonCicKJwooCigKKAooCigKKAooCigKKAooCigKKAoAAwJYAZAABQAEAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAABAAAAAAAAAAAAAAAAPz8/PwAAAEEAQwAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAgAAAAAAACAAAAAwAAABQAAwABAAAAFAAEACAAAAAEAAQAAQAAAEP//wAAAEH////AAAEAAAAAAAEAAAABAAAGCic/Xw889QADA+gAAAAA5zXNcQAAAADnNc1xAAAAAAAAAAAAAAADAAIAAAAAAAAAAQAAAyD/OAAAAAAAAAAAAAAAAQAAAAAAAAAAAAAAAAAAAAECWAAAAAAAAAAAAAAAAFAAAAQAAAAAAAQANgABAAAAAAABAAQAAAABAAAAAAACAAcABAADAAEECQABAAgACwADAAEECQACAA4AE0JvbWJSZWd1bGFyAEIAbwBtAGIAUgBlAGcAdQBsAGEAcgAAAwAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=="),
            ("x-cff2-fd0-empty", "T1RUTwAKABAAAACQQ0ZGMgmFg0cAAACsAAABpU9TLzJBOEHfAAACVAAAAGBjbWFwAAwAlgAAArQAAAA0ZnZhcnzxaZIAAALoAAAAJGhlYWRo2NXOAAADDAAAADZoaGVhAyH/OgAAA0QAAAAkaG10eAJYAAAAAANoAAAACm1heHAABFAAAAADdAAAAAZuYW1lNwkYrwAAA3wAAABacG9zdABQACUAAAPYAAAAKgIABQATHQAAABwRHQAAAGsMJB0AAAGFGAAAAAAAAAAEBAAAAAEAAAANAAAAGwAAACkAAAA37+8V98AG98AH+8AGIArv7xX3wAb3wAf7wAYgCu/vFffABvfAB/vABiAK7+8V98AG98AH+8AGAAAAAgQAAAABAAAADAAAABcdAAAAAB0AAACSEh0AAAAGHQAAAJISHQAAAAYTAAAACQQAAAABAAAAGQAAADEAAABJAAAAYQAAAHkAAACRAAAAqQAAAMEAAADBIQohCiEKIQohCiEKIQohCiEKIQohCiEKIgoiCiIKIgoiCiIKIgoiCiIKIgoiCiIKIwojCiMKIwojCiMKIwojCiMKIwojCiMKJAokCiQKJAokCiQKJAokCiQKJAokCiQKJQolCiUKJQolCiUKJQolCiUKJQolCiUKJgomCiYKJgomCiYKJgomCiYKJgomCiYKJwonCicKJwonCicKJwonCicKJwonCicKKAooCigKKAooCigKKAooCigKKAooCigKAB4AAQAAAAwAAQAAABYAAQABAABAAEAAAAAAAAABAAAAAAAAAwJYAZAABQAEAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAABAAAAAAAAAAAAAAAAPz8/PwAAAEEAQwAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAgAAAAAAACAAAAAwAAABQAAwABAAAAFAAEACAAAAAEAAQAAQAAAEP//wAAAEH////AAAEAAAAAAAEAAAAQAAIAAQAUAAAACHdnaHQAZAAAAZAAAAOEAAAAAAEAAAEAAAABAAA7Vvl8Xw889QADA+gAAAAA5zXNuQAAAADnNc25AAAAAAAAAAAAAAADAAIAAAAAAAAAAQAAAyD/OAAAAAAAAAAAAAAAAQAAAAAAAAAAAAAAAAAAAAECWAAAAAAAAAAAAAAAAFAAAAQAAAAAAAQANgABAAAAAAABAAUAAAABAAAAAAACAAcABQADAAEECQABAAoADAADAAEECQACAA4AFkJvbWJWUmVndWxhcgBCAG8AbQBiAFYAUgBlAGcAdQBsAGEAcgAAAAIAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAABAAAACQAJQAmAAA="),
            ("x-cff2-fdselect-benign", "T1RUTwAKABAAAACQQ0ZGMjJks7sAAACsAAAB509TLzJBOEHfAAAClAAAAGBjbWFwAAwAlgAAAvQAAAA0ZnZhcnzxaZIAAAMoAAAAJGhlYWRo2NXOAAADTAAAADZoaGVhAyH/OgAAA4QAAAAkaG10eAJYAAAAAAOoAAAACm1heHAABFAAAAADtAAAAAZuYW1lNwkYrwAAA7wAAABacG9zdABQACUAAAQYAAAAKgIABQAaHQAAACMRHQAAAHIMJB0AAAHHGB0AAACZDCUAAAAAAAAABAQAAAABAAAADQAAABsAAAApAAAAN+/vFffABvfAB/vABiAK7+8V98AG98AH+8AGIArv7xX3wAb3wAf7wAYgCu/vFffABvfAB/vABgAAAAIEAAAAAQAAAAwAAAAXHQAAAAYdAAAAoRIdAAAABh0AAAGUEgMAAQAAAQAEHQAAAAYTAAAACQQAAAABAAAAGQAAADEAAABJAAAAYQAAAHkAAACRAAAAqQAAAMEAAADBIQohCiEKIQohCiEKIQohCiEKIQohCiEKIgoiCiIKIgoiCiIKIgoiCiIKIgoiCiIKIwojCiMKIwojCiMKIwojCiMKIwojCiMKJAokCiQKJAokCiQKJAokCiQKJAokCiQKJQolCiUKJQolCiUKJQolCiUKJQolCiUKJgomCiYKJgomCiYKJgomCiYKJgomCiYKJwonCicKJwonCicKJwonCicKJwonCicKKAooCigKKAooCigKKAooCigKKAooCigKHQAAAAYTAAAACQQAAAABAAAAAQAAAAEAAAABAAAAAQAAAAEAAAABAAAAAQAAAAEAAAABAB4AAQAAAAwAAQAAABYAAQABAABAAEAAAAAAAAABAAAAAAMCWAGQAAUABAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAQAAAAAAAAAAAAAAAD8/Pz8AAABBAEMAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAIAAAAAAAAgAAAAMAAAAUAAMAAQAAABQABAAgAAAABAAEAAEAAABD//8AAABB////wAABAAAAAAABAAAAEAACAAEAFAAAAAh3Z2h0AGQAAAGQAAADhAAAAAABAAABAAAAAQAAO1b5fF8PPPUAAwPoAAAAAOc1zbkAAAAA5zXNuQAAAAAAAAAAAAAAAwACAAAAAAAAAAEAAAMg/zgAAAAAAAAAAAAAAAEAAAAAAAAAAAAAAAAAAAABAlgAAAAAAAAAAAAAAABQAAAEAAAAAAAEADYAAQAAAAAAAQAFAAAAAQAAAAAAAgAHAAUAAwABBAkAAQAKAAwAAwABBAkAAgAOABZCb21iVlJlZ3VsYXIAQgBvAG0AYgBWAFIAZQBnAHUAbABhAHIAAAACAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAQAAAAkACUAJgAA"),
            ("x-cff2-fdselect-bomb", "T1RUTwAKABAAAACQQ0ZGMjJksrsAAACsAAAB509TLzJBOEHfAAAClAAAAGBjbWFwAAwAlgAAAvQAAAA0ZnZhcnzxaZIAAAMoAAAAJGhlYWRo2NXOAAADTAAAADZoaGVhAyH/OgAAA4QAAAAkaG10eAJYAAAAAAOoAAAACm1heHAABFAAAAADtAAAAAZuYW1lNwkYrwAAA7wAAABacG9zdABQACUAAAQYAAAAKgIABQAaHQAAACMRHQAAAHIMJB0AAAHHGB0AAACZDCUAAAAAAAAABAQAAAABAAAADQAAABsAAAApAAAAN+/vFffABvfAB/vABiAK7+8V98AG98AH+8AGIArv7xX3wAb3wAf7wAYgCu/vFffABvfAB/vABgAAAAIEAAAAAQAAAAwAAAAXHQAAAAYdAAAAoRIdAAAABh0AAAGUEgMAAQAAAAAEHQAAAAYTAAAACQQAAAABAAAAGQAAADEAAABJAAAAYQAAAHkAAACRAAAAqQAAAMEAAADBIQohCiEKIQohCiEKIQohCiEKIQohCiEKIgoiCiIKIgoiCiIKIgoiCiIKIgoiCiIKIwojCiMKIwojCiMKIwojCiMKIwojCiMKJAokCiQKJAokCiQKJAokCiQKJAokCiQKJQolCiUKJQolCiUKJQolCiUKJQolCiUKJgomCiYKJgomCiYKJgomCiYKJgomCiYKJwonCicKJwonCicKJwonCicKJwonCicKKAooCigKKAooCigKKAooCigKKAooCigKHQAAAAYTAAAACQQAAAABAAAAAQAAAAEAAAABAAAAAQAAAAEAAAABAAAAAQAAAAEAAAABAB4AAQAAAAwAAQAAABYAAQABAABAAEAAAAAAAAABAAAAAAMCWAGQAAUABAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAQAAAAAAAAAAAAAAAD8/Pz8AAABBAEMAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAIAAAAAAAAgAAAAMAAAAUAAMAAQAAABQABAAgAAAABAAEAAEAAABD//8AAABB////wAABAAAAAAABAAAAEAACAAEAFAAAAAh3Z2h0AGQAAAGQAAADhAAAAAABAAABAAAAAQAAO1b5fF8PPPUAAwPoAAAAAOc1zbkAAAAA5zXNuQAAAAAAAAAAAAAAAwACAAAAAAAAAAEAAAMg/zgAAAAAAAAAAAAAAAEAAAAAAAAAAAAAAAAAAAABAlgAAAAAAAAAAAAAAABQAAAEAAAAAAAEADYAAQAAAAAAAQAFAAAAAQAAAAAAAgAHAAUAAwABBAkAAQAKAAwAAwABBAkAAgAOABZCb21iVlJlZ3VsYXIAQgBvAG0AYgBWAFIAZQBnAHUAbABhAHIAAAACAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAQAAAAkACUAJgAA"),
            ("x-cff2-one-fd", "T1RUTwAKABAAAACQQ0ZGMndtTBMAAACsAAABlk9TLzJBOEHfAAACRAAAAGBjbWFwAAwAlgAAAqQAAAA0ZnZhcnzxaZIAAALYAAAAJGhlYWRo2NXOAAAC/AAAADZoaGVhAyH/OgAAAzQAAAAkaG10eAJYAAAAAANYAAAACm1heHAABFAAAAADZAAAAAZuYW1lNwkYrwAAA2wAAABacG9zdABQACUAAAPIAAAAKgIABQATHQAAABwRHQAAAGsMJB0AAAF2GAAAAAAAAAAEBAAAAAEAAAANAAAAGwAAACkAAAA37+8V98AG98AH+8AGIArv7xX3wAb3wAf7wAYgCu/vFffABvfAB/vABiAK7+8V98AG98AH+8AGAAAAAQQAAAABAAAADB0AAAAGHQAAAIMSHQAAAAYTAAAACQQAAAABAAAAGQAAADEAAABJAAAAYQAAAHkAAACRAAAAqQAAAMEAAADBIQohCiEKIQohCiEKIQohCiEKIQohCiEKIgoiCiIKIgoiCiIKIgoiCiIKIgoiCiIKIwojCiMKIwojCiMKIwojCiMKIwojCiMKJAokCiQKJAokCiQKJAokCiQKJAokCiQKJQolCiUKJQolCiUKJQolCiUKJQolCiUKJgomCiYKJgomCiYKJgomCiYKJgomCiYKJwonCicKJwonCicKJwonCicKJwonCicKKAooCigKKAooCigKKAooCigKKAooCigKAB4AAQAAAAwAAQAAABYAAQABAABAAEAAAAAAAAABAAAAAAADAlgBkAAFAAQAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAEAAAAAAAAAAAAAAAA/Pz8/AAAAQQBDAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAACAAAAAAAAIAAAADAAAAFAADAAEAAAAUAAQAIAAAAAQABAABAAAAQ///AAAAQf///8AAAQAAAAAAAQAAABAAAgABABQAAAAId2dodABkAAABkAAAA4QAAAAAAQAAAQAAAAEAADtW+XxfDzz1AAMD6AAAAADnNc25AAAAAOc1zbkAAAAAAAAAAAAAAAMAAgAAAAAAAAABAAADIP84AAAAAAAAAAAAAAABAAAAAAAAAAAAAAAAAAAAAQJYAAAAAAAAAAAAAAAAUAAABAAAAAAABAA2AAEAAAAAAAEABQAAAAEAAAAAAAIABwAFAAMAAQQJAAEACgAMAAMAAQQJAAIADgAWQm9tYlZSZWd1bGFyAEIAbwBtAGIAVgBSAGUAZwB1AGwAYQByAAAAAgAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAEAAAAJAAlACYAAA=="),
            // A blend with nothing on the stack: the outliner pops one
            // from nowhere and stops the engine.
            ("cff2_blend_empty", "T1RUTwAMAIAAAwBAQ0ZGMgEttnsAAAKEAAAA00hWQVIAFAAlAAADWAAAACpPUy8yP+tB3wAAATAAAABgU1RBVHhwaIwAAAOEAAAAHGNtYXAAeQBbAAABnAAAADxmdmFye8VpkgAAA6AAAAAkaGVhZC/aKF4AAADMAAAANmhoZWEFegHEAAABBAAAACRobXR4ArwAlgAAAZAAAAAMbWF4cAAFUAAAAAEoAAAABm5hbWWtfpYpAAAB2AAAAH5wb3N0AFEAKAAAAlgAAAAsAAEAAAABAACtNjfEXw889QADA+gAAAAA5zXyYQAAAADnNfJhADIAAAImArwAAAADAAIAAAAAAAAAAQAAAyD/OAAAAlgAMgAyAiYAAQAAAAAAAAAAAAAAAAAAAAEAAFAAAAUAAAADAlgAZAAFAAQAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAEAAAAAAAAAAAAAAAA/Pz8/AAAAIABDAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAACAAAAJYADIAMgAyADIAMgAAAAIAAAADAAAAFAADAAEAAAAUAAQAKAAAAAYABAABAAIAIABD//8AAAAgAEH////k/8AAAQAAAAAAAAAAAAYATgABAAAAAAABAAMAAAABAAAAAAACAAcAAwABAAAAAAEAAAYACgADAAEECQABAAYAEAADAAEECQACAA4AFgADAAEECQEAAAwAJFZhclJlZ3VsYXJXZWlnaHQAVgBhAHIAUgBlAGcAdQBsAGEAcgBXAGUAaQBnAGgAdAAAAAIAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAABQAAACQAJQAmAAMCAAUACPdcDCS8EZwYAAAAAAAeAAEAAAAMAAEAAAAWAAEAAQAAQABAAAAAAAAAAQAAAAAABQEBJEdqjY29Fsf3IIwQ+VBP+yCMEAbb9yCMEP1QFfg4+yCMEAb7jvlQBb0Wx/cgARD5UE/7IIwQBtv3IIwQ/VAV+Dj7IIwQBvuO+VAFvRbH9yCMEPlQT/sgjBAG2/cgjBD9UBX4OPsgjBAG+475UAW9Fsf3IIwQ+VBP+yCMEAbb9yCMEP1QFfg4+yCMEAb7jvlQBQAAAAEBAQWL92cSAAABAAAAAAAUAAAAAAAAAAAAAAAAAAEAAAAMAAEAAAAQAAEAAAAFAAAAAAAAAAEAAQAIAAEAAAAUAAAAAAAAAAJ3Z2h0AQAAAAABAAAAEAACAAEAFAAAAAh3Z2h0AGQAAABkAAADhAAAAAABAA=="),
        ];
        for (name, face) in bombs {
            assert!(
                super::composites_past_reason(&decode(face)).is_some(),
                "{name} is refused"
            );
        }
        let fine: &[(&str, &str)] = &[
            ("x-cff2-benign", "T1RUTwAKABAAAACQQ0ZGMoIaFOkAAACsAAAAvk9TLzJBOEHfAAABbAAAAGBjbWFwAAwAlgAAAcwAAAA0ZnZhcnzxaZIAAAIAAAAAJGhlYWRo2NXOAAACJAAAADZoaGVhAyH/OgAAAlwAAAAkaG10eAJYAAAAAAKAAAAACm1heHAABFAAAAACjAAAAAZuYW1lNwkYrwAAApQAAABacG9zdABQACUAAALwAAAAKgIABQATHQAAABwRHQAAAGcMJB0AAACeGAAAAAAAAAAEBAAAAAEAAAANAAAAGwAAACcAAAAz7+8V98AG98AH+8AGIArv7xX3wAb3wAf7wAbv7xX3wAb3wAf7wAbv7xX3wAb3wAf7wAYAAAABBAAAAAEAAAAMHQAAAAYdAAAAfxIdAAAABhMAAAABBAAAAAEAAAAN7+8V98AG98AH+8AGAB4AAQAAAAwAAQAAABYAAQABAABAAEAAAAAAAAABAAAAAAADAlgBkAAFAAQAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAEAAAAAAAAAAAAAAAA/Pz8/AAAAQQBDAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAACAAAAAAAAIAAAADAAAAFAADAAEAAAAUAAQAIAAAAAQABAABAAAAQ///AAAAQf///8AAAQAAAAAAAQAAABAAAgABABQAAAAId2dodABkAAABkAAAA4QAAAAAAQAAAQAAAAEAADtW+XxfDzz1AAMD6AAAAADnNc25AAAAAOc1zbkAAAAAAAAAAAAAAAMAAgAAAAAAAAABAAADIP84AAAAAAAAAAAAAAABAAAAAAAAAAAAAAAAAAAAAQJYAAAAAAAAAAAAAAAAUAAABAAAAAAABAA2AAEAAAAAAAEABQAAAAEAAAAAAAIABwAFAAMAAQQJAAEACgAMAAMAAQQJAAIADgAWQm9tYlZSZWd1bGFyAEIAbwBtAGIAVgBSAGUAZwB1AGwAYQByAAAAAgAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAEAAAAJAAlACYAAA=="),
            ("var-cff2", "T1RUTwAMAIAAAwBAQ0ZGMgEttnsAAAKEAAAA00hWQVIAFAAlAAADWAAAACpPUy8yP+tB3wAAATAAAABgU1RBVHhwaIwAAAOEAAAAHGNtYXAAeQBbAAABnAAAADxmdmFye8VpkgAAA6AAAAAkaGVhZC/aKF4AAADMAAAANmhoZWEFegHEAAABBAAAACRobXR4ArwAlgAAAZAAAAAMbWF4cAAFUAAAAAEoAAAABm5hbWWtfpYpAAAB2AAAAH5wb3N0AFEAKAAAAlgAAAAsAAEAAAABAACtNjfEXw889QADA+gAAAAA5zXyYQAAAADnNfJhADIAAAImArwAAAADAAIAAAAAAAAAAQAAAyD/OAAAAlgAMgAyAiYAAQAAAAAAAAAAAAAAAAAAAAEAAFAAAAUAAAADAlgAZAAFAAQAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAEAAAAAAAAAAAAAAAA/Pz8/AAAAIABDAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAACAAAAJYADIAMgAyADIAMgAAAAIAAAADAAAAFAADAAEAAAAUAAQAKAAAAAYABAABAAIAIABD//8AAAAgAEH////k/8AAAQAAAAAAAAAAAAYATgABAAAAAAABAAMAAAABAAAAAAACAAcAAwABAAAAAAEAAAYACgADAAEECQABAAYAEAADAAEECQACAA4AFgADAAEECQEAAAwAJFZhclJlZ3VsYXJXZWlnaHQAVgBhAHIAUgBlAGcAdQBsAGEAcgBXAGUAaQBnAGgAdAAAAAIAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAABQAAACQAJQAmAAMCAAUACPdcDCS8EZwYAAAAAAAeAAEAAAAMAAEAAAAWAAEAAQAAQABAAAAAAAAAAQAAAAAABQEBJEdqjY29Fsf3IIwQ+VBP+yCMEAbb9yCMEP1QFfg4+yCMEAb7jvlQBb0Wx/cgjBD5UE/7IIwQBtv3IIwQ/VAV+Dj7IIwQBvuO+VAFvRbH9yCMEPlQT/sgjBAG2/cgjBD9UBX4OPsgjBAG+475UAW9Fsf3IIwQ+VBP+yCMEAbb9yCMEP1QFfg4+yCMEAb7jvlQBQAAAAEBAQWL92cSAAABAAAAAAAUAAAAAAAAAAAAAAAAAAEAAAAMAAEAAAAQAAEAAAAFAAAAAAAAAAEAAQAIAAEAAAAUAAAAAAAAAAJ3Z2h0AQAAAAABAAAAEAACAAEAFAAAAAh3Z2h0AGQAAABkAAADhAAAAAABAA=="),
            ("m-bold", "T1RUTwAJAIAAAwAQQ0ZGIOQhS8IAAAIQAAAApE9TLzJBF0HfAAABAAAAAGBjbWFwAHkAWwAAAbQAAAA8aGVhZC/aKF4AAACcAAAANmhoZWEFegHEAAAA1AAAACRobXR4ArwAlgAAArQAAAAMbWF4cAAFUAAAAAD4AAAABm5hbWXqHSduAAABYAAAAFRwb3N0AAMAAAAAAfAAAAAgAAEAAAABAABXDX//Xw889QADA+gAAAAA5zXyYQAAAADnNfJhADIAAAImArwAAAADAAIAAAAAAAAAAQAAAyD/OAAAAlgAMgAyAiYAAQAAAAAAAAAAAAAAAAAAAAEAAFAAAAUAAAADAlgBkAAFAAQAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAEAAAAAAAAAAAAAAAA/Pz8/AAAAIABDAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAACAAAAAAAAQANgABAAAAAAABAAMAAAABAAAAAAACAAcAAwADAAEECQABAAYACgADAAEECQACAA4AEFZhclJlZ3VsYXIAVgBhAHIAUgBlAGcAdQBsAGEAcgAAAAIAAAADAAAAFAADAAEAAAAUAAQAKAAAAAYABAABAAIAIABD//8AAAAgAEH////k/8AAAQAAAAAAAAADAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAQAEAQABAQEEVmFyAAEBARP4GwK9i/i6+VAFuA+L9zgSvxEAAQEBBFZhcgAAAQAiAgABAAAFAQEaM0xlaPjsvRb3XPlQ+1wG93D9UBX3rAb7jvlQBQ747L0W91z5UPtcBvdw/VAV96wG+475UAUO+Oy9Fvdc+VD7XAb3cP1QFfesBvuO+VAFDvjsvRb3XPlQ+1wG93D9UBX3rAb7jvlQBQ747A4CWAAyADIAMgAyADI="),
            ("m-light", "T1RUTwAJAIAAAwAQQ0ZGIIo6980AAAIQAAAAmE9TLzJBF0HfAAABAAAAAGBjbWFwAHkAWwAAAbQAAAA8aGVhZC/aKF4AAACcAAAANmhoZWEFegHEAAAA1AAAACRobXR4ArwAlgAAAqgAAAAMbWF4cAAFUAAAAAD4AAAABm5hbWXqHSduAAABYAAAAFRwb3N0AAMAAAAAAfAAAAAgAAEAAAABAAAK2igBXw889QADA+gAAAAA5zXyYQAAAADnNfJhADIAAAImArwAAAADAAIAAAAAAAAAAQAAAyD/OAAAAlgAMgAyAiYAAQAAAAAAAAAAAAAAAAAAAAEAAFAAAAUAAAADAlgBkAAFAAQAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAEAAAAAAAAAAAAAAAA/Pz8/AAAAIABDAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAACAAAAAAAAQANgABAAAAAAABAAMAAAABAAAAAAACAAcAAwADAAEECQABAAYACgADAAEECQACAA4AEFZhclJlZ3VsYXIAVgBhAHIAUgBlAGcAdQBsAGEAcgAAAAIAAAADAAAAFAADAAEAAAAUAAQAKAAAAAYABAABAAIAIABD//8AAAAgAEH////k/8AAAQAAAAAAAAADAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAQAEAQABAQEEVmFyAAEBARP4GwK9i/i6+VAFuA+L9ywSvxEAAQEBBFZhcgAAAQAiAgABAAAFAQEXLUNZXPjsvRbH+VBPBtv9UBX4OAb7jvlQBQ747L0Wx/lQTwbb/VAV+DgG+475UAUO+Oy9Fsf5UE8G2/1QFfg4BvuO+VAFDvjsvRbH+VBPBtv9UBX4OAb7jvlQBQ747A4CWAAyADIAMgAyADI="),
        ];
        for (name, face) in fine {
            assert_eq!(
                super::composites_past_reason(&decode(face)),
                None,
                "{name} is a letter"
            );
        }
    }

    #[test]
    fn faces_that_hide_their_calls_in_what_the_outliner_carries_are_refused() {
        let decode = |s: &str| -> Vec<u8> {
            let table: Vec<u8> =
                b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/".to_vec();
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
        };
        let bombs: &[(&str, &str)] = &[
            ("chain-direct", "T1RUTwAJAIAAAwAQQ0ZGIFVZNwUAAAIMAAABQk9TLzJBOEHfAAABAAAAAGBjbWFwAAwAlgAAAbgAAAA0aGVhZC2B28IAAACcAAAANmhoZWEDIf86AAAA1AAAACRobXR4AlgAAAAAA1AAAAAKbWF4cAAEUAAAAAD4AAAABm5hbWVTOk90AAABYAAAAFdwb3N0AAMAAAAAAewAAAAgAAEAAAABAACtJfdAXw889QADA+gAAAAA5zXNcQAAAADnNc1xAAAAAAAAAAAAAAADAAIAAAAAAAAAAQAAAyD/OAAAAAAAAAAAAAAAAQAAAAAAAAAAAAAAAAAAAAEAAFAAAAQAAAADAlgBkAAFAAQAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAEAAAAAAAAAAAAAAAA/Pz8/AAAAQQBDAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAACAAAAAAAAQANgABAAAAAAABAAQAAAABAAAAAAACAAcABAADAAEECQABAAgACwADAAEECQACAA4AE0JvbWJSZWd1bGFyAEIAbwBtAGIAUgBlAGcAdQBsAGEAcgAAAAACAAAAAwAAABQAAwABAAAAFAAEACAAAAAEAAQAAQAAAEP//wAAAEH////AAAEAAAAAAAMAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAABAAQCAAEBAQVCb21iAAEBAQ74GwL3lA+L99YS95gRAAEBAQVCb21iAAkBARozTGV+l7DJzCEdIR0hHSEdIR0hHSEdIR0hHSEdIR0hHQsiHSIdIh0iHSIdIh0iHSIdIh0iHSIdIh0LIx0jHSMdIx0jHSMdIx0jHSMdIx0jHSMdCyQdJB0kHSQdJB0kHSQdJB0kHSQdJB0kHQslHSUdJR0lHSUdJR0lHSUdJR0lHSUdJR0LJh0mHSYdJh0mHSYdJh0mHSYdJh0mHSYdCycdJx0nHScdJx0nHScdJx0nHScdJx0nHQsoHSgdKB0oHSgdKB0oHSgdKB0oHSgdKB0LlQYLAQAiAgAEAQEOGyg37+8V98AG98AH+8AGDu/vFffABvfAB/vABg7v7xX3wAb3wAf7wAYO7+8V98AG98AH+8AGIB0OAAACWAAAAAAAAAAAAAA="),
            ("seac-leftover", "T1RUTwAJAIAAAwAQQ0ZGICFmWZ0AAAIMAAABO09TLzJBOEHfAAABAAAAAGBjbWFwAAwAlgAAAbgAAAA0aGVhZC2B28IAAACcAAAANmhoZWEDIf86AAAA1AAAACRobXR4AlgAAAAAA0gAAAAKbWF4cAAEUAAAAAD4AAAABm5hbWVTOk90AAABYAAAAFdwb3N0AAMAAAAAAewAAAAgAAEAAAABAAAVC7IfXw889QADA+gAAAAA5zXNcQAAAADnNc1xAAAAAAAAAAAAAAADAAIAAAAAAAAAAQAAAyD/OAAAAAAAAAAAAAAAAQAAAAAAAAAAAAAAAAAAAAEAAFAAAAQAAAADAlgBkAAFAAQAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAEAAAAAAAAAAAAAAAA/Pz8/AAAAQQBDAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAACAAAAAAAAQANgABAAAAAAABAAQAAAABAAAAAAACAAcABAADAAEECQABAAgACwADAAEECQACAA4AE0JvbWJSZWd1bGFyAEIAbwBtAGIAUgBlAGcAdQBsAGEAcgAAAAACAAAAAwAAABQAAwABAAAAFAAEACAAAAAEAAQAAQAAAEP//wAAAEH////AAAEAAAAAAAMAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAABAAQCAAEBAQVCb21iAAEBAQ74GwL3lA+L988S95gRAAEBAQVCb21iAAkBARozTGV+l7DJzCEdIR0hHSEdIR0hHSEdIR0hHSEdIR0hHQsiHSIdIh0iHSIdIh0iHSIdIh0iHSIdIh0LIx0jHSMdIx0jHSMdIx0jHSMdIx0jHSMdCyQdJB0kHSQdJB0kHSQdJB0kHSQdJB0kHQslHSUdJR0lHSUdJR0lHSUdJR0lHSUdJR0LJh0mHSYdJh0mHSYdJh0mHSYdJh0mHSYdCycdJx0nHScdJx0nHScdJx0nHScdJx0nHQsoHSgdKB0oHSgdKB0oHSgdKB0oHSgdKB0LlQYLAQAiAgAEAQEOHSsw7+8V98AG98AH+8AGDu/vFffABvfAB/vABiAgDh3v7xX3wAb3wAf7wAYOi4vMzQ4AAlgAAAAAAAAAAAAA"),
            ("seac-subr-endchar", "T1RUTwAJAIAAAwAQQ0ZGIISXvbEAAAIMAAABPk9TLzJBOEHfAAABAAAAAGBjbWFwAAwAlgAAAbgAAAA0aGVhZC2B28IAAACcAAAANmhoZWEDIf86AAAA1AAAACRobXR4AlgAAAAAA0wAAAAKbWF4cAAEUAAAAAD4AAAABm5hbWVTOk90AAABYAAAAFdwb3N0AAMAAAAAAewAAAAgAAEAAAABAABOqOnwXw889QADA+gAAAAA5zXNcQAAAADnNc1xAAAAAAAAAAAAAAADAAIAAAAAAAAAAQAAAyD/OAAAAAAAAAAAAAAAAQAAAAAAAAAAAAAAAAAAAAEAAFAAAAQAAAADAlgBkAAFAAQAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAEAAAAAAAAAAAAAAAA/Pz8/AAAAQQBDAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAACAAAAAAAAQANgABAAAAAAABAAQAAAABAAAAAAACAAcABAADAAEECQABAAgACwADAAEECQACAA4AE0JvbWJSZWd1bGFyAEIAbwBtAGIAUgBlAGcAdQBsAGEAcgAAAAACAAAAAwAAABQAAwABAAAAFAAEACAAAAAEAAQAAQAAAEP//wAAAEH////AAAEAAAAAAAMAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAABAAQCAAEBAQVCb21iAAEBAQ74GwL3og+L99IS96YRAAEBAQVCb21iAAoBAQ4nQFlyi6S91tnv7xX3wAb3wAf7wAYOIh0iHSIdIh0iHSIdIh0iHSIdIh0iHSIdCyMdIx0jHSMdIx0jHSMdIx0jHSMdIx0jHQskHSQdJB0kHSQdJB0kHSQdJB0kHSQdJB0LJR0lHSUdJR0lHSUdJR0lHSUdJR0lHSUdCyYdJh0mHSYdJh0mHSYdJh0mHSYdJh0mHQsnHScdJx0nHScdJx0nHScdJx0nHScdJx0LKB0oHSgdKB0oHSgdKB0oHSgdKB0oHSgdCykdKR0pHSkdKR0pHSkdKR0pHSkdKR0pHQuVBgsBACICAAQBAQ4TICXv7xX3wAb3wAf7wAYOIB0hHQvv7xX3wAb3wAf7wAYOi4vMzQ4AAAJYAAAAAAAAAAAAAA=="),
            ("seac-fraction", "T1RUTwAJAIAAAwAQQ0ZGIFQXVpQAAAIMAAABPk9TLzJBOEHfAAABAAAAAGBjbWFwAAwAlgAAAbgAAAA0aGVhZC2B28IAAACcAAAANmhoZWEDIf86AAAA1AAAACRobXR4AlgAAAAAA0wAAAAKbWF4cAAEUAAAAAD4AAAABm5hbWVTOk90AAABYAAAAFdwb3N0AAMAAAAAAewAAAAgAAEAAAABAACvqbgqXw889QADA+gAAAAA5zXNcQAAAADnNc1xAAAAAAAAAAAAAAADAAIAAAAAAAAAAQAAAyD/OAAAAAAAAAAAAAAAAQAAAAAAAAAAAAAAAAAAAAEAAFAAAAQAAAADAlgBkAAFAAQAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAEAAAAAAAAAAAAAAAA/Pz8/AAAAQQBDAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAACAAAAAAAAQANgABAAAAAAABAAQAAAABAAAAAAACAAcABAADAAEECQABAAgACwADAAEECQACAA4AE0JvbWJSZWd1bGFyAEIAbwBtAGIAUgBlAGcAdQBsAGEAcgAAAAACAAAAAwAAABQAAwABAAAAFAAEACAAAAAEAAQAAQAAAEP//wAAAEH////AAAEAAAAAAAMAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAABAAQCAAEBAQVCb21iAAEBAQ74GwL3lA+L99IS95gRAAEBAQVCb21iAAkBARozTGV+l7DJzCEdIR0hHSEdIR0hHSEdIR0hHSEdIR0hHQsiHSIdIh0iHSIdIh0iHSIdIh0iHSIdIh0LIx0jHSMdIx0jHSMdIx0jHSMdIx0jHSMdCyQdJB0kHSQdJB0kHSQdJB0kHSQdJB0kHQslHSUdJR0lHSUdJR0lHSUdJR0lHSUdJR0LJh0mHSYdJh0mHSYdJh0mHSYdJh0mHSYdCycdJx0nHScdJx0nHScdJx0nHScdJx0nHQsoHSgdKB0oHSgdKB0oHSgdKB0oHSgdKB0LlQYLAQAiAgAEAQEOGyoz7+8V98AG98AH+8AGDu/vFffABvfAB/vABg7v7xX3wAb3wAf7wAYgHQ6Li8z/AEKAAA4AAAJYAAAAAAAAAAAAAA=="),
            ("seac-negfrac", "T1RUTwAJAIAAAwAQQ0ZGIIZw5DwAAAIMAAABPk9TLzJBOEHfAAABAAAAAGBjbWFwAAwAlgAAAbgAAAA0aGVhZC2B28IAAACcAAAANmhoZWEDIf86AAAA1AAAACRobXR4AlgAAAAAA0wAAAAKbWF4cAAEUAAAAAD4AAAABm5hbWVTOk90AAABYAAAAFdwb3N0AAMAAAAAAewAAAAgAAEAAAABAABK9pzaXw889QADA+gAAAAA5zXNcQAAAADnNc1xAAAAAAAAAAAAAAADAAIAAAAAAAAAAQAAAyD/OAAAAAAAAAAAAAAAAQAAAAAAAAAAAAAAAAAAAAEAAFAAAAQAAAADAlgBkAAFAAQAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAEAAAAAAAAAAAAAAAA/Pz8/AAAAQQBDAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAACAAAAAAAAQANgABAAAAAAABAAQAAAABAAAAAAACAAcABAADAAEECQABAAgACwADAAEECQACAA4AE0JvbWJSZWd1bGFyAEIAbwBtAGIAUgBlAGcAdQBsAGEAcgAAAAACAAAAAwAAABQAAwABAAAAFAAEACAAAAAEAAQAAQAAAEP//wAAAEH////AAAEAAAAAAAMAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAABAAQCAAEBAQVCb21iAAEBAQ74GwL3lA+L99IS95gRAAEBAQVCb21iAAkBARozTGV+l7DJzCEdIR0hHSEdIR0hHSEdIR0hHSEdIR0hHQsiHSIdIh0iHSIdIh0iHSIdIh0iHSIdIh0LIx0jHSMdIx0jHSMdIx0jHSMdIx0jHSMdCyQdJB0kHSQdJB0kHSQdJB0kHSQdJB0kHQslHSUdJR0lHSUdJR0lHSUdJR0lHSUdJR0LJh0mHSYdJh0mHSYdJh0mHSYdJh0mHSYdCycdJx0nHScdJx0nHScdJx0nHScdJx0nHQsoHSgdKB0oHSgdKB0oHSgdKB0oHSgdKB0LlQYLAQAiAgAEAQEQHSoz7+8V98AG98AH+8AGIB0O7+8V98AG98AH+8AGDu/vFffABvfAB/vABg6Li8z///+AAA4AAAJYAAAAAAAAAAAAAA=="),
            ("seac-stems", "T1RUTwAJAIAAAwAQQ0ZGIPE1ZgoAAAIMAAABY09TLzJBOEHfAAABAAAAAGBjbWFwAAwAlgAAAbgAAAA0aGVhZC2B28IAAACcAAAANmhoZWEDIf86AAAA1AAAACRobXR4AlgAAAAAA3AAAAAKbWF4cAAEUAAAAAD4AAAABm5hbWVTOk90AAABYAAAAFdwb3N0AAMAAAAAAewAAAAgAAEAAAABAAB1bZj1Xw889QADA+gAAAAA5zXNcQAAAADnNc1xAAAAAAAAAAAAAAADAAIAAAAAAAAAAQAAAyD/OAAAAAAAAAAAAAAAAQAAAAAAAAAAAAAAAAAAAAEAAFAAAAQAAAADAlgBkAAFAAQAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAEAAAAAAAAAAAAAAAA/Pz8/AAAAQQBDAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAACAAAAAAAAQANgABAAAAAAABAAQAAAABAAAAAAACAAcABAADAAEECQABAAgACwADAAEECQACAA4AE0JvbWJSZWd1bGFyAEIAbwBtAGIAUgBlAGcAdQBsAGEAcgAAAAACAAAAAwAAABQAAwABAAAAFAAEACAAAAAEAAQAAQAAAEP//wAAAEH////AAAEAAAAAAAMAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAABAAQCAAEBAQVCb21iAAEBAQ74GwL3lA+L9/cS95gRAAEBAQVCb21iAAkBARozTGV+l7DJzCEdIR0hHSEdIR0hHSEdIR0hHSEdIR0hHQsiHSIdIh0iHSIdIh0iHSIdIh0iHSIdIh0LIx0jHSMdIx0jHSMdIx0jHSMdIx0jHSMdCyQdJB0kHSQdJB0kHSQdJB0kHSQdJB0kHQslHSUdJR0lHSUdJR0lHSUdJR0lHSUdJR0LJh0mHSYdJh0mHSYdJh0mHSYdJh0mHSYdCycdJx0nHScdJx0nHScdJx0nHScdJx0nHQsoHSgdKB0oHSgdKB0oHSgdKB0oHSgdKB0LlQYLAQAiAgAEAQEOQVNY7+8V98AG98AH+8AGDouQlZCfkKmQs5C9kMeQ0ZDbkOWQ75D3ApD3DJD3FpD3IJD3KpAB7+8V98AG98AH+8AGDhMLCyAd7+8V98AG98AH+8AGDouLzM0OAAJYAAAAAAAAAAAAAA=="),
            ("f32-index", "T1RUTwAJAIAAAwAQQ0ZGIEvKwfIAAAIMAAAJuk9TLzJBOEHfAAABAAAAAGBjbWFwAAwAlgAAAbgAAAA0aGVhZC2B3BQAAACcAAAANmhoZWEDIf86AAAA1AAAACRobXR4AlgAAAAAC8gAAAAKbWF4cAAEUAAAAAD4AAAABm5hbWVTOk90AAABYAAAAFdwb3N0AAMAAAAAAewAAAAgAAEAAAABAADAQs/SXw889QADA+gAAAAA5zXNmgAAAADnNc2aAAAAAAAAAAAAAAADAAIAAAAAAAAAAQAAAyD/OAAAAAAAAAAAAAAAAQAAAAAAAAAAAAAAAAAAAAEAAFAAAAQAAAADAlgBkAAFAAQAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAEAAAAAAAAAAAAAAAA/Pz8/AAAAQQBDAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAACAAAAAAAAQANgABAAAAAAABAAQAAAABAAAAAAACAAcABAADAAEECQABAAgACwADAAEECQACAA4AE0JvbWJSZWd1bGFyAEIAbwBtAGIAUgBlAGcAdQBsAGEAcgAAAAACAAAAAwAAABQAAwABAAAAFAAEACAAAAAEAAQAAQAAAEP//wAAAEH////AAAEAAAAAAAMAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAABAAQCAAEBAQVCb21iAAEBARH4GwIcCXQPixwJuhIcCXgRAAEBAQVCb21iAaQCAAEABAAHAAoADQAQABMAFgAZABwAHwAiACUAKAArAC4AMQA0ADcAOgA9AEAAQwBGAEkATABPAFIAVQBYAFsAXgBhAGQAZwBqAG0AcABzAHYAeQB8AH8AggCFAIgAiwCOAJEAlACXAJoAnQCgAKMApgCpAKwArwCyALUAuAC7AL4AwQDEAMcAygDNANAA0wDWANkA3ADfAOIA5QDoAOsA7gDxAPQA9wD6AP0BAAEDAQYBCQEMAQ8BEgEVARgBGwEeASEBJAEnASoBLQEwATMBNgE5ATwBPwFCAUUBSAFLAU4BUQFUAVcBWgFdAWABYwFmAWkBbAFvAXIBdQF4AXsBfgGBAYQBhwGKAY0BkAGTAZYBmQGcAZ8BogGlAagBqwGuAbEBtAG3AboBvQHAAcMBxgHJAcwBzwHSAdUB2AHbAd4B4QHkAecB6gHtAfAB8wH2AfkB/AH/AgICBQIIAgsCDgIRAhQCFwIaAh0CIAIjAiYCKQIsAi8CMgI1AjgCOwI+AkECRAJHAkoCTQJQAlMCVgJZAlwCXwJiAmUCaAJrAm4CcQJ0AncCegJ9AoACgwKGAokCjAKPApIClQKYApsCngKhAqQCpwKqAq0CsAKzArYCuQK8Ar8CwgLFAsgCywLOAtEC1ALXAtoC3QLgAuMC5gLpAuwC7wLyAvUC+AL7Av4DAQMEAwcDCgMNAxADEwMWAxkDHAMfAyIDJQMoAysDLgMxAzQDNwM6Az0DQANDA0YDSQNMA08DUgNVA1gDWwNeA2EDZANnA2oDbQNwA3MDdgN5A3wDfwOCA4UDiAOLA44DkQOUA5cDmgOdA6ADowOmA6kDrAOvA7IDtQO4A7sDvgPBA8QDxwPKA80D0APTA9YD2QPcA98D4gPlA+gD6wPuA/ED9AP3A/oD/QQABAMEBgQJBAwEDwQSBBUEGAQbBB4EIQQkBCcEKgQtBDAEMwQ2BDkEPAQ/BEIERQRIBEsETgRRBFQEVwRaBF0EYARjBGYEaQRsBG8EcgR1BHgEewR+BIEEhASHBIoEjQSQBJMElgSZBJwEnwSiBKUEqASrBK4EsQS0BNkE/gUjBUgFbQWSBbcF3AXfBeIF5QXoBesF7gXxBfQF9wX6Bf2VBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBguVBgv3ux33ux33ux33ux33ux33ux33ux33ux33ux33ux33ux33ux0L97wd97wd97wd97wd97wd97wd97wd97wd97wd97wd97wd97wdC/e9Hfe9Hfe9Hfe9Hfe9Hfe9Hfe9Hfe9Hfe9Hfe9Hfe9Hfe9HQv3vh33vh33vh33vh33vh33vh33vh33vh33vh33vh33vh33vh0L978d978d978d978d978d978d978d978d978d978d978d978dC/fAHffAHffAHffAHffAHffAHffAHffAHffAHffAHffAHffAHQv3wR33wR33wR33wR33wR33wR33wR33wR33wR33wR33wR33wR0L98Id98Id98Id98Id98Id98Id98Id98Id98Id98Id98Id98IdC5UGC5UGC5UGC5UGC5UGC5UGC5UGC5UGC5UGC5UGC5UGCwEAIgIABAEBDhsoO+/vFffABvfAB/vABg7v7xX3wAb3wAf7wAYO7+8V98AG98AH+8AGDu/vFffABvfAB/vABv8BJf//HQ4AAAJYAAAAAAAAAAAAAA=="),
            ("cff2-direct", "T1RUTwAKAIAAAwAgQ0ZGMsFzJBoAAAI4AAABR09TLzJBOEHfAAABEAAAAGBjbWFwAAwAlgAAAXwAAAA0ZnZhcnzxaZIAAAOAAAAAJGhlYWQtgdxUAAAArAAAADZoaGVhAyH/OgAAAOQAAAAkaG10eAJYAAAAAAFwAAAACm1heHAABFAAAAABCAAAAAZuYW1lNwkYrwAAAbAAAABacG9zdABQACUAAAIMAAAAKgABAAAAAQAArGBSBF8PPPUAAwPoAAAAAOc1zboAAAAA5zXNugAAAAAAAAAAAAAAAwACAAAAAAAAAAEAAAMg/zgAAAAAAAAAAAAAAAEAAAAAAAAAAAAAAAAAAAABAABQAAAEAAAAAwJYAZAABQAEAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAABAAAAAAAAAAAAAAAAPz8/PwAAAEEAQwAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAgAAACWAAAAAAAAAAAAAAAAAACAAAAAwAAABQAAwABAAAAFAAEACAAAAAEAAQAAQAAAEP//wAAAEH////AAAEAAAAAAAAABAA2AAEAAAAAAAEABQAAAAEAAAAAAAIABwAFAAMAAQQJAAEACgAMAAMAAQQJAAIADgAWQm9tYlZSZWd1bGFyAEIAbwBtAGIAVgBSAGUAZwB1AGwAYQByAAAAAgAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAEAAAAJAAlACYAAAIABQAK99AMJPeUEfd0GAAAAAkBARkxSWF5kanBwyEdIR0hHSEdIR0hHSEdIR0hHSEdIR0hHSIdIh0iHSIdIh0iHSIdIh0iHSIdIh0iHSMdIx0jHSMdIx0jHSMdIx0jHSMdIx0jHSQdJB0kHSQdJB0kHSQdJB0kHSQdJB0kHSUdJR0lHSUdJR0lHSUdJR0lHSUdJR0lHSYdJh0mHSYdJh0mHSYdJh0mHSYdJh0mHScdJx0nHScdJx0nHScdJx0nHScdJx0nHSgdKB0oHSgdKB0oHSgdKB0oHSgdKB0oHZUGAB4AAQAAAAwAAQAAABYAAQABAABAAEAAAAAAAAABAAAAAAAEAQENGSUz7+8V98AG98AH+8AG7+8V98AG98AH+8AG7+8V98AG98AH+8AG7+8V98AG98AH+8AGIB0AAAABAQEFi/fbEgAAAQAAABAAAgABABQAAAAId2dodABkAAABkAAAA4QAAAAAAQA="),
            ("cff2-stack49", "T1RUTwAKAIAAAwAgQ0ZGMpcKOhAAAAI4AAABeU9TLzJBOEHfAAABEAAAAGBjbWFwAAwAlgAAAXwAAAA0ZnZhcnzxaZIAAAO0AAAAJGhlYWQtgdxUAAAArAAAADZoaGVhAyH/OgAAAOQAAAAkaG10eAJYAAAAAAFwAAAACm1heHAABFAAAAABCAAAAAZuYW1lNwkYrwAAAbAAAABacG9zdABQACUAAAIMAAAAKgABAAAAAQAAATIlsl8PPPUAAwPoAAAAAOc1zboAAAAA5zXNugAAAAAAAAAAAAAAAwACAAAAAAAAAAEAAAMg/zgAAAAAAAAAAAAAAAEAAAAAAAAAAAAAAAAAAAABAABQAAAEAAAAAwJYAZAABQAEAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAABAAAAAAAAAAAAAAAAPz8/PwAAAEEAQwAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAgAAACWAAAAAAAAAAAAAAAAAACAAAAAwAAABQAAwABAAAAFAAEACAAAAAEAAQAAQAAAEP//wAAAEH////AAAEAAAAAAAAABAA2AAEAAAAAAAEABQAAAAEAAAAAAAIABwAFAAMAAQQJAAEACgAMAAMAAQQJAAIADgAWQm9tYlZSZWd1bGFyAEIAbwBtAGIAVgBSAGUAZwB1AGwAYQByAAAAAgAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAEAAAAJAAlACYAAAIABQAK+AIMJPeUEfd0GAAAAAkBARkxSWF5kanBwyEdIR0hHSEdIR0hHSEdIR0hHSEdIR0hHSIdIh0iHSIdIh0iHSIdIh0iHSIdIh0iHSMdIx0jHSMdIx0jHSMdIx0jHSMdIx0jHSQdJB0kHSQdJB0kHSQdJB0kHSQdJB0kHSUdJR0lHSUdJR0lHSUdJR0lHSUdJR0lHSYdJh0mHSYdJh0mHSYdJh0mHSYdJh0mHScdJx0nHScdJx0nHScdJx0nHScdJx0nHSgdKB0oHSgdKB0oHSgdKB0oHSgdKB0oHZUGAB4AAQAAAAwAAQAAABYAAQABAABAAEAAAAAAAAABAAAAAAAEAQENGSVl7+8V98AG98AH+8AG7+8V98AG98AH+8AG7+8V98AG98AH+8AG7+8V98AG98AH+8AGjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjAEgHQAAAAEBAQWL+A0SAAAAAAEAAAAQAAIAAQAUAAAACHdnaHQAZAAAAZAAAAOEAAAAAAEA"),
            ("cff2-blend", "T1RUTwAKAIAAAwAgQ0ZGMjPBufQAAAI4AAABSk9TLzJBOEHfAAABEAAAAGBjbWFwAAwAlgAAAXwAAAA0ZnZhcnzxaZIAAAOEAAAAJGhlYWQtgdxcAAAArAAAADZoaGVhAyH/OgAAAOQAAAAkaG10eAJYAAAAAAFwAAAACm1heHAABFAAAAABCAAAAAZuYW1lNwkYrwAAAbAAAABacG9zdABQACUAAAIMAAAAKgABAAAAAQAAx8MmOV8PPPUAAwPoAAAAAOc1zb4AAAAA5zXNvgAAAAAAAAAAAAAAAwACAAAAAAAAAAEAAAMg/zgAAAAAAAAAAAAAAAEAAAAAAAAAAAAAAAAAAAABAABQAAAEAAAAAwJYAZAABQAEAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAABAAAAAAAAAAAAAAAAPz8/PwAAAEEAQwAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAgAAACWAAAAAAAAAAAAAAAAAACAAAAAwAAABQAAwABAAAAFAAEACAAAAAEAAQAAQAAAEP//wAAAEH////AAAEAAAAAAAAABAA2AAEAAAAAAAEABQAAAAEAAAAAAAIABwAFAAMAAQQJAAEACgAMAAMAAQQJAAIADgAWQm9tYlZSZWd1bGFyAEIAbwBtAGIAVgBSAGUAZwB1AGwAYQByAAAAAgAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAEAAAAJAAlACYAAAIABQAK99MMJPeUEfd0GAAAAAkBARkxSWF5kanBwyEdIR0hHSEdIR0hHSEdIR0hHSEdIR0hHSIdIh0iHSIdIh0iHSIdIh0iHSIdIh0iHSMdIx0jHSMdIx0jHSMdIx0jHSMdIx0jHSQdJB0kHSQdJB0kHSQdJB0kHSQdJB0kHSUdJR0lHSUdJR0lHSUdJR0lHSUdJR0lHSYdJh0mHSYdJh0mHSYdJh0mHSYdJh0mHScdJx0nHScdJx0nHScdJx0nHScdJx0nHSgdKB0oHSgdKB0oHSgdKB0oHSgdKB0oHZUGAB4AAQAAAAwAAQAAABYAAQABAABAAEAAAAAAAAABAAAAAAAEAQENGSU27+8V98AG98AH+8AG7+8V98AG98AH+8AG7+8V98AG98AH+8AG7+8V98AG98AH+8AGIIuMEB0AAAABAQEFi/feEgAAAAEAAAAQAAIAAQAUAAAACHdnaHQAZAAAAZAAAAOEAAAAAAEA"),
        ];
        for (name, face) in bombs {
            assert!(
                super::composites_past_reason(&decode(face)).is_some(),
                "{name} is refused"
            );
        }
        let fine: &[(&str, &str)] = &[
            ("plain", "T1RUTwAJAIAAAwAQQ0ZGICjnH+EAAAIMAAAAZ09TLzJBOEHfAAABAAAAAGBjbWFwAAwAlgAAAbgAAAA0aGVhZC2B28IAAACcAAAANmhoZWEDIf86AAAA1AAAACRobXR4AlgAAAAAAnQAAAAKbWF4cAAEUAAAAAD4AAAABm5hbWVTOk90AAABYAAAAFdwb3N0AAMAAAAAAewAAAAgAAEAAAABAAAGCic/Xw889QADA+gAAAAA5zXNcQAAAADnNc1xAAAAAAAAAAAAAAADAAIAAAAAAAAAAQAAAyD/OAAAAAAAAAAAAAAAAQAAAAAAAAAAAAAAAAAAAAEAAFAAAAQAAAADAlgBkAAFAAQAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAEAAAAAAAAAAAAAAAA/Pz8/AAAAQQBDAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAACAAAAAAAAQANgABAAAAAAABAAQAAAABAAAAAAACAAcABAADAAEECQABAAgACwADAAEECQACAA4AE0JvbWJSZWd1bGFyAEIAbwBtAGIAUgBlAGcAdQBsAGEAcgAAAAACAAAAAwAAABQAAwABAAAAFAAEACAAAAAEAAQAAQAAAEP//wAAAEH////AAAEAAAAAAAMAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAABAAQBAAEBAQVCb21iAAEBAQv4GwKyD4vyErYRAAEBAQVCb21iAAABACICAAQBAQ4bKDXv7xX3wAb3wAf7wAYO7+8V98AG98AH+8AGDu/vFffABvfAB/vABg7v7xX3wAb3wAf7wAYOAAJYAAAAAAAAAAAAAA=="),
            ("cff2-plain", "T1RUTwAKAIAAAwAgQ0ZGMnn30TEAAAI4AAAAdU9TLzJBOEHfAAABEAAAAGBjbWFwAAwAlgAAAXwAAAA0ZnZhcnzxaZIAAAKwAAAAJGhlYWQtgdxSAAAArAAAADZoaGVhAyH/OgAAAOQAAAAkaG10eAJYAAAAAAFwAAAACm1heHAABFAAAAABCAAAAAZuYW1lNwkYrwAAAbAAAABacG9zdABQACUAAAIMAAAAKgABAAAAAQAAO1b5fF8PPPUAAwPoAAAAAOc1zbkAAAAA5zXNuQAAAAAAAAAAAAAAAwACAAAAAAAAAAEAAAMg/zgAAAAAAAAAAAAAAAEAAAAAAAAAAAAAAAAAAAABAABQAAAEAAAAAwJYAZAABQAEAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAABAAAAAAAAAAAAAAAAPz8/PwAAAEEAQwAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAgAAACWAAAAAAAAAAAAAAAAAACAAAAAwAAABQAAwABAAAAFAAEACAAAAAEAAQAAQAAAEP//wAAAEH////AAAEAAAAAAAAABAA2AAEAAAAAAAEABQAAAAEAAAAAAAIABwAFAAMAAQQJAAEACgAMAAMAAQQJAAIADgAWQm9tYlZSZWd1bGFyAEIAbwBtAGIAVgBSAGUAZwB1AGwAYQByAAAAAgAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAEAAAAJAAlACYAAAIABQAH9QwkuxGbGAAAAAAAHgABAAAADAABAAAAFgABAAEAAEAAQAAAAAAAAAEAAAAAAAQBAQ0ZJTHv7xX3wAb3wAf7wAbv7xX3wAb3wAf7wAbv7xX3wAb3wAf7wAbv7xX3wAb3wAf7wAYAAAABAQEFi/cJEgAAAAABAAAAEAACAAEAFAAAAAh3Z2h0AGQAAAGQAAADhAAAAAABAA=="),
        ];
        for (name, face) in fine {
            assert_eq!(
                super::composites_past_reason(&decode(face)),
                None,
                "{name} is a letter"
            );
        }
    }

    #[test]
    fn a_cff_face_whose_subroutines_fan_out_is_refused() {
        let decode = |s: &str| -> Vec<u8> {
            let table: Vec<u8> =
                b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/".to_vec();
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
        };
        let bomb = decode("T1RUTwAJAIAAAwAQQ0ZGIOG1WpIAAAIUAAABgU9TLzJBOEF6AAABAAAAAGBjbWFwAAwAlQAAAcAAAAA0aGVhZC2AhmoAAACcAAAANmhoZWEDIf86AAAA1AAAACRobXR4AfQAAAAAA5gAAAAIbWF4cAADUAAAAAD4AAAABm5hbWVBJYSgAAABYAAAAGBwb3N0AAMAAAAAAfQAAAAgAAEAAAABAAC5Y/CkXw889QADA+gAAAAA5zUixQAAAADnNSLFAAAAAAAAAAAAAAADAAIAAAAAAAAAAQAAAyD/OAAAAAAAAAAAAAAAAQAAAAAAAAAAAAAAAAAAAAEAAFAAAAMAAAADAfQBkAAFAAQAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAEAAAAAAAAAAAAAAAA/Pz8/AAAAQQBCAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAACAAAAAAAAQANgABAAAAAAABAAcAAAABAAAAAAACAAcABwADAAEECQABAA4ADgADAAEECQACAA4AHENmZkJvbWJSZWd1bGFyAEMAZgBmAEIAbwBtAGIAUgBlAGcAdQBsAGEAcgAAAAIAAAADAAAAFAADAAEAAAAUAAQAIAAAAAQABAABAAAAQv//AAAAQf///8AAAQAAAAAAAwAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAEABAIAAQEBBUJvbWIAAQEBDvgbAvfxD4v4FRL39REAAQEBBUJvbWIACAIAAQAqAFMAfAClAM4A9wEgASEhHSEdIR0hHSEdIR0hHSEdIR0hHSEdIR0hHSEdIR0hHSEdIR0hHSEdCyIdIh0iHSIdIh0iHSIdIh0iHSIdIh0iHSIdIh0iHSIdIh0iHSIdIh0LIx0jHSMdIx0jHSMdIx0jHSMdIx0jHSMdIx0jHSMdIx0jHSMdIx0jHQskHSQdJB0kHSQdJB0kHSQdJB0kHSQdJB0kHSQdJB0kHSQdJB0kHSQdCyUdJR0lHSUdJR0lHSUdJR0lHSUdJR0lHSUdJR0lHSUdJR0lHSUdJR0LJh0mHSYdJh0mHSYdJh0mHSYdJh0mHSYdJh0mHSYdJh0mHSYdJh0mHQsnHScdJx0nHScdJx0nHScdJx0nHScdJx0nHScdJx0nHScdJx0nHScdCwsBACIBAAMBAQQMGviIDviI7+8VIB0O+Ijv7xX3XIsFi/dcBQ4AAAAB9AAAAAAAAA==");
        let started = std::time::Instant::now();
        let why = super::composites_past_reason(&bomb).expect("refused");
        assert!(why.contains("subroutines"), "{why}");
        assert!(started.elapsed().as_millis() < 500, "and at once");
        assert!(super::composites_past_reason(&decode("T1RUTwAJAIAAAwAQQ0ZGIDeCoAkAAAIUAAAAdE9TLzJBOEF6AAABAAAAAGBjbWFwAAwAlQAAAcAAAAA0aGVhZC2Af5gAAACcAAAANmhoZWEDIf86AAAA1AAAACRobXR4AfQAAAAAAogAAAAIbWF4cAADUAAAAAD4AAAABm5hbWVBJYSgAAABYAAAAGBwb3N0AAMAAAAAAfQAAAAgAAEAAAABAAANyXV3Xw889QADA+gAAAAA5zUfXAAAAADnNR9cAAAAAAAAAAAAAAADAAIAAAAAAAAAAQAAAyD/OAAAAAAAAAAAAAAAAQAAAAAAAAAAAAAAAAAAAAEAAFAAAAMAAAADAfQBkAAFAAQAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAEAAAAAAAAAAAAAAAA/Pz8/AAAAQQBCAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAACAAAAAAAAQANgABAAAAAAABAAcAAAABAAAAAAACAAcABwADAAEECQABAA4ADgADAAEECQACAA4AHENmZkJvbWJSZWd1bGFyAEMAZgBmAEIAbwBtAGIAUgBlAGcAdQBsAGEAcgAAAAIAAAADAAAAFAADAAEAAAAUAAQAIAAAAAQABAABAAAAQv//AAAAQf///8AAAQAAAAAAAwAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAEABAEAAQEBBUJvbWIAAQEBDPgbAtsPi/cIEt8RAAEBAQVCb21iAAQBAQoTHCMhHSEdIR0hHQsiHSIdIh0iHQsjHSMdIx0jHQuMiwWLjAULAQAiAQADAQEEDBr4iA74iO/vFSAdDviI7+8V91yLBYv3XAUOAfQAAAAAAAA=")).is_none(), "a modest chain is a letter");
        // A subroutine that leaves the next one's number on the stack and
        // returns, the chain then called by numbers no call pushed itself;
        // and a face with an FDArray of empty Privates but no ROS, which
        // the outliner reads as a plain face, its subroutines in its own
        // Private. Each held the page a minute.
        for (name, face) in [("pushed", decode("T1RUTwAJAIAAAwAQQ0ZGIDCHA98AAAIMAAACJE9TLzJBOEF5AAABAAAAAGBjbWFwAAwAlAAAAbgAAAA0aGVhZC2BeVQAAACcAAAANmhoZWEDIf86AAAA1AAAACRobXR4AlgAAAAABDAAAAAGbWF4cAACUAAAAAD4AAAABm5hbWVTOk90AAABYAAAAFdwb3N0AAMAAAAAAewAAAAgAAEAAAABAAD2zyF6Xw889QADA+gAAAAA5zWcOgAAAADnNZw6AAAAAAAAAAAAAAADAAIAAAAAAAAAAQAAAyD/OAAAAAAAAAAAAAAAAQAAAAAAAAAAAAAAAAAAAAEAAFAAAAIAAAADAfQBkAAFAAQAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAEAAAAAAAAAAAAAAAA/Pz8/AAAAQQBBAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAACAAAAAAAAQANgABAAAAAAABAAQAAAABAAAAAAACAAcABAADAAEECQABAAgACwADAAEECQACAA4AE0JvbWJSZWd1bGFyAEIAbwBtAGIAUgBlAGcAdQBsAGEAcgAAAAACAAAAAwAAABQAAwABAAAAFAAEACAAAAAEAAQAAQAAAEH//wAAAEH////AAAEAAAAAAAMAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAABAAQCAAEBAQVCb21iAAEBAQv4GwKyD43QErURAAEBAQVCb21iAAAAACIAAgEBBBb4iA74iO/vFffAi4v3wPvAiwUuCg6NEwAPAgABAAIABABBAEMAgACCAL8AwQD+AQABPQE/AXwBfgG7CyALIQoKIQoKIQoKIQoKIQoKIQoKIQoKIQoKIQoKIQoKIQoKIQoKIQoKIQoKIQoKIQoKIQoKIQoKIQoKIQoKCyILIwoKIwoKIwoKIwoKIwoKIwoKIwoKIwoKIwoKIwoKIwoKIwoKIwoKIwoKIwoKIwoKIwoKIwoKIwoKIwoKCyQLJQoKJQoKJQoKJQoKJQoKJQoKJQoKJQoKJQoKJQoKJQoKJQoKJQoKJQoKJQoKJQoKJQoKJQoKJQoKJQoKCyYLJwoKJwoKJwoKJwoKJwoKJwoKJwoKJwoKJwoKJwoKJwoKJwoKJwoKJwoKJwoKJwoKJwoKJwoKJwoKJwoKCygLKQoKKQoKKQoKKQoKKQoKKQoKKQoKKQoKKQoKKQoKKQoKKQoKKQoKKQoKKQoKKQoKKQoKKQoKKQoKKQoKCyoLKwoKKwoKKwoKKwoKKwoKKwoKKwoKKwoKKwoKKwoKKwoKKwoKKwoKKwoKKwoKKwoKKwoKKwoKKwoKKwoKCywLLQoKLQoKLQoKLQoKLQoKLQoKLQoKLQoKLQoKLQoKLQoKLQoKLQoKLQoKLQoKLQoKLQoKLQoKLQoKLQoKCwH0AAAAZAAA")), ("plain with an FDArray", decode("T1RUTwAJAIAAAwAQQ0ZGIMfu5/cAAAIMAAABsk9TLzJBOEF5AAABAAAAAGBjbWFwAAwAlAAAAbgAAAA0aGVhZC2Be1EAAACcAAAANmhoZWEDIf86AAAA1AAAACRobXR4AlgAAAAAA8AAAAAGbWF4cAACUAAAAAD4AAAABm5hbWVTOk90AAABYAAAAFdwb3N0AAMAAAAAAewAAAAgAAEAAAABAADH/1YyXw889QADA+gAAAAA5zWbvAAAAADnNZ61AAAAAAAAAAAAAAADAAIAAAAAAAAAAQAAAyD/OAAAAAAAAAAAAAAAAQAAAAAAAAAAAAAAAAAAAAEAAFAAAAIAAAADAfQBkAAFAAQAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAEAAAAAAAAAAAAAAAA/Pz8/AAAAQQBBAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAACAAAAAAAAQANgABAAAAAAABAAQAAAABAAAAAAACAAcABAADAAEECQABAAgACwADAAEECQACAA4AE0JvbWJSZWd1bGFyAEIAbwBtAGIAUgBlAGcAdQBsAGEAcgAAAAACAAAAAwAAABQAAwABAAAAFAAEACAAAAAEAAQAAQAAAEH//wAAAEH////AAAEAAAAAAAMAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAABAAQCAAEBAQVCb21iAAEBAQ74GwK1D43bEtMMJLgRAAEBAQVCb21iAAAAACIAAgEBBBb4iA74iO/vFffAi4v3wPvAiwUoCg4AAQEBBIvbEo0TAAkCAAEAAgArAFQAfQCmAM8A+AEhAUoLIAogCiAKIAogCiAKIAogCiAKIAogCiAKIAogCiAKIAogCiAKIAogCgshCiEKIQohCiEKIQohCiEKIQohCiEKIQohCiEKIQohCiEKIQohCiEKCyIKIgoiCiIKIgoiCiIKIgoiCiIKIgoiCiIKIgoiCiIKIgoiCiIKIgoLIwojCiMKIwojCiMKIwojCiMKIwojCiMKIwojCiMKIwojCiMKIwojCgskCiQKJAokCiQKJAokCiQKJAokCiQKJAokCiQKJAokCiQKJAokCiQKCyUKJQolCiUKJQolCiUKJQolCiUKJQolCiUKJQolCiUKJQolCiUKJQoLJgomCiYKJgomCiYKJgomCiYKJgomCiYKJgomCiYKJgomCiYKJgomCgsnCicKJwonCicKJwonCicKJwonCicKJwonCicKJwonCicKJwonCicKCwAAAfQAAABkAAA="))] {
            let why = super::composites_past_reason(&face);
            assert!(why.is_some_and(|w| w.contains("subroutines")), "{name}");
        }
    }

    /// A face past what a saved file brings back is not added.
    #[test]
    fn a_face_past_the_most_is_not_added() {
        let said = super::register_font("Huge", vec![0; super::FACE_MOST + 1]).unwrap_err();
        assert!(said.contains("past the"), "{said}");
    }

    /// A face's characters are read from its map by ranges where the map
    /// is made of ranges, not code by code: a range said to run to the
    /// end of the codes kept a PDF export of a 2 KB face going for
    /// minutes. Read so, the map says what it always said.
    #[test]
    fn a_character_map_of_ranges_is_read_as_far_as_there_are_glyphs() {
        let pairs = |bytes: &'static [u8]| {
            let fonts = parse(bytes).unwrap();
            let rank = |c: char| (is_presentation_form(c), c);
            let mut out = std::collections::HashMap::new();
            each_char_glyph(&fonts, |g, c| {
                out.entry(g)
                    .and_modify(|was: &mut char| {
                        if rank(c) < rank(*was) {
                            *was = c;
                        }
                    })
                    .or_insert(c);
            });
            (out, fonts)
        };
        let (ours, fonts) = pairs(FONT_BYTES);
        let mut theirs = std::collections::HashMap::new();
        let rank = |c: char| (is_presentation_form(c), c);
        for (g, c) in fonts.font.codepoint_ids() {
            theirs
                .entry(g.0)
                .and_modify(|was: &mut char| {
                    if rank(c) < rank(*was) {
                        *was = c;
                    }
                })
                .or_insert(c);
        }
        let mut differ: Vec<_> = theirs
            .iter()
            .filter(|(g, c)| ours.get(g) != Some(c))
            .map(|(g, c)| (*g, *c, ours.get(g).copied()))
            .collect();
        differ.sort();
        assert!(
            differ.is_empty() && ours.len() == theirs.len(),
            "the bundled face's map, read either way: {} against {}, {:?}",
            ours.len(),
            theirs.len(),
            &differ[..differ.len().min(12)]
        );
        // Every range of the face's long map stretched to the last code.
        let mut b = FONT_BYTES.to_vec();
        let be16 = |b: &[u8], at: usize| u16::from_be_bytes([b[at], b[at + 1]]) as usize;
        let be32 = |b: &[u8], at: usize| {
            u32::from_be_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]]) as usize
        };
        let cmap = (0..be16(&b, 4))
            .map(|i| 12 + i * 16)
            .find(|at| &b[*at..*at + 4] == b"cmap")
            .map(|at| be32(&b, at + 8))
            .unwrap();
        let mut stretched = 0;
        for r in 0..be16(&b, cmap + 2) {
            let sub = cmap + be32(&b, cmap + 4 + r * 8 + 4);
            if be16(&b, sub) == 12 {
                for i in 0..be32(&b, sub + 12) {
                    let end = sub + 16 + i * 12 + 4;
                    b[end..end + 4].copy_from_slice(&0xFFFF_FF00u32.to_be_bytes());
                    stretched += 1;
                }
            }
        }
        assert!(stretched > 100, "{stretched} ranges");
        let started = std::time::Instant::now();
        let (stretched_map, _) = pairs(Box::leak(b.into_boxed_slice()));
        assert!(
            started.elapsed().as_secs_f32() < 5.0,
            "read in {:?}",
            started.elapsed()
        );
        let a = fonts.font.glyph_id('A').0;
        assert_eq!(stretched_map.get(&a), Some(&'A'));
    }

    /// A face whose lines have no height is refused: every letter is
    /// sized by that height, and taken, it sized them at infinity.
    #[test]
    fn a_face_with_lines_of_no_height_is_refused() {
        let mut b = FONT_BYTES.to_vec();
        let be16 = |b: &[u8], at: usize| u16::from_be_bytes([b[at], b[at + 1]]) as usize;
        let be32 = |b: &[u8], at: usize| {
            u32::from_be_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]]) as usize
        };
        let table = |b: &[u8], tag: &[u8]| {
            (0..be16(b, 4))
                .map(|i| 12 + i * 16)
                .find(|at| &b[*at..*at + 4] == tag)
                .map(|at| be32(b, at + 8))
                .unwrap()
        };
        // The line's ascent and descent, as the horizontal header and as
        // OS/2's typographic and Windows figures say them.
        let (hhea, os2) = (table(&b, b"hhea"), table(&b, b"OS/2"));
        for at in [hhea + 4, hhea + 6, os2 + 68, os2 + 70, os2 + 74, os2 + 76] {
            b[at..at + 2].copy_from_slice(&[0, 0]);
        }
        assert!(
            FontRef::try_from_slice(&b).unwrap().height_unscaled() == 0.0,
            "the face says no height"
        );
        let said = super::register_font("Flat", b.clone()).unwrap_err();
        assert!(said.contains("no height"), "{said}");
        // Nor lines that go downward, the ascent below the descent (drawn
        // as nothing, and a negative size in an SVG), nor lines a sliver
        // of the letters' square (a word set two hundred thousand wide).
        // As the fields hold them: the ascender, then the descender (below
        // the baseline when negative).
        for (ascent, descent) in [(-200i16, 600i16), (1, 0)] {
            for at in [hhea + 4, os2 + 68, os2 + 74] {
                b[at..at + 2].copy_from_slice(&ascent.to_be_bytes());
            }
            for at in [hhea + 6, os2 + 70] {
                b[at..at + 2].copy_from_slice(&descent.to_be_bytes());
            }
            b[os2 + 76..os2 + 78].copy_from_slice(&(-descent).to_be_bytes());
            let height = FontRef::try_from_slice(&b).unwrap().height_unscaled();
            assert!(height < 2.0, "{ascent}/{descent}: {height}");
            let said = super::register_font("Odd lines", b.clone()).unwrap_err();
            assert!(said.contains("height of"), "{ascent}/{descent}: {said}");
        }
    }

    /// The bundled face with glyphs `from..=to` each rewritten as a
    /// composite of the next glyph twice: two to the power of the chain's
    /// length in outlines, in a few bytes a glyph.
    fn chained(from: usize, to: usize) -> Vec<u8> {
        let mut b = FONT_BYTES.to_vec();
        let be16 = |b: &[u8], at: usize| u16::from_be_bytes([b[at], b[at + 1]]) as usize;
        let be32 = |b: &[u8], at: usize| {
            u32::from_be_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]]) as usize
        };
        let table = |b: &[u8], tag: &[u8]| {
            (0..be16(b, 4))
                .map(|i| 12 + i * 16)
                .find(|at| &b[*at..*at + 4] == tag)
                .map(|at| be32(b, at + 8))
                .unwrap()
        };
        let (glyf, loca, head) = (table(&b, b"glyf"), table(&b, b"loca"), table(&b, b"head"));
        let long = be16(&b, head + 50) != 0;
        let start = |b: &[u8], g: usize| {
            if long {
                be32(b, loca + g * 4)
            } else {
                be16(b, loca + g * 2) * 2
            }
        };
        for g in from..=to {
            let (a, end) = (glyf + start(&b, g), glyf + start(&b, g + 1));
            assert!(end - a >= 26, "glyph {g} has room for two parts");
            let next = (g + 1) as u16;
            let mut rec = vec![0xFF, 0xFF, 0, 0, 0, 0, 0, 0, 0, 0];
            // MORE_COMPONENTS | ARGS_ARE_XY_VALUES | words, then the last.
            for flags in [0x0023u16, 0x0003u16] {
                rec.extend_from_slice(&flags.to_be_bytes());
                rec.extend_from_slice(&next.to_be_bytes());
                rec.extend_from_slice(&[0, 0, 0, 0]);
            }
            b[a..a + rec.len()].copy_from_slice(&rec);
        }
        b
    }

    #[test]
    fn a_face_whose_glyphs_double_down_a_chain_is_refused() {
        assert_eq!(composites_past_reason(FONT_BYTES), None, "the bundled face");
        // Twenty-four links: sixteen million outlines for one letter.
        let why = composites_past_reason(&chained(36, 59)).expect("refused");
        assert!(why.contains("pieces"), "{why}");
        assert!(register_font("Bomb", chained(36, 59)).is_err());
        // A short chain — sixty-four pieces — is a face like any other.
        assert_eq!(composites_past_reason(&chained(36, 41)), None);
    }

    /// A face is taken out of a collection by its name, and is that face.
    #[test]
    fn a_face_comes_out_of_a_collection() {
        const FACES: [&[u8]; 2] = [
            include_bytes!("../assets/DejaVuSans.ttf"),
            include_bytes!("../../../app/public/fonts/DejaVuSansMono.ttf"),
        ];
        // Both one after the other, each table counted from the file's start.
        let mut all = b"ttcf\x00\x01\x00\x00\x00\x00\x00\x02".to_vec();
        let mut at = 20usize;
        for f in FACES {
            all.extend_from_slice(&(at as u32).to_be_bytes());
            at += f.len().next_multiple_of(4);
        }
        for f in FACES {
            let from = all.len();
            all.extend_from_slice(f);
            all.resize(all.len().next_multiple_of(4), 0);
            let tables = usize::from(u16::from_be_bytes([f[4], f[5]]));
            for t in 0..tables {
                let o = from + 12 + 16 * t + 8;
                let was = u32::from_be_bytes(all[o..o + 4].try_into().unwrap());
                all[o..o + 4].copy_from_slice(&(was + from as u32).to_be_bytes());
            }
        }
        let mono = face_of_collection(all.clone(), "DejaVuSansMono");
        assert_eq!(family_of(&mono).as_deref(), Some("DejaVu Sans Mono"));
        register_font("Out Of A Collection", mono).unwrap();
        assert!(face_has_char(
            font_bytes("Out Of A Collection").unwrap(),
            0,
            'g'
        ));
        let first = face_of_collection(all, "nobody");
        assert_eq!(family_of(&first).as_deref(), Some("DejaVu Sans"));
        assert_eq!(face_of_collection(FACES[1].to_vec(), "x"), FACES[1]);
        let cut = b"ttcf\x00\x01\x00\x00\xff\xff\xff\xff".to_vec();
        assert_eq!(face_of_collection(cut.clone(), "x"), cut);
    }
}
