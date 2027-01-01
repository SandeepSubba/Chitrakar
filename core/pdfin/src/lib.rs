//! Reading a PDF — and an Illustrator file, which since Illustrator 9 is
//! a PDF with Illustrator's own data beside it — as a picture of a page.
//!
//! The page is drawn by `hayro`, a PDF renderer in Rust that runs where
//! the engine does, at the resolution asked for, on a clear ground so a
//! page's own white is the only white there is. It comes in as pixels,
//! not shapes: a PDF is a program for drawing a page, and turning its
//! drawing back into layers an editor can change — which of its hundred
//! paths are one letter — is a different and much larger thing. What a
//! page is drawn at is asked for, so a page wanted for print comes in
//! with the pixels print needs.
//!
//! The fourteen fonts every PDF reader is expected to have (Helvetica,
//! Times, Courier, Symbol and the rest) come with `hayro` itself — Foxit's
//! CFF versions, BSD-licensed — so a page that names one and does not
//! carry it still has its text.

use hayro::hayro_interpret::InterpreterSettings;
use hayro::hayro_syntax::Pdf;
use hayro::{render, PixmapSettings, RenderCache, RenderSettings};

/// The most pixels a page is drawn at on a side: past it the renderer's
/// own surface cannot go.
pub const SIDE_MOST: u32 = 16_384;

/// Whether the bytes are a PDF (or an Illustrator file saved with its PDF
/// inside). The header may sit a little way in, after junk some tools
/// write first.
pub fn is_pdf(b: &[u8]) -> bool {
    b.len() >= 5 && b[..b.len().min(1024)].windows(5).any(|w| w == b"%PDF-")
}

/// A page drawn: 8-bit sRGB with straight alpha.
pub struct Page {
    pub width: u32,
    pub height: u32,
    pub rgba8: Vec<u8>,
    /// Fonts the page names and the file does not carry, by name, each
    /// drawn in a stand-in face; `true` with the name where it is a CJK
    /// font, whose text the stand-in has no letters for.
    pub missing_fonts: Vec<(String, bool)>,
}

/// What went wrong, in words.
#[derive(Debug, Clone, PartialEq)]
pub struct PdfError(pub String);

impl std::fmt::Display for PdfError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

fn bad(what: impl std::fmt::Display) -> PdfError {
    PdfError(format!("PDF: {what}"))
}

fn open(bytes: &[u8], password: &str) -> Result<Pdf, PdfError> {
    if !is_pdf(bytes) {
        // An Illustrator file from before Illustrator 9 is PostScript.
        return Err(if bytes.starts_with(b"%!PS") {
            bad("an Illustrator or PostScript file from before PDF; save it again as PDF-compatible")
        } else {
            bad("not a PDF")
        });
    }
    use hayro::hayro_syntax::DecryptionError;
    Pdf::new_with_password(bytes.to_vec(), password).map_err(|e| match e {
        // (These words are what the page asks for the password on.)
        hayro::hayro_syntax::LoadPdfError::Decryption(DecryptionError::PasswordProtected) => {
            bad("protected by a password")
        }
        hayro::hayro_syntax::LoadPdfError::Decryption(_) => {
            bad("locked in a way the editor cannot open")
        }
        hayro::hayro_syntax::LoadPdfError::Invalid => bad("could not be read"),
    })
}

/// The fonts named in `fonts` (and in the forms of `forms`, a few deep)
/// that the file does not carry and that are not one of the fourteen
/// every reader has, each with whether it is for Chinese, Japanese or
/// Korean text.
/// The most fonts not carried that are named, and the most fonts looked
/// at in finding them.
const NAMES_SAID_MOST: usize = 64;
const FONTS_LOOKED_MOST: usize = 4096;

/// What the walk for fonts has been through: the names said, and the
/// forms looked in. A form listed many times over, in forms listed many
/// times over, was walked each time: five forms each naming the next
/// sixty-four times held the page two minutes.
#[derive(Default)]
struct Seen {
    names: std::collections::HashSet<Vec<u8>>,
    /// Each form looked in, with the shallowest depth it was looked in
    /// at: met first deep, where its own forms are not walked, and then
    /// nearer the page, it is walked again from there. Kept once, from
    /// wherever it was met first, a font two forms down was not said or
    /// was, by the order of the page's names.
    forms: std::collections::HashMap<(i32, i32), usize>,
    /// Forms looked in, all told, so a file of many different forms is
    /// read only so far.
    looked: usize,
    /// Fonts looked at, all told.
    fonts: usize,
}

/// The fonts a resource dictionary's text is set in that the file does
/// not carry, looked for in its own fonts and in the forms, patterns and
/// Type 3 glyphs it draws with.
fn fonts_not_carried_in(
    res: &hayro::hayro_syntax::object::Dict<'_>,
    depth: usize,
    seen: &mut Seen,
) -> Vec<(String, bool)> {
    use hayro::hayro_syntax::object::Dict;
    let fonts = res.get::<Dict<'_>>(b"Font").unwrap_or_default();
    let forms = res.get::<Dict<'_>>(b"XObject").unwrap_or_default();
    let patterns = res.get::<Dict<'_>>(b"Pattern").unwrap_or_default();
    fonts_not_carried(&fonts, &forms, &patterns, depth, seen, None)
}

/// What a content stream draws by name besides fonts: a form or a
/// picture (`Do`), or a graphics state (`gs`), either of which can set
/// text in a font the stream itself never names.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum DrawnBy {
    XObject,
    State,
}

/// Whether a form sets text in the fonts of what draws it, having none
/// of its own to set it in — itself, or by a form it draws.
/// `budget` is how many more forms may be opened to find out.
fn sets_text_in_anothers(
    form: &hayro::hayro_syntax::object::Stream<'_>,
    depth: usize,
    budget: &std::cell::Cell<u32>,
) -> bool {
    use hayro::hayro_syntax::object::{Dict, Name, Stream};
    let res = form.dict().get::<Dict<'_>>(b"Resources");
    if res.as_ref().is_some_and(|r| r.contains_key(b"Font")) {
        return false;
    }
    // Too deep to follow, or not to be read: said rather than not.
    if depth > 2 || budget.get() == 0 {
        return true;
    }
    budget.set(budget.get() - 1);
    let Ok(content) = form.decoded() else {
        return true;
    };
    if content.windows(2).any(|w| w == b"Tf") {
        return true;
    }
    let Some(forms) = res.and_then(|r| r.get::<Dict<'_>>(b"XObject")) else {
        return false;
    };
    let any = forms.keys().take(16).any(|k| {
        forms.get::<Stream<'_>>(k.as_ref()).is_some_and(|x| {
            x.dict()
                .get::<Name<'_>>(b"Subtype")
                .is_some_and(|t| t.as_str() == "Form")
                && sets_text_in_anothers(&x, depth + 1, budget)
        })
    });
    any
}

/// The font resources a content stream sets text in (`/F1 12 Tf`), or
/// `None` where there is no stream to read, or where something it draws
/// may set text some other way (`may_set_text`: a form with no resources
/// of its own takes the page's fonts; a graphics state can carry a
/// font). Strings, comments and a picture's inline bytes are stepped
/// over rather than read as words, and a name's escapes (`#20`) read.
fn fonts_set_in(
    content: Option<&[u8]>,
    may_set_text: impl Fn(DrawnBy, &[u8]) -> bool,
) -> Option<std::collections::HashSet<Vec<u8>>> {
    let c = content?;
    let n = c.len();
    let mut used = std::collections::HashSet::new();
    let mut last_name: Option<Vec<u8>> = None;
    let delim = |b: u8| b.is_ascii_whitespace() || b"[]()<>{}%/".contains(&b);
    let hex = |b: u8| (b as char).to_digit(16).map(|d| d as u8);
    let mut i = 0;
    while i < n {
        match c[i] {
            b if b.is_ascii_whitespace() => i += 1,
            // A comment, to the end of its line.
            b'%' => {
                while i < n && c[i] != b'\n' && c[i] != b'\r' {
                    i += 1;
                }
            }
            // A string, its parentheses nested and its escapes stepped
            // over: the words in "(Do it)" or "(Up 5%)" are the text's.
            b'(' => {
                let mut depth = 1;
                i += 1;
                while i < n && depth > 0 {
                    match c[i] {
                        b'\\' => i += 1,
                        b'(' => depth += 1,
                        b')' => depth -= 1,
                        _ => {}
                    }
                    i += 1;
                }
            }
            // A dictionary's brackets, or a string in hex.
            b'<' if c.get(i + 1) == Some(&b'<') => i += 2,
            b'<' => {
                while i < n && c[i] != b'>' {
                    i += 1;
                }
                i += 1;
            }
            b'>' | b'[' | b']' | b'{' | b'}' | b')' => i += 1,
            _ => {
                // A token: a name begins at its slash and runs to the
                // next delimiter, so `BT/F1` is two.
                let start = i;
                i += 1;
                while i < n && !delim(c[i]) {
                    i += 1;
                }
                let token = &c[start..i];
                if let Some(raw) = token.strip_prefix(b"/") {
                    let mut name = Vec::with_capacity(raw.len());
                    let mut k = 0;
                    while k < raw.len() {
                        match (
                            raw[k],
                            raw.get(k + 1).and_then(|b| hex(*b)),
                            raw.get(k + 2).and_then(|b| hex(*b)),
                        ) {
                            (b'#', Some(h), Some(l)) => {
                                name.push(h * 16 + l);
                                k += 3;
                            }
                            (b, _, _) => {
                                name.push(b);
                                k += 1;
                            }
                        }
                    }
                    last_name = Some(name);
                } else if token == b"Tf" {
                    if let Some(name) = &last_name {
                        used.insert(name.clone());
                    }
                } else if token == b"Do" || token == b"gs" {
                    let by = if token == b"Do" {
                        DrawnBy::XObject
                    } else {
                        DrawnBy::State
                    };
                    if may_set_text(by, last_name.as_deref().unwrap_or_default()) {
                        return None;
                    }
                } else if token == b"ID" {
                    // A picture's own bytes, which can hold anything —
                    // an "EI" among them, which ended the picture early
                    // and read the rest of the page as a string. Its
                    // length is not said without decoding it, so nothing
                    // is ruled out.
                    return None;
                }
            }
        }
    }
    Some(used)
}

/// Whether a font's name says it sets Chinese, Japanese or Korean: a
/// face named for it but ordered by glyph number (`Identity`) says so
/// nowhere else.
fn named_cjk(name: &str) -> bool {
    let n = name.to_ascii_lowercase().replace([' ', '-', '_'], "");
    [
        "cjk",
        "sourcehan",
        "msgothic",
        "mspgothic",
        "msuigothic",
        "gothicbbb",
        "mincho",
        "simsun",
        "simhei",
        "songti",
        "kaiti",
        "fangsong",
        "batang",
        "gulim",
        "dotum",
        "malgun",
        "meiryo",
        "hiragino",
        "pingfang",
        "heiti",
        "msung",
        "mhei",
        "stsong",
        "stheiti",
        "nanum",
        "microsoftyahei",
        "microsoftjhenghei",
        "mingliu",
        "pmingliu",
        "yugothic",
        "yumincho",
        "sansjp",
        "serifjp",
        "sanskr",
        "serifkr",
        "sanssc",
        "serifsc",
        "sanstc",
        "seriftc",
        "sanshk",
    ]
    .iter()
    .any(|k| match *k {
        // Short names read only where a word starts — after anything not
        // a letter, or a capital after a small letter ("AdobeMSung"):
        // "MSung", "MHei" and "Heiti" are faces, the same letters inside
        // "Samsung" and "Fahrenheit" are not, and a SamsungOne heading
        // was said to be left out as Korean.
        "msung" | "mhei" | "heiti" => {
            let lower = name.to_ascii_lowercase();
            let bytes = name.as_bytes();
            lower.match_indices(k).any(|(at, _)| {
                at == 0
                    || !bytes[at - 1].is_ascii_alphabetic()
                    || (bytes[at].is_ascii_uppercase() && bytes[at - 1].is_ascii_lowercase())
            })
        }
        // A region's letters after a sans or a serif name the CJK faces
        // only of the families that are set that way: "Noto Sans SC" is
        // Chinese, "Alegreya Sans SC" small capitals, and "Sanskrit" no
        // Korean at all.
        "sansjp" | "serifjp" | "sanskr" | "serifkr" | "sanssc" | "serifsc" | "sanstc"
        | "seriftc" | "sanshk" => ["noto", "sourcehan"]
            .iter()
            .any(|f| n.contains(&format!("{f}{k}"))),
        _ => n.contains(k),
    })
}

fn fonts_not_carried(
    fonts: &hayro::hayro_syntax::object::Dict<'_>,
    forms: &hayro::hayro_syntax::object::Dict<'_>,
    patterns: &hayro::hayro_syntax::object::Dict<'_>,
    depth: usize,
    seen: &mut Seen,
    used: Option<&std::collections::HashSet<Vec<u8>>>,
) -> Vec<(String, bool)> {
    use hayro::hayro_syntax::object::{Array, Dict, Name, Stream};
    let mut out = Vec::new();
    let carried = |d: &Dict<'_>| {
        d.get::<Dict<'_>>(b"FontDescriptor").is_some_and(|f| {
            f.contains_key(b"FontFile")
                || f.contains_key(b"FontFile2")
                || f.contains_key(b"FontFile3")
        })
    };
    for key in fonts.keys().take(256) {
        // Only a font the page sets text in: one listed in a resource
        // dictionary shared by every page, and set in on none of this
        // one's, was said to be missing on a page holding no text.
        if used.is_some_and(|u| !u.contains(key.as_ref())) {
            continue;
        }
        // Enough said, or enough looked at.
        seen.fonts += 1;
        if seen.names.len() >= NAMES_SAID_MOST || seen.fonts > FONTS_LOOKED_MOST {
            break;
        }
        let Some(font) = fonts.get::<Dict<'_>>(key.as_ref()) else {
            continue;
        };
        let subtype = font.get::<Name<'_>>(b"Subtype");
        let subtype = subtype.as_ref().map(|n| n.as_str()).unwrap_or("");
        // A Type 3 font draws its glyphs with fonts of its own.
        if subtype == "Type3" {
            if depth < 4 {
                if let Some(res) = font.get::<Dict<'_>>(b"Resources") {
                    out.extend(fonts_not_carried_in(&res, depth + 1, seen));
                }
            }
            continue;
        }
        let base = font
            .get::<Name<'_>>(b"BaseFont")
            .map(|n| n.as_str().to_string())
            .unwrap_or_default();
        // A subset's tag ("ABCDEF+") is not part of the name.
        let base = match base.split_once('+') {
            Some((tag, rest)) if tag.len() == 6 && tag.bytes().all(|b| b.is_ascii_uppercase()) => {
                rest.to_string()
            }
            _ => base,
        };
        let (is_carried, cjk) = if subtype == "Type0" {
            let child = font
                .get::<Array<'_>>(b"DescendantFonts")
                .and_then(|a| a.iter::<Dict<'_>>().next());
            let ordering = child
                .as_ref()
                .and_then(|c| c.get::<Dict<'_>>(b"CIDSystemInfo"))
                .and_then(|i| i.get::<hayro::hayro_syntax::object::String<'_>>(b"Ordering"))
                .map(|o| o.as_bytes().to_vec())
                .unwrap_or_default();
            let encoding = font
                .get::<Name<'_>>(b"Encoding")
                .map(|n| n.as_str().to_string())
                .unwrap_or_default();
            // Or a face named for one of those scripts, which a file
            // ordering its glyphs by number says nowhere else. (Ordered so
            // but Latin, a stand-in face draws it by what it maps to.)
            let cjk = [&b"Japan1"[..], b"GB1", b"CNS1", b"Korea1"].contains(&&ordering[..])
                || ["JIS", "GB", "CNS", "KSC", "KSCms", "UHC", "B5"]
                    .iter()
                    .any(|k| encoding.starts_with("Uni") && encoding.contains(k))
                || named_cjk(&base);
            (child.as_ref().is_some_and(carried), cjk)
        } else {
            (carried(&font), false)
        };
        if is_carried {
            continue;
        }
        // The fourteen, and the names every reader takes for them.
        let family = base
            .split(['-', ','])
            .next()
            .unwrap_or("")
            .to_ascii_lowercase()
            .replace(' ', "");
        let standard = [
            "helvetica",
            "arial",
            "arialmt",
            "times",
            "timesnewroman",
            "timesnewromanps",
            "timesnewromanpsmt",
            "timesroman",
            "courier",
            "couriernew",
            "couriernewpsmt",
            "couriernewps",
            "symbol",
            "symbolmt",
            "zapfdingbats",
        ]
        .contains(&family.as_str());
        if !cjk && (standard || base.is_empty()) {
            continue;
        }
        let name = if base.is_empty() {
            "a font".to_string()
        } else {
            base
        };
        // A few dozen said are enough to say it; a file listing tens of
        // thousands held the reader half a minute counting them.
        if seen.names.len() < NAMES_SAID_MOST && seen.names.insert(name.as_bytes().to_vec()) {
            out.push((name, cjk));
        }
    }
    if depth < 4 {
        // Forms, and tiling patterns, which are forms laid over and over.
        for (forms, key) in forms
            .keys()
            .take(256)
            .map(|k| (forms, k))
            .chain(patterns.keys().take(256).map(|k| (patterns, k)))
        {
            // Each form once, and a few hundred in all.
            if let Some(r) = forms.get_ref(key.as_ref()) {
                let at = (r.obj_number, r.gen_number);
                if seen.forms.get(&at).is_some_and(|d| *d <= depth + 1) {
                    continue;
                }
                seen.forms.insert(at, depth + 1);
            }
            seen.looked += 1;
            if seen.looked > 512 {
                break;
            }
            let Some(form) = forms.get::<Stream<'_>>(key.as_ref()) else {
                continue;
            };
            let Some(res) = form.dict().get::<Dict<'_>>(b"Resources") else {
                continue;
            };
            out.extend(fonts_not_carried_in(&res, depth + 1, seen));
        }
    }
    out
}

/// How many times a page draws a form in all, a form drawn inside a form
/// drawn eight times counted eight times over — past this, refused. The
/// renderer has no budget of its own: a 2 KB file of twelve forms each
/// drawing the next eight times asks for sixty-eight billion. A plot of
/// a hundred thousand markers, each a form, asks for a hundred thousand
/// and is drawn. (What slips past — a tiling pattern's cell, a Type3
/// glyph — only holds the worker drawing it, which the page can stop.)
const FORMS_DRAWN_MOST: u64 = 5_000_000;

/// What `forms_drawn` has counted: by a form, and the form whose
/// resources it was drawn with (the page's are `(0, 0)`).
type FormsKnown = std::collections::HashMap<((i32, i32), (i32, i32)), u64>;

/// How many forms drawing `content` with `forms` at hand draws, all told:
/// read with the renderer's own reader, so a name spelled with `#58`, a
/// comment or a stray byte before `Do` reads as it draws. Only forms are
/// opened: an image is drawn once and has nothing inside, and decoding
/// each at full size to find that out cost a photograph ten times over.
/// `known` is kept by the form and whose resources it was drawn with,
/// since a form with none of its own takes its caller's.
fn forms_drawn(
    forms: &hayro::hayro_syntax::object::Dict<'_>,
    owner: (i32, i32),
    content: &[u8],
    depth: usize,
    known: &mut FormsKnown,
) -> u64 {
    forms_drawn_to(
        forms,
        owner,
        content,
        depth,
        known,
        &mut FormsKnownDeep::new(),
    )
    .0
}

/// Counts cut off by the depth the renderer stops at, kept by the depth
/// they were counted from as well, since from a shallower one the same
/// form draws more.
type FormsKnownDeep = std::collections::HashMap<((i32, i32), (i32, i32), usize), u64>;

/// How deep the renderer draws forms inside forms before it stops.
const FORMS_DEEPEST: usize = 50;

/// `forms_drawn`, and whether the count was cut off by that depth.
fn forms_drawn_to(
    forms: &hayro::hayro_syntax::object::Dict<'_>,
    owner: (i32, i32),
    content: &[u8],
    depth: usize,
    known: &mut FormsKnown,
    deep: &mut FormsKnownDeep,
) -> (u64, bool) {
    use hayro::hayro_syntax::content::{ops::TypedInstruction, TypedIter};
    use hayro::hayro_syntax::object::{Dict, Name, Stream};
    // As deep as the renderer goes, and no deeper: a form drawing itself
    // (a damaged file's way) is drawn so far and stopped there, and was
    // refused, entered again and again past sixty-four. A count cut off
    // here is not kept for the form as a whole: kept, it was used again
    // where the page drew that form directly, under a fan of sixty-eight
    // billion.
    if depth > FORMS_DEEPEST {
        return (0, true);
    }
    let mut named: std::collections::HashMap<Vec<u8>, u64> = std::collections::HashMap::new();
    let mut ops = TypedIter::new(content);
    while let Some(op) = ops.next() {
        if let TypedInstruction::XObject(x) = op {
            *named.entry(x.0.as_ref().to_vec()).or_insert(0) += 1;
        }
    }
    let mut total: u64 = 0;
    let mut cut_off = false;
    for (name, times) in named {
        let Some(form) = forms.get::<Stream<'_>>(&name[..]) else {
            continue;
        };
        if form.dict().get::<Name<'_>>(b"Subtype").as_deref() != Some(&b"Form"[..]) {
            continue;
        }
        let at = forms
            .get_ref(&name[..])
            .map(|r| (r.obj_number, r.gen_number));
        let own = form
            .dict()
            .get::<Dict<'_>>(b"Resources")
            .and_then(|res| res.get::<Dict<'_>>(b"XObject"));
        let owner = match (&own, at) {
            (Some(_), Some(at)) => at,
            _ => owner,
        };
        let kept = at.and_then(|at| {
            known
                .get(&(at, owner))
                .map(|n| (*n, false))
                .or_else(|| deep.get(&(at, owner, depth)).map(|n| (*n, true)))
        });
        let inside = match kept {
            Some((n, cut)) => {
                cut_off |= cut;
                n
            }
            None => {
                let data = form.decoded().map(|d| d.to_vec()).unwrap_or_default();
                let (n, cut) = forms_drawn_to(
                    own.as_ref().unwrap_or(forms),
                    owner,
                    &data,
                    depth + 1,
                    known,
                    deep,
                );
                if let Some(at) = at {
                    if cut {
                        deep.insert((at, owner, depth), n);
                    } else {
                        known.insert((at, owner), n);
                    }
                }
                cut_off |= cut;
                n
            }
        };
        total = total.saturating_add(times.saturating_mul(inside.saturating_add(1)));
        if total > FORMS_DRAWN_MOST {
            return (total, cut_off);
        }
    }
    (total, cut_off)
}

/// Each page's size, in points (72 to the inch), as it would be shown.
pub fn pdf_page_sizes(bytes: &[u8]) -> Result<Vec<(f32, f32)>, PdfError> {
    pdf_page_sizes_with(bytes, "")
}

/// [`pdf_page_sizes`], of a file its password opens.
pub fn pdf_page_sizes_with(bytes: &[u8], password: &str) -> Result<Vec<(f32, f32)>, PdfError> {
    let pdf = open(bytes, password)?;
    let sizes: Vec<(f32, f32)> = pdf.pages().iter().map(|p| p.render_dimensions()).collect();
    if sizes.is_empty() {
        return Err(bad("has no pages"));
    }
    Ok(sizes)
}

/// Draw one page (counted from 0) at `dpi`, as 8-bit sRGB with straight
/// alpha — clear wherever the page draws nothing.
pub fn render_pdf_page(bytes: &[u8], page: usize, dpi: f32) -> Result<Page, PdfError> {
    render_pdf_page_with(bytes, page, dpi, "")
}

/// [`render_pdf_page`], of a file its password opens.
pub fn render_pdf_page_with(
    bytes: &[u8],
    page: usize,
    dpi: f32,
    password: &str,
) -> Result<Page, PdfError> {
    let pdf = open(bytes, password)?;
    let pages = pdf.pages();
    let p = pages
        .get(page)
        .ok_or_else(|| bad(format!("has no page {}", page + 1)))?;
    let (w, h) = p.render_dimensions();
    if !(dpi.is_finite() && dpi > 0.0) {
        return Err(bad("a resolution that is not one"));
    }
    // Taken down to fit the renderer when a resolution would pass it.
    let mut scale = dpi / 72.0;
    let longest = w.max(h) * scale;
    if longest > SIDE_MOST as f32 {
        scale *= SIDE_MOST as f32 / longest;
    }
    // The renderer floors its size, and in single precision a letter
    // page at 300 dpi is 3299.9998 pixels tall: a pixel short of what the
    // window promised, the page's last row lost. Nudged up by a part in a
    // hundred thousand, a whole size lands whole.
    scale *= 1.0 + 1e-5;
    if !(w > 0.0 && h > 0.0 && w.is_finite() && h.is_finite()) {
        return Err(bad("a page with no size"));
    }
    // A side thinner than a pixel at this resolution is drawn one pixel
    // across, as the window says it comes in: the renderer floors, and a
    // page 3 points tall at 18 dpi came back no rows high and was refused
    // in the engine's words.
    let (x_scale, y_scale) = (scale.max(1.00001 / w), scale.max(1.00001 / h));
    if let Some(content) = p.page_stream() {
        let mut known = std::collections::HashMap::new();
        if forms_drawn(&p.resources().x_objects, (0, 0), content, 0, &mut known) > FORMS_DRAWN_MOST
        {
            return Err(bad(
                "draws its parts too many times over to be drawn — forms that draw forms, each many times",
            ));
        }
    }
    // Fonts the file names but does not carry are drawn in a stand-in
    // face, as the default does — and noted: a Japanese PDF whose fonts
    // were left out came in blank, with no word.
    let missing = std::sync::Arc::new(std::sync::Mutex::new(Vec::<(String, bool)>::new()));
    // Annotations marked not for the screen (NoView) — a stamp or a
    // watermark for print — were drawn into the picture: the renderer
    // passes over only the hidden ones. Where every annotation it would
    // draw is one of those, none are drawn.
    let for_print_only = {
        use hayro::hayro_syntax::object::{Array, Dict};
        let (mut shown, mut not_for_view) = (0usize, 0usize);
        let annots = p.raw().get::<Array<'_>>(b"Annots");
        for annot in annots.iter().flat_map(|a| a.iter::<Dict<'_>>()).take(4096) {
            let flags = annot.get::<u32>(b"F").unwrap_or(0);
            if flags & 2 != 0 || !annot.contains_key(b"AP") {
                continue;
            }
            shown += 1;
            if flags & 32 != 0 {
                not_for_view += 1;
            }
        }
        shown > 0 && not_for_view == shown
    };
    let settings = {
        let plain = InterpreterSettings::default();
        let stand_in = plain.font_resolver.clone();
        let noted = missing.clone();
        InterpreterSettings {
            font_resolver: std::sync::Arc::new(move |query| {
                if let hayro::hayro_interpret::font::FontQuery::Fallback(f) = query {
                    let name = f
                        .post_script_name
                        .clone()
                        .or_else(|| f.font_name.clone())
                        .unwrap_or_else(|| "a font".into());
                    // One of the four collections; ordered by glyph
                    // number ("Identity"), it is any script at all, and a
                    // Latin face so ordered was said left out while drawn.
                    let cjk = f.character_collection.as_ref().is_some_and(|c| {
                        let family = format!("{:?}", c.family);
                        ["Japan1", "GB1", "CNS1", "Korea1"]
                            .iter()
                            .any(|k| family.ends_with(k))
                    }) || named_cjk(&name);
                    if let Ok(mut m) = noted.lock() {
                        if !m.iter().any(|(n, _)| *n == name) {
                            m.push((name, cjk));
                        }
                    }
                }
                stand_in(query)
            }),
            render_annotations: plain.render_annotations && !for_print_only,
            ..plain
        }
    };
    let pixmap = render(
        p,
        &RenderCache::new(),
        &settings,
        &RenderSettings::default(),
        &PixmapSettings {
            x_scale,
            y_scale,
            ..Default::default()
        },
    );
    let (width, height) = (pixmap.width() as u32, pixmap.height() as u32);
    let rgba8 = pixmap.take_rgba8(hayro::vello_cpu::peniko::ImageAlphaType::Alpha);
    let mut missing_fonts = missing.lock().map(|m| m.clone()).unwrap_or_default();
    // The renderer asks for a standard face by name for a font it is not
    // given whose name says sans, serif or mono, and is never asked of the
    // name: a Japanese Noto Sans came in blank, and a Calibri in another
    // face, with nothing said. So the page's fonts are read here too.
    let mut seen = Seen::default();
    // A form with no resources of its own sets its text in the page's
    // fonts, and a graphics state can carry one; a picture cannot.
    let res = p.resources();
    // Each asked about once, however often it is drawn, and no more forms
    // opened than a page has any call for: seventeen kilobytes laying one
    // mask of nested forms over and over took most of a minute.
    let asked: std::cell::RefCell<std::collections::HashMap<(bool, Vec<u8>), bool>> =
        Default::default();
    let budget = std::cell::Cell::new(64u32);
    let sets_text = |by: DrawnBy, name: &[u8]| {
        use hayro::hayro_syntax::object::{Dict, Name, Stream};
        match by {
            // A form that does not name fonts of its own, or draws forms
            // of its own, can set its text in the page's: a form whose
            // resources held only a ProcSet, and a form inside a form,
            // set text in the page's Calibri and nothing said so.
            DrawnBy::XObject => match res.x_objects.get::<Stream<'_>>(name) {
                Some(x) => {
                    let d = x.dict();
                    let image = d
                        .get::<Name<'_>>(b"Subtype")
                        .is_some_and(|t| t.as_str() == "Image");
                    let own_fonts = d
                        .get::<Dict<'_>>(b"Resources")
                        .is_some_and(|r| r.contains_key(b"Font"));
                    let draws_forms = || {
                        if budget.get() == 0 {
                            return true;
                        }
                        budget.set(budget.get() - 1);
                        x.decoded()
                            .map(|c| c.windows(2).any(|w| w == b"Do"))
                            .unwrap_or(true)
                    };
                    !image && (!own_fonts || draws_forms())
                }
                None => false,
            },
            // A state with a font, or one whose soft mask sets text in
            // the page's. (A mask's own fonts are read below; counting
            // every mask as setting text, every page with any
            // transparency named every font it lists, and counting none,
            // words in a mask in the page's Calibri went unsaid.)
            DrawnBy::State => res.ext_g_states.get::<Dict<'_>>(name).is_none_or(|g| {
                g.contains_key(b"Font")
                    || g.get::<Dict<'_>>(b"SMask")
                        .and_then(|m| m.get::<Stream<'_>>(b"G"))
                        .is_some_and(|group| sets_text_in_anothers(&group, 0, &budget))
            }),
        }
    };
    let used = fonts_set_in(p.page_stream(), |by, name| {
        let key = (by == DrawnBy::State, name.to_vec());
        if let Some(known) = asked.borrow().get(&key) {
            return *known;
        }
        let answer = sets_text(by, name);
        asked.borrow_mut().insert(key, answer);
        answer
    });
    let mut found = fonts_not_carried(
        &p.resources().fonts,
        &p.resources().x_objects,
        &p.resources().patterns,
        0,
        &mut seen,
        used.as_ref(),
    );
    // And in the soft masks its graphics states lay, whose groups set
    // text with resources of their own: text in a mask drawn in a stand-in
    // face went unsaid.
    {
        use hayro::hayro_syntax::object::{Dict, Stream};
        let states = &p.resources().ext_g_states;
        for key in states.keys().take(256) {
            let Some(group) = states
                .get::<Dict<'_>>(key.as_ref())
                .and_then(|g| g.get::<Dict<'_>>(b"SMask"))
                .and_then(|m| m.get::<Stream<'_>>(b"G"))
            else {
                continue;
            };
            if let Some(res) = group.dict().get::<Dict<'_>>(b"Resources") {
                found.extend(fonts_not_carried_in(&res, 1, &mut seen));
            }
        }
    }
    // And in what its annotations show — a form's filled-in fields —
    // which are drawn with resources of their own.
    {
        use hayro::hayro_syntax::object::{Array, Dict, Stream};
        let annots = p.raw().get::<Array<'_>>(b"Annots");
        for annot in annots.iter().flat_map(|a| a.iter::<Dict<'_>>()).take(256) {
            // Only what is drawn: a field marked hidden, or one for print
            // where the page's annotations are left out for it, was said to
            // be drawn in a stand-in face where nothing was drawn.
            let flags = annot.get::<u32>(b"F").unwrap_or(0);
            if flags & 2 != 0 || (for_print_only && flags & 32 != 0) {
                continue;
            }
            let Some(ap) = annot.get::<Dict<'_>>(b"AP") else {
                continue;
            };
            let normal: Vec<Stream<'_>> = match ap.get::<Stream<'_>>(b"N") {
                Some(one) => vec![one],
                None => ap
                    .get::<Dict<'_>>(b"N")
                    .map(|states| {
                        states
                            .keys()
                            .take(16)
                            .filter_map(|k| states.get::<Stream<'_>>(k.as_ref()))
                            .collect()
                    })
                    .unwrap_or_default(),
            };
            for shown in normal {
                if let Some(res) = shown.dict().get::<Dict<'_>>(b"Resources") {
                    found.extend(fonts_not_carried_in(&res, 1, &mut seen));
                }
            }
        }
    }
    for (name, cjk) in found {
        match missing_fonts.iter_mut().find(|(n, _)| *n == name) {
            // Left out, not stood in for, where either reading says so.
            Some((_, was)) => *was |= cjk,
            None => missing_fonts.push((name, cjk)),
        }
    }
    Ok(Page {
        width,
        height,
        rgba8,
        missing_fonts,
    })
}

/// The module the page loads when a PDF is first opened.
#[cfg(target_arch = "wasm32")]
mod wasm {
    use wasm_bindgen::prelude::*;

    /// Each page's size in points, JSON `[[width, height], …]`.
    #[wasm_bindgen]
    pub fn page_sizes(bytes: &[u8], password: &str) -> Result<String, JsError> {
        let sizes = super::pdf_page_sizes_with(bytes, password).map_err(|e| JsError::new(&e.0))?;
        Ok(serde_json::to_string(&sizes).unwrap_or_else(|_| "[]".into()))
    }

    /// One page (counted from 0) drawn at `dpi`: width and height as two
    /// little-endian u32s, then RGBA with straight alpha.
    #[wasm_bindgen]
    pub fn render_page(
        bytes: &[u8],
        page: u32,
        dpi: f32,
        password: &str,
    ) -> Result<Vec<u8>, JsError> {
        let p = super::render_pdf_page_with(bytes, page as usize, dpi, password)
            .map_err(|e| JsError::new(&e.0))?;
        let mut out = Vec::with_capacity(8 + p.rgba8.len());
        out.extend_from_slice(&p.width.to_le_bytes());
        out.extend_from_slice(&p.height.to_le_bytes());
        out.extend_from_slice(&p.rgba8);
        LAST_MISSING.with(|m| *m.borrow_mut() = p.missing_fonts);
        Ok(out)
    }

    thread_local! {
        static LAST_MISSING: std::cell::RefCell<Vec<(String, bool)>> = const { std::cell::RefCell::new(Vec::new()) };
    }

    /// The fonts the page drawn last named and its file did not carry,
    /// JSON `[[name, cjk], …]`.
    #[wasm_bindgen]
    pub fn missing_fonts() -> String {
        LAST_MISSING.with(|m| serde_json::to_string(&*m.borrow()).unwrap_or_else(|_| "[]".into()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A face is called Chinese, Japanese or Korean by its name, and not
    /// by letters inside another word: a SamsungOne heading and a font
    /// named for Sanskrit were said to be left out as Korean.
    #[test]
    fn a_face_is_cjk_by_its_name_not_by_letters_inside_another() {
        for cjk in [
            "MSung-Light",
            "ABCDEF+MSungStd",
            "AdobeMSungStd-Light",
            "MHei-Medium",
            "Heiti SC",
            "STHeiti",
            "NotoSansKR-Bold",
            "NotoSerifJP-Regular",
            "SourceHanSansSC-Bold",
            "SimSun",
            "STSong",
        ] {
            assert!(named_cjk(cjk), "{cjk}");
        }
        for not in [
            "SamsungOne-400",
            "SamsungSharpSans",
            "SanskritText",
            "AlegreyaSansSC-Regular",
            "EncodeSansSC-Bold",
            "Fahrenheit-Italic",
            "Helvetica",
            "Calibri",
        ] {
            assert!(!named_cjk(not), "{not}");
        }
    }

    /// A spot colour whose function gives a value too many, or too few, is
    /// drawn, as other readers draw it: the page was refused for it.
    #[test]
    fn a_spot_colour_of_the_wrong_count_is_drawn() {
        let page = "/N cs .5 scn 0 0 200 100 re f";
        for (space, function, want) in [
            ("/DeviceRGB", "{ dup dup dup }", Some([128u8; 3])),
            ("/DeviceRGB", "{ dup dup }", Some([128; 3])),
            ("/DeviceRGB", "{ dup }", None),
            ("/DeviceRGB", "{ pop .2 .9 .4 .1 }", Some([51, 230, 102])),
            ("/DeviceRGB", "{ pop .2 .9 }", Some([51, 230, 0])),
            ("/DeviceCMYK", "{ dup }", None),
            ("/DeviceGray", "{ dup dup }", Some([128; 3])),
        ] {
            let objects = [
                "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
                "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
                format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 100] /Contents 4 0 R /Resources << /ColorSpace << /N [/Separation /A {space} 5 0 R] >> >> >>"),
                format!("<< /Length {} >>\nstream\n{page}\nendstream", page.len()),
                format!("<< /FunctionType 4 /Domain [0 1] /Range [0 1 0 1 0 1 0 1] /Length {} >>\nstream\n{function}\nendstream", function.len()),
            ];
            let drawn = render_pdf_page(&pdf_of(&objects), 0, 72.0).unwrap();
            let at = (50 * drawn.width as usize + 100) * 4;
            let got = &drawn.rgba8[at..at + 4];
            assert_eq!(got[3], 255, "{space} {function}: {got:?}");
            if let Some(want) = want {
                assert!(
                    got[..3].iter().zip(want).all(|(g, w)| g.abs_diff(w) <= 2),
                    "{space} {function}: {got:?}"
                );
            }
        }
    }

    /// A soft mask whose group names no colour space masks all the same,
    /// as one written by Chrome does.
    #[test]
    fn a_soft_mask_without_a_colour_space_is_kept() {
        let page = "/M gs 1 0 0 rg 0 0 200 100 re f";
        // White on the left half only: that half shows.
        let mask = "1 1 1 rg 0 0 100 100 re f";
        // However the group is written: with its kind and without, spelt
        // out in the form or somewhere else in the file, and with a form
        // field's border colour (`/BC`) beside it.
        for group in [
            "<</Type /Group\n/S /Transparency\n/I true>>",
            "<</S /Transparency>>",
            "6 0 R",
        ] {
            let objects = [
                "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
                "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 100] /Contents 4 0 R /Resources << /ExtGState << /M << /SMask << /Type /Mask /S /Luminosity /G 5 0 R >> >> >> >> >>".to_string(),
                format!("<< /Length {} >>\nstream\n{page}\nendstream", page.len()),
                format!(
                    "<< /Type /XObject /Subtype /Form /BBox [0 0 200 100] /Group {group} /Length {} >>\nstream\n{mask}\nendstream",
                    mask.len()
                ),
                "<< /S /Transparency /MK << /BC [0 0 0] >> >>".to_string(),
            ];
            let drawn = render_pdf_page(&pdf_of(&objects), 0, 72.0).unwrap();
            let at = |x: usize| drawn.rgba8[(50 * drawn.width as usize + x) * 4 + 3];
            assert!(
                at(50) > 250 && at(150) < 5,
                "{group}: {} {}",
                at(50),
                at(150)
            );
        }
    }

    /// A PDF written by hand: one page, 200 × 100 points, a red square
    /// from (20, 20) to (70, 70) in PDF's own upward coordinates, and a
    /// line of Helvetica the file does not carry.
    fn one_page() -> Vec<u8> {
        let content = b"1 0 0 rg 20 20 50 50 re f BT /F1 24 Tf 100 40 Td (Hi) Tj ET";
        let objects = [
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 100] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>".to_string(),
            format!("<< /Length {} >>\nstream\n{}\nendstream", content.len(), String::from_utf8_lossy(content)),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string(),
        ];
        pdf_of(&objects)
    }

    /// Objects numbered from 1 in order, the first the catalog, written
    /// out as a PDF with its cross-reference table.
    fn pdf_of(objects: &[String]) -> Vec<u8> {
        let mut out = b"%PDF-1.4\n".to_vec();
        let mut offsets = Vec::new();
        for (i, o) in objects.iter().enumerate() {
            offsets.push(out.len());
            out.extend_from_slice(format!("{} 0 obj\n{}\nendobj\n", i + 1, o).as_bytes());
        }
        let xref = out.len();
        out.extend_from_slice(
            format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes(),
        );
        for o in offsets {
            out.extend_from_slice(format!("{o:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
                objects.len() + 1
            )
            .as_bytes(),
        );
        out
    }

    /// A gradient or a tile fades with what paints it (`ca`, and `CA` for a
    /// line), however the two were said, and does not once it is said to be
    /// solid again.
    #[test]
    fn a_gradient_fades_with_what_paints_it() {
        let drawn = |body: &str| {
            let form = |more: &str, body: &str| {
                format!(
                    "<< {more} /Length {} >>\nstream\n{body}\nendstream",
                    body.len()
                )
            };
            let objects = [
                "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
                "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 60 40] /Contents 4 0 R /Resources << \
                 /ExtGState << /H << /ca 0.5 >> /L << /CA 0.5 >> /F << /ca 1 /CA 1 >> >> \
                 /Pattern << /G 5 0 R /T 6 0 R >> /XObject << /S 7 0 R >> >> >>"
                    .to_string(),
                form("", body),
                "<< /PatternType 2 /Shading << /ShadingType 2 /ColorSpace /DeviceRGB \
                 /Coords [0 0 60 0] /Extend [true true] /Function << /FunctionType 2 \
                 /Domain [0 1] /C0 [1 0 0] /C1 [1 0 0] /N 1 >> >> >>"
                    .to_string(),
                form(
                    "/Type /Pattern /PatternType 1 /PaintType 1 /TilingType 1 /BBox [0 0 10 10] \
                     /XStep 10 /YStep 10 /Resources << >>",
                    "1 0 0 rg 0 0 10 10 re f 0 0 10 10 re f",
                ),
                // A stencil, all of it painted.
                form(
                    "/Type /XObject /Subtype /Image /Width 8 /Height 1 /ImageMask true \
                     /BitsPerComponent 1 /Decode [1 0] /Filter /ASCIIHexDecode",
                    "FF>",
                ),
            ];
            let page = render_pdf_page(&pdf_of(&objects), 0, 72.0).unwrap();
            let at = ((20 * page.width + 30) * 4) as usize;
            let p = &page.rgba8[at..at + 4];
            // Over white, however the page keeps what is clear.
            let a = p[3] as f32 / 255.0;
            (p[1] as f32 * a + 255.0 * (1.0 - a)).round() as i32
        };
        let fill = "10 10 40 20 re f";
        let line = "20 w 0 20 m 60 20 l S";
        for name in ["/G", "/T"] {
            let half = |green: i32| assert!((green - 128).abs() < 4, "{name} {green}");
            half(drawn(&format!("/H gs /Pattern cs {name} scn {fill}")));
            half(drawn(&format!("/Pattern cs {name} scn /H gs {fill}")));
            half(drawn(&format!("/Pattern CS {name} SCN /L gs {line}")));
            let whole = |body: String| assert!(drawn(&body) < 3, "{name}");
            whole(format!("/Pattern cs {name} scn /H gs /F gs {fill}"));
            whole(format!("/Pattern cs {name} scn q /H gs Q {fill}"));
            whole(format!("/Pattern CS {name} SCN /H gs {line}"));
            let stencil = "q 60 0 0 40 0 0 cm /S Do Q";
            half(drawn(&format!("/Pattern cs {name} scn /H gs {stencil}")));
            half(drawn(&format!("1 0 0 rg /H gs {stencil}")));
            whole(format!("1 0 0 rg {stencil}"));
            // One after the other, each as it was painted.
            half(drawn(&format!(
                "/Pattern cs {name} scn /H gs {fill} /F gs 0 0 5 5 re f"
            )));
        }
    }

    /// A stamp whose picture is drawn away from the origin at another size
    /// lands in its rectangle; a highlight that multiplies inside a plain
    /// transparency group leaves the words under it to be read, and one
    /// inside an isolated group covers them, as it says; and `sh` paints no
    /// background round its shading.
    #[test]
    fn a_stamp_lands_in_its_box_and_a_highlight_lets_the_words_through() {
        let form = |more: &str, body: &str| {
            format!(
                "<< /Type /XObject /Subtype /Form {more} /Length {} >>\nstream\n{body}\nendstream",
                body.len()
            )
        };
        let content = "0 g 10 60 80 10 re f 100 0 100 50 re W n /S sh";
        let page = |group: &str| {
            pdf_of(&[
                "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
                "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 100] /Contents 4 0 R /Annots [5 0 R 6 0 R] /Resources << /Shading << /S << /ShadingType 2 /ColorSpace /DeviceRGB /Background [0 1 0] /Coords [150 0 200 0] /Function << /FunctionType 2 /Domain [0 1] /C0 [0 0 1] /C1 [0 0 1] /N 1 >> >> >> >> >>".to_string(),
                format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()),
                "<< /Type /Annot /Subtype /Highlight /Rect [10 50 90 80] /F 4 /AP << /N 7 0 R >> >>".to_string(),
                "<< /Type /Annot /Subtype /Stamp /Rect [120 60 180 90] /F 4 /AP << /N 8 0 R >> >>".to_string(),
                form(
                    &format!("/BBox [10 50 90 80] {group} /Resources << /ExtGState << /G << /BM /Multiply >> >> >>"),
                    "/G gs 1 1 0 rg 10 50 80 30 re f",
                ),
                form("/BBox [400 200 430 215]", "1 0 0 rg 400 200 30 15 re f"),
            ])
        };
        let plain = render_pdf_page(&page("/Group << /S /Transparency >>"), 0, 72.0).unwrap();
        let at = |p: &Page, x: usize, y: usize| {
            let i = ((99 - y) * p.width as usize + x) * 4;
            [0, 1, 2, 3].map(|c| p.rgba8[i + c])
        };
        assert_eq!(at(&plain, 122, 62), [255, 0, 0, 255], "the stamp's corner");
        assert_eq!(at(&plain, 178, 88), [255, 0, 0, 255], "and the other");
        assert_eq!(at(&plain, 116, 62)[3], 0, "and nothing beside it");
        assert_eq!(at(&plain, 50, 55), [255, 255, 0, 255], "the highlight");
        assert_eq!(at(&plain, 50, 65), [0, 0, 0, 255], "and the words in it");
        assert_eq!(at(&plain, 120, 20)[3], 0, "no background round the shading");
        assert_eq!(at(&plain, 170, 20), [0, 0, 255, 255], "which is there");
        let apart =
            render_pdf_page(&page("/Group << /S /Transparency /I true >>"), 0, 72.0).unwrap();
        assert_eq!(
            at(&apart, 50, 65),
            [255, 255, 0, 255],
            "isolated, it covers"
        );
    }

    /// Words in a soft mask with no fonts of its own are set in the
    /// page's, and said; a mask that sets none leaves the page's unused
    /// fonts unsaid.
    #[test]
    fn a_soft_masks_words_in_the_pages_font_are_said() {
        let page = |mask: &str| {
            let content = "/G gs 0 0 200 100 re f";
            pdf_of(&[
                "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
                "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 100] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> /ExtGState << /G << /SMask << /Type /Mask /S /Luminosity /G 6 0 R >> >> >> >> >>".to_string(),
                format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()),
                "<< /Type /Font /Subtype /TrueType /BaseFont /Calibri >>".to_string(),
                format!("<< /Type /XObject /Subtype /Form /Group << /S /Transparency /CS /DeviceGray >> /BBox [0 0 200 100] /Length {} >>\nstream\n{mask}\nendstream", mask.len()),
            ])
        };
        let said = |mask: &str| {
            render_pdf_page(&page(mask), 0, 72.0)
                .unwrap()
                .missing_fonts
                .iter()
                .any(|(n, _)| n.contains("Calibri"))
        };
        assert!(
            said("1 g BT /F1 24 Tf 20 40 Td (Hi) Tj ET"),
            "drawn, and said"
        );
        assert!(!said("1 g 0 0 100 100 re f"), "no words, nothing to say");
    }

    /// An annotation for print only (NoView) is not drawn into the
    /// picture; one for the screen still is.
    #[test]
    fn annotations_for_print_only_are_left_out() {
        let page = |flags: u32| {
            let content = "0.9 g 0 0 100 100 re f";
            let shown = "0 0.6 0 rg 0 0 50 50 re f";
            let objects = [
                "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
                "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Contents 4 0 R /Annots [5 0 R] >>".to_string(),
                format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()),
                format!("<< /Type /Annot /Subtype /Square /Rect [25 25 75 75] /F {flags} /AP << /N 6 0 R >> >>"),
                format!("<< /Type /XObject /Subtype /Form /BBox [0 0 50 50] /Length {} >>\nstream\n{shown}\nendstream", shown.len()),
            ];
            let drawn = render_pdf_page(&pdf_of(&objects), 0, 72.0).unwrap();
            let at = ((50 * drawn.width + 50) * 4) as usize;
            drawn.rgba8[at..at + 3].to_vec()
        };
        let green = page(4);
        assert!(green[1] > 140 && green[0] < 40, "for the screen: {green:?}");
        let grey = page(32);
        assert!(
            grey.iter().all(|&c| (220..=240).contains(&c)),
            "print only: {grey:?}"
        );
    }

    /// A form drawing itself (a damaged file's way), with no resources of
    /// its own, is drawn as far as the renderer goes; drawing itself
    /// twice, it is refused, as it would never finish.
    #[test]
    fn a_form_drawing_itself_is_drawn_once_and_refused_twice() {
        let page = |times: usize| {
            let draw = format!("1 0 0 rg 10 10 20 20 re f {}", "/X Do ".repeat(times));
            let objects = [
                "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
                "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Contents 4 0 R /Resources << /XObject << /X 5 0 R >> >> >>".to_string(),
                "<< /Length 6 >>\nstream\n/X Do \nendstream".to_string(),
                format!("<< /Type /XObject /Subtype /Form /BBox [0 0 100 100] /Length {} >>\nstream\n{draw}\nendstream", draw.len()),
            ];
            pdf_of(&objects)
        };
        assert!(
            render_pdf_page(&page(1), 0, 72.0).is_ok(),
            "drawn as far as it goes"
        );
        let started = std::time::Instant::now();
        assert!(
            render_pdf_page(&page(2), 0, 72.0).is_err(),
            "twice over, refused"
        );
        assert!(started.elapsed().as_secs() < 5, "{:?}", started.elapsed());
    }

    /// A page of forms each drawing the next eight times over is refused
    /// at once rather than drawn for ever; a form drawn a few times, its
    /// own form inside, still draws.
    #[test]
    fn forms_fanned_out_are_refused() {
        let spelt_page = |depth: usize, times: usize, spelt: &str| {
            let mut objects = vec![
                "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
                "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Contents 4 0 R /Resources << /XObject << /X 5 0 R >> >> >>".to_string(),
            ];
            let draw = |times: usize| spelt.repeat(times);
            let c = draw(1);
            objects.push(format!("<< /Length {} >>\nstream\n{c}\nendstream", c.len()));
            for level in 0..depth {
                let n = objects.len() + 1;
                let (c, res) = if level + 1 < depth {
                    (
                        draw(times),
                        format!("/Resources << /XObject << /X {} 0 R >> >>", n + 1),
                    )
                } else {
                    ("1 0 0 rg 10 10 20 20 re f".to_string(), String::new())
                };
                objects.push(format!(
                    "<< /Type /XObject /Subtype /Form /BBox [0 0 100 100] {res} /Length {} >>\nstream\n{c}\nendstream",
                    c.len()
                ));
            }
            pdf_of(&objects)
        };
        let page = |depth: usize, times: usize| spelt_page(depth, times, "/X Do ");
        // However the draw is spelt, it reads as the renderer reads it: a
        // name written with `#58`, a comment or a NUL before `Do` slipped
        // past a count of its own.
        for spelt in ["/X Do ", "/#58 Do ", "/X%c\nDo ", "/X\0Do "] {
            let started = std::time::Instant::now();
            let refused = render_pdf_page(&spelt_page(12, 8, spelt), 0, 72.0);
            assert!(
                refused.is_err_and(|e| e.0.contains("too many times")),
                "{spelt:?}"
            );
            assert!(
                started.elapsed().as_secs() < 5,
                "{spelt:?}: {:?}",
                started.elapsed()
            );
        }
        // Forty forms each drawing the next once is deep, not much.
        assert!(
            render_pdf_page(&page(40, 1), 0, 72.0).is_ok(),
            "a deep chain is drawn"
        );
        // Seventy deep is drawn as far as the renderer draws it.
        assert!(
            render_pdf_page(&page(70, 1), 0, 72.0).is_ok(),
            "and a deeper one as far as it goes"
        );
        let drawn = render_pdf_page(&page(3, 3), 0, 72.0).unwrap();
        let at = ((100 - 20) * drawn.width as usize + 20) * 4;
        assert!(
            drawn.rgba8[at] > 200 && drawn.rgba8[at + 1] < 60,
            "{:?}",
            &drawn.rgba8[at..at + 4]
        );
    }

    /// A TrueType font flagged symbolic that says what its codes stand for is
    /// read by that, and one that does not by the codes.
    #[test]
    fn a_symbolic_fonts_encoding_is_read() {
        const FONT: &[u8] = include_bytes!("../../../app/public/fonts/DejaVuSans.ttf");
        let hex: String = FONT.iter().map(|b| format!("{b:02x}")).collect();
        let drawn = |flags: u32, encoding: &str, text: &str| {
            let content = format!("BT /F1 60 Tf 10 20 Td ({text}) Tj ET");
            let objects = [
                "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
                "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>".to_string(),
                format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()),
                format!("<< /Type /Font /Subtype /TrueType /BaseFont /ABCDEF+Some {encoding} /FontDescriptor 6 0 R >>"),
                format!("<< /Type /FontDescriptor /FontName /ABCDEF+Some /Flags {flags} /FontBBox [0 0 1000 1000] /ItalicAngle 0 /Ascent 800 /Descent -200 /CapHeight 700 /StemV 80 /FontFile2 7 0 R >>"),
                format!("<< /Length {} /Filter /ASCIIHexDecode >>\nstream\n{hex}>\nendstream", hex.len() + 1),
            ];
            render_pdf_page(&pdf_of(&objects), 0, 72.0).unwrap().rgba8
        };
        let to_b = "/Encoding << /Type /Encoding /Differences [65 /B] >>";
        let b = drawn(32, "", "B");
        assert_ne!(b, drawn(32, "", "A"));
        assert!(drawn(4, to_b, "A") == b, "by its encoding");
        assert!(drawn(4, "", "B") == b, "by its codes, with none");
        // Said to be the standard one, it says nothing (E9 is there an O with
        // a stroke, and to this font's own table a capital E with an accent).
        let e9 = |encoding: &str| drawn(4, encoding, "\\351");
        assert!(e9("/Encoding /StandardEncoding") == e9(""));
        assert!(e9("/Encoding /WinAnsiEncoding") != e9(""));
        let unknown = "/Encoding << /Type /Encoding /Differences [66 /nosuchglyph] >>";
        assert!(drawn(4, unknown, "B") == b, "and for a name it has not");
    }

    /// Fonts the file names and does not carry are said, the fourteen
    /// every reader has are not, and Chinese, Japanese and Korean ones
    /// are told apart — whatever their names say about sans or serif,
    /// which sends the renderer to a standard face without asking.
    #[test]
    fn fonts_the_file_does_not_carry_are_said() {
        let content = b"BT /F1 12 Tf 10 10 Td (a) Tj /F2 12 Tf <0001> Tj /F3 12 Tf (b) Tj ET";
        let objects = [
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 100] /Contents 4 0 R /Resources << /Font << /F1 5 0 R /F2 6 0 R /F3 9 0 R >> >> >>".to_string(),
            format!("<< /Length {} >>\nstream\n{}\nendstream", content.len(), String::from_utf8_lossy(content)),
            "<< /Type /Font /Subtype /TrueType /BaseFont /Calibri /FirstChar 32 /LastChar 126 /FontDescriptor 8 0 R >>".to_string(),
            "<< /Type /Font /Subtype /Type0 /BaseFont /NotoSansCJKjp-Regular /Encoding /Identity-H /DescendantFonts [7 0 R] >>".to_string(),
            "<< /Type /Font /Subtype /CIDFontType0 /BaseFont /NotoSansCJKjp-Regular /CIDSystemInfo << /Registry (Adobe) /Ordering (Japan1) /Supplement 6 >> /FontDescriptor 8 0 R >>".to_string(),
            "<< /Type /FontDescriptor /FontName /Calibri /Flags 32 /FontBBox [0 0 1000 1000] /ItalicAngle 0 /Ascent 800 /Descent -200 /CapHeight 700 /StemV 80 >>".to_string(),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica-Bold >>".to_string(),
        ];
        let page = render_pdf_page(&pdf_of(&objects), 0, 72.0).unwrap();
        let mut said = page.missing_fonts.clone();
        said.sort();
        assert_eq!(
            said,
            vec![
                ("Calibri".to_string(), false),
                ("NotoSansCJKjp-Regular".to_string(), true)
            ]
        );
    }

    /// A Japanese font not carried is said wherever the page uses it —
    /// in a filled-in field's appearance, a tiling pattern, a Type 3
    /// glyph — and one ordered by glyph number and named for Japanese is
    /// said to be left out, not drawn in a stand-in face.
    /// The fonts a page sets text in are read off its content, so one
    /// listed in a shared dictionary and set in on no page is not said.
    #[test]
    fn the_fonts_a_page_sets_text_in_are_read_off_it() {
        let plain = |_: DrawnBy, _: &[u8]| false;
        let used = fonts_set_in(
            Some(b"q BT /F1 12 Tf (a) Tj ET BT/F2 9 Tf[(b)]TJ ET Q /Sh0 sh"),
            plain,
        )
        .unwrap();
        assert!(used.contains(&b"F1"[..]) && used.contains(&b"F2"[..]));
        assert!(!used.contains(&b"Sh0"[..]));
        // Words in strings are the text's, a comment is passed over, a
        // name's escape is read, and a picture drawn changes nothing.
        let used = fonts_set_in(
            Some(
                b"BT /F1 9 Tf (Up 5%) Tj (Do it \\) gs) Tj <446f> Tj ET % /F9 9 Tf\n\
                  BT /F#202 9 Tf (No. #7) Tj ET /Im0 Do",
            ),
            plain,
        )
        .unwrap();
        let mut said: Vec<_> = used.into_iter().collect();
        said.sort();
        assert_eq!(said, vec![b"F 2".to_vec(), b"F1".to_vec()]);
        // Ruled out nothing where a form or a state drawn could set text.
        let forms = |by: DrawnBy, name: &[u8]| by == DrawnBy::XObject && name == b"Fm0";
        assert!(fonts_set_in(Some(b"/Fm0 Do"), forms).is_none());
        assert!(fonts_set_in(Some(b"/Im0 Do"), forms).is_some());
        assert!(fonts_set_in(Some(b"BI ID \x00\x01"), plain).is_none());
        assert!(fonts_set_in(Some(b"0 0 10 10 re f"), plain)
            .unwrap()
            .is_empty());
        assert!(fonts_set_in(None, plain).is_none());
    }

    #[test]
    fn fonts_not_carried_are_said_from_annotations_patterns_and_type3() {
        let japanese = |n: usize, ordering: &str| {
            [
                format!("<< /Type /Font /Subtype /Type0 /BaseFont /JpFont{n} /Encoding /UniJIS-UCS2-H /DescendantFonts [{} 0 R] >>", n + 1),
                format!("<< /Type /Font /Subtype /CIDFontType0 /BaseFont /JpFont{n} /CIDSystemInfo << /Registry (Adobe) /Ordering ({ordering}) /Supplement 0 >> /FontDescriptor 20 0 R >>"),
            ]
        };
        let draw = b"BT /F 12 Tf 10 10 Td <3042> Tj ET";
        let stream = |res: &str| {
            format!(
                "<< /Type /XObject /Subtype /Form /BBox [0 0 100 20] /Resources << {res} >> /Length {} >>\nstream\n{}\nendstream",
                draw.len(),
                String::from_utf8_lossy(draw)
            )
        };
        let mut objects = vec![
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 100] /Contents 4 0 R /Annots [5 0 R] /Resources << /Pattern << /P 6 0 R >> /Font << /T3 7 0 R /N 8 0 R >> >> >>".to_string(),
            // The page sets text in both of its own fonts (a font it
            // lists and sets nothing in is not said).
            {
                let page = "BT /T3 12 Tf 10 10 Td (a) Tj ET BT /N 12 Tf 10 30 Td (a) Tj ET";
                format!("<< /Length {} >>\nstream\n{page}\nendstream", page.len())
            },
            "<< /Type /Annot /Subtype /Widget /Rect [0 0 100 20] /AP << /N 10 0 R >> >>".to_string(),
            format!(
                "<< /PatternType 1 /PaintType 1 /TilingType 1 /BBox [0 0 10 10] /XStep 10 /YStep 10 /Resources << /Font << /F 12 0 R >> >> /Length {} >>\nstream\n{}\nendstream",
                draw.len(),
                String::from_utf8_lossy(draw)
            ),
            "<< /Type /Font /Subtype /Type3 /FontBBox [0 0 10 10] /FontMatrix [0.001 0 0 0.001 0 0] /CharProcs << >> /Encoding << /Differences [] >> /FirstChar 0 /LastChar 0 /Widths [0] /Resources << /Font << /F 14 0 R >> >> >>".to_string(),
            "<< /Type /Font /Subtype /Type0 /BaseFont /NotoSansCJKjp-Regular /Encoding /Identity-H /DescendantFonts [9 0 R] >>".to_string(),
            "<< /Type /Font /Subtype /CIDFontType0 /BaseFont /NotoSansCJKjp-Regular /CIDSystemInfo << /Registry (Adobe) /Ordering (Identity) /Supplement 0 >> /FontDescriptor 20 0 R >>".to_string(),
            stream("/Font << /F 16 0 R >>"),
        ];
        for (n, ordering) in [(12, "Japan1"), (14, "Japan1"), (16, "Japan1")] {
            // Object n is the font, n + 1 its descendant.
            while objects.len() < n - 1 {
                objects.push("<< >>".to_string());
            }
            objects.extend(japanese(n, ordering));
        }
        while objects.len() < 19 {
            objects.push("<< >>".to_string());
        }
        objects.push("<< /Type /FontDescriptor /FontName /X /Flags 4 /FontBBox [0 0 1000 1000] /ItalicAngle 0 /Ascent 880 /Descent -120 /CapHeight 700 /StemV 80 >>".to_string());
        let page = render_pdf_page(&pdf_of(&objects), 0, 72.0).unwrap();
        let mut said = page.missing_fonts.clone();
        said.sort();
        for name in ["JpFont12", "JpFont14", "JpFont16", "NotoSansCJKjp-Regular"] {
            assert!(
                said.iter().any(|(n, left_out)| n == name && *left_out),
                "{name} is said to be left out: {said:?}"
            );
        }
    }

    /// A Latin face ordered by glyph number and not carried is drawn in a
    /// stand-in face, by what its letters map to, and is not said to be
    /// left out for want of a Chinese, Japanese or Korean face — nor is a
    /// Gothic that is a Latin face's name.
    #[test]
    fn latin_faces_ordered_by_number_are_not_said_left_out() {
        let content = b"BT /F1 12 Tf 10 10 Td <0001> Tj /F2 12 Tf <0001> Tj ET";
        let objects = [
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 100] /Contents 4 0 R /Resources << /Font << /F1 5 0 R /F2 7 0 R >> >> >>".to_string(),
            format!("<< /Length {} >>\nstream\n{}\nendstream", content.len(), String::from_utf8_lossy(content)),
            "<< /Type /Font /Subtype /Type0 /BaseFont /ArialMT /Encoding /Identity-H /DescendantFonts [6 0 R] >>".to_string(),
            "<< /Type /Font /Subtype /CIDFontType2 /BaseFont /ArialMT /CIDSystemInfo << /Registry (Adobe) /Ordering (Identity) /Supplement 0 >> /FontDescriptor 9 0 R >>".to_string(),
            "<< /Type /Font /Subtype /Type0 /BaseFont /FranklinGothic-Book /Encoding /Identity-H /DescendantFonts [8 0 R] >>".to_string(),
            "<< /Type /Font /Subtype /CIDFontType2 /BaseFont /FranklinGothic-Book /CIDSystemInfo << /Registry (Adobe) /Ordering (Identity) /Supplement 0 >> /FontDescriptor 9 0 R >>".to_string(),
            "<< /Type /FontDescriptor /FontName /X /Flags 32 /FontBBox [0 0 1000 1000] /ItalicAngle 0 /Ascent 800 /Descent -200 /CapHeight 700 /StemV 80 >>".to_string(),
        ];
        let page = render_pdf_page(&pdf_of(&objects), 0, 72.0).unwrap();
        assert!(
            page.missing_fonts.iter().all(|(_, left_out)| !left_out),
            "{:?}",
            page.missing_fonts
        );
    }

    /// Forms naming the next form many times over are each looked in
    /// once: five forms each naming the next sixty-four times held the
    /// page two minutes as the fonts were looked for.
    #[test]
    fn forms_named_many_times_are_looked_in_once() {
        let names = |to: usize| {
            (0..64)
                .map(|i| format!("/X{i} {to} 0 R"))
                .collect::<Vec<_>>()
                .join(" ")
        };
        let mut objects = vec![
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
            format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Contents 4 0 R /Resources << /XObject << {} >> >> >>", names(5)),
            "<< /Length 0 >>\nstream\n\nendstream".to_string(),
        ];
        for i in 0..5 {
            let next = if i + 1 < 5 {
                names(6 + i)
            } else {
                String::new()
            };
            objects.push(format!("<< /Type /XObject /Subtype /Form /BBox [0 0 10 10] /Resources << /XObject << {next} >> /Font << /G1 10 0 R >> >> /Length 0 >>\nstream\n\nendstream"));
        }
        objects.push("<< /Type /Font /Subtype /TrueType /BaseFont /Gill >>".to_string());
        let started = std::time::Instant::now();
        let page = render_pdf_page(&pdf_of(&objects), 0, 72.0).unwrap();
        assert!(
            started.elapsed().as_secs_f32() < 2.0,
            "{:?}",
            started.elapsed()
        );
        assert_eq!(page.missing_fonts, vec![("Gill".to_string(), false)]);
    }

    /// A form met deep first and then nearer the page is walked from
    /// there: kept from wherever it was met first, a font two forms
    /// further down was said or not by the order of the page's names.
    #[test]
    fn a_form_met_again_nearer_the_page_is_walked_from_there() {
        // The reader keeps a dictionary's names in the order of their
        // hashes, so each pair of names is tried both ways round.
        let pairs = [("XA", "XD"), ("A", "D"), ("P", "Q"), ("Fm0", "Fm1")];
        for page_forms in pairs.iter().flat_map(|(a, b)| {
            [
                format!("/{a} 5 0 R /{b} 8 0 R"),
                format!("/{b} 5 0 R /{a} 8 0 R"),
            ]
        }) {
            let form = |inner: &str, fonts: &str| {
                format!("<< /Type /XObject /Subtype /Form /BBox [0 0 10 10] /Resources << /XObject << {inner} >> /Font << {fonts} >> >> /Length 0 >>\nstream\n\nendstream")
            };
            let objects = [
                "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
                "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
                format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Contents 4 0 R /Resources << /XObject << {page_forms} >> >> >>"),
                "<< /Length 0 >>\nstream\n\nendstream".to_string(),
                form("/X 6 0 R", ""),
                form("/X 7 0 R", ""),
                form("/X 8 0 R", ""),
                form("/X 9 0 R", ""),
                form("", "/F 10 0 R"),
                "<< /Type /Font /Subtype /TrueType /BaseFont /Calibri >>".to_string(),
            ];
            let page = render_pdf_page(&pdf_of(&objects), 0, 72.0).unwrap();
            assert_eq!(
                page.missing_fonts,
                vec![("Calibri".to_string(), false)],
                "{page_forms}"
            );
        }
    }

    #[test]
    fn a_page_is_drawn_at_the_resolution_asked() {
        let pdf = one_page();
        assert!(is_pdf(&pdf));
        assert_eq!(pdf_page_sizes(&pdf).unwrap(), vec![(200.0, 100.0)]);
        let img = render_pdf_page(&pdf, 0, 144.0).unwrap();
        assert_eq!((img.width, img.height), (400, 200));
        let px = |x: u32, y: u32| {
            &img.rgba8[((y * img.width + x) * 4) as usize..((y * img.width + x) * 4 + 4) as usize]
        };
        // The square, the right way up: PDF counts up from the bottom.
        assert_eq!(px(90, 200 - 90), &[255, 0, 0, 255]);
        // Clear where the page draws nothing.
        assert_eq!(px(10, 10)[3], 0);
    }

    /// A page thinner than a pixel at the resolution asked for comes
    /// back one pixel across, as the window says, rather than none.
    #[test]
    fn a_page_thinner_than_a_pixel_is_one_pixel_across() {
        // 200 × 100 points at 0.5 dpi: 1.39 × 0.69 pixels.
        let img = render_pdf_page(&one_page(), 0, 0.5).unwrap();
        assert_eq!((img.width, img.height), (1, 1));
        assert_eq!(img.rgba8.len(), 4);
    }

    #[test]
    fn a_standard_font_the_file_does_not_carry_still_draws() {
        let img = render_pdf_page(&one_page(), 0, 72.0).unwrap();
        // "Hi" at (100, 40) up from the bottom, 24 points: some ink there.
        let mut inked = 0;
        for y in 40..60 {
            for x in 100..130 {
                if img.rgba8[((y * img.width + x) * 4 + 3) as usize] > 128 {
                    inked += 1;
                }
            }
        }
        assert!(inked > 20, "the letters are drawn: {inked} pixels");
    }

    #[test]
    fn the_engines_own_pdf_comes_back_as_its_page() {
        // A page the engine wrote — a blue box on clear, 100 × 50 at 72
        // dpi — read back at its own size: the box where it was put.
        use chitrakar_color::LinearRgba;
        let blue = LinearRgba {
            r: 0.0,
            g: 0.0,
            b: 1.0,
            a: 1.0,
        };
        let pixels: Vec<LinearRgba> = (0..100 * 50)
            .map(|i| {
                let (x, y) = (i % 100, i / 100);
                if (10..50).contains(&x) && (10..30).contains(&y) {
                    blue
                } else {
                    LinearRgba::TRANSPARENT
                }
            })
            .collect();
        let bytes = chitrakar_codecs::export_pdf(&pixels, 100, 50, 72.0, None).unwrap();
        assert_eq!(pdf_page_sizes(&bytes).unwrap(), vec![(100.0, 50.0)]);
        let img = render_pdf_page(&bytes, 0, 72.0).unwrap();
        assert_eq!((img.width, img.height), (100, 50));
        let at = |x: u32, y: u32| {
            &img.rgba8[((y * 100 + x) * 4) as usize..((y * 100 + x) * 4 + 4) as usize]
        };
        assert_eq!(
            at(30, 20),
            &[0, 0, 255, 255],
            "the box, where the engine put it"
        );
        // The pixel export lays the page on white (a printed page is
        // paper), so where it put nothing reads back as white.
        assert_eq!(
            at(80, 40),
            &[255, 255, 255, 255],
            "and the page's white where it put nothing"
        );
    }

    /// A shape filled with a gradient of no length is its first colour in
    /// the PDF, as on the page: written as a shading whose two ends were
    /// one point, most readers painted nothing, this one included.
    #[test]
    fn a_gradient_of_no_length_fills_its_shape() {
        use chitrakar_doc::{
            Command, Document, Gradient, GradientStop, Node, NodeKind, VectorShape,
        };
        let c = |r: f32, b: f32| chitrakar_color::AuthoredColor::Srgb {
            r,
            g: 0.0,
            b,
            a: 1.0,
        };
        let mut doc = Document::new(100, 60, chitrakar_color::ColorMode::Rgb);
        let root = doc.root();
        let mut n = Node::vector(
            "flat",
            VectorShape::Rect {
                width: 80.0,
                height: 40.0,
                radius: 0.0,
            },
        );
        n.transform = chitrakar_doc::Transform::translation(10.0, 10.0);
        if let NodeKind::Vector { gradient, .. } = &mut n.kind {
            *gradient = Some(Gradient::Linear {
                from: [0.5, 0.0],
                to: [0.5, 0.0],
                stops: vec![
                    GradientStop {
                        offset: 0.0,
                        color: c(1.0, 0.0),
                    },
                    GradientStop {
                        offset: 1.0,
                        color: c(0.0, 1.0),
                    },
                ],
                spread: Default::default(),
            });
        }
        doc.apply(Command::AddNode {
            parent: root,
            index: 0,
            node: Box::new(n),
        })
        .unwrap();
        // The page reads a line of no length as its first colour.
        let ours = [255u8, 0, 0];
        let bytes = chitrakar_codecs::export_pdf_document(&doc).unwrap();
        let page = render_pdf_page(&bytes, 0, 72.0).unwrap();
        let i = ((30 * page.width + 50) * 4) as usize;
        let got = &page.rgba8[i..i + 4];
        assert!(got[3] > 250, "the shape is in the PDF: {got:?}");
        assert!(
            (0..3).all(|k| (got[k] as i32 - ours[k] as i32).abs() <= 4),
            "and as the page has it: {got:?} against {ours:?}"
        );
    }

    /// A see-through line's arrowhead is as light where the line runs
    /// under it as off it: the page lays the line and its head down as
    /// one paint, and the PDF laid the head over the line, each faded,
    /// a dark stripe through every head.
    #[test]
    fn a_see_through_lines_head_is_one_paint_with_it() {
        use chitrakar_doc::{Command, Document, Node, NodeKind, VectorShape};
        for (alpha, opacity) in [(0.5, 1.0), (1.0, 0.5)] {
            let mut doc = Document::new(200, 100, chitrakar_color::ColorMode::Rgb);
            let root = doc.root();
            let mut n = Node::vector(
                "line",
                VectorShape::Path {
                    points: vec![[20.0, 50.0], [180.0, 50.0]],
                    closed: false,
                    smooth: false,
                    handles: Vec::new(),
                    subpaths: Vec::new(),
                },
            );
            n.opacity = opacity;
            if let NodeKind::Vector { fill, stroke, .. } = &mut n.kind {
                *fill = None;
                *stroke = Some(chitrakar_doc::Stroke {
                    color: chitrakar_color::AuthoredColor::Srgb {
                        r: 0.0,
                        g: 0.0,
                        b: 1.0,
                        a: alpha,
                    },
                    width: 6.0,
                    widths: Vec::new(),
                    cap: chitrakar_doc::StrokeCap::Butt,
                    join: chitrakar_doc::StrokeJoin::Miter,
                    dash: Vec::new(),
                    dash_offset: 0.0,
                    align: None,
                    start_marker: chitrakar_doc::Marker::None,
                    end_marker: chitrakar_doc::Marker::Arrow,
                    miter: None,
                    gradient: None,
                });
            }
            doc.apply(Command::AddNode {
                parent: root,
                index: 0,
                node: Box::new(n),
            })
            .unwrap();
            let bytes = chitrakar_codecs::export_pdf_document(&doc).unwrap();
            let page = render_pdf_page(&bytes, 0, 72.0).unwrap();
            let at = |x: u32, y: u32| {
                let i = ((y * page.width + x) * 4) as usize;
                [
                    page.rgba8[i],
                    page.rgba8[i + 1],
                    page.rgba8[i + 2],
                    page.rgba8[i + 3],
                ]
            };
            // The page is clear where nothing is drawn, so what the line
            // lets through is its alpha.
            let line = at(100, 50);
            let head = at(170, 50);
            let beside = at(170, 46);
            assert!(
                line[3] > 60 && line[3] < 160,
                "the line is see-through: {line:?}"
            );
            for (what, got) in [("over the line", head), ("beside it", beside)] {
                assert!(
                    (0..4).all(|c| (got[c] as i32 - line[c] as i32).abs() <= 4),
                    "the head {what} reads {got:?} where the line reads {line:?} \
                     (alpha {alpha}, opacity {opacity})"
                );
            }
        }
    }

    /// A live copy wearing a shadow of its own keeps it in the PDF when
    /// what it copies draws an effect too (an outline on a layer of the
    /// original): the copy's shadow was on the page and in the PNG and
    /// SVG, and not in the PDF.
    #[test]
    fn a_copys_own_shadow_reaches_the_pdf() {
        use chitrakar_doc::{Command, Document, Effect, Node, NodeKind, Transform, VectorShape};
        let srgb =
            |r: f32, g: f32, b: f32| chitrakar_color::AuthoredColor::Srgb { r, g, b, a: 1.0 };
        let mut doc = Document::new(300, 220, chitrakar_color::ColorMode::Rgb);
        let root = doc.root();
        let group = doc.peek_next_id();
        let mut g = Node::group("logo");
        g.transform = Transform::translation(20.0, 20.0);
        doc.apply(Command::AddNode {
            parent: root,
            index: 0,
            node: Box::new(g),
        })
        .unwrap();
        let mut disc = Node::vector("disc", VectorShape::Ellipse { rx: 30.0, ry: 30.0 });
        if let NodeKind::Vector { fill, .. } = &mut disc.kind {
            *fill = Some(srgb(0.9, 0.1, 0.1));
        }
        disc.effects = vec![Effect::Outline {
            width: 2.0,
            color: srgb(0.0, 0.0, 0.0),
            opacity: 1.0,
        }];
        doc.apply(Command::AddNode {
            parent: group,
            index: 0,
            node: Box::new(disc),
        })
        .unwrap();
        let mut c = Node::instance("copy", group);
        c.transform = Transform::translation(150.0, 60.0);
        c.effects = vec![Effect::DropShadow {
            dx: 8.0,
            dy: 4.0,
            blur: 0.0,
            color: srgb(0.1, 0.7, 0.2),
            opacity: 1.0,
            spread: 0.0,
        }];
        doc.apply(Command::AddNode {
            parent: root,
            index: 1,
            node: Box::new(c),
        })
        .unwrap();
        let bytes = chitrakar_codecs::export_pdf_document(&doc).unwrap();
        let page = render_pdf_page(&bytes, 0, 72.0).unwrap();
        let at = |x: u32, y: u32| {
            let i = ((y * page.width + x) * 4) as usize;
            [page.rgba8[i], page.rgba8[i + 1], page.rgba8[i + 2]]
        };
        // The shadow peeks out past the copy's disc, lower right.
        let shadow = at(188, 122);
        assert!(
            shadow[1] > 150 && shadow[0] < 80,
            "the copy's shadow: {shadow:?}"
        );
    }

    #[test]
    fn what_is_not_a_pdf_is_said_so() {
        assert!(pdf_page_sizes(b"hello").is_err());
        let ps = render_pdf_page(b"%!PS-Adobe-3.0 EPSF", 0, 72.0)
            .err()
            .unwrap()
            .to_string();
        assert!(ps.contains("PDF-compatible"), "{ps}");
        assert!(render_pdf_page(&one_page(), 3, 72.0).is_err());
    }

    /// A shape's mask, and all but one, is a clip in the file and not a picture
    /// of itself, where the page has it: on a layer moved, sized and turned.
    #[test]
    fn a_shapes_mask_is_a_clip_where_the_page_has_it() {
        use chitrakar_color::{AuthoredColor, ColorMode};
        use chitrakar_doc::{
            Command, Document, Mask, MaskKind, Node, NodeKind, Transform, VectorShape,
        };
        for invert in [false, true] {
            let mut doc = Document::new(200, 120, ColorMode::Rgb);
            let shape = VectorShape::Rect {
                width: 60.0,
                height: 30.0,
                radius: 0.0,
            };
            let mut node = Node::vector("r", shape);
            if let NodeKind::Vector { fill, .. } = &mut node.kind {
                *fill = Some(AuthoredColor::Srgb {
                    r: 0.0,
                    g: 0.0,
                    b: 0.0,
                    a: 1.0,
                });
            }
            node.transform = Transform {
                a: 1.9,
                b: 0.4,
                c: -0.4,
                d: 1.9,
                e: 40.0,
                f: 20.0,
            };
            node.mask = Some(Mask {
                kind: MaskKind::Vector {
                    shape: VectorShape::Ellipse { rx: 35.0, ry: 20.0 },
                    transform: Transform::translation(60.0, 30.0),
                },
                invert,
                feather: 0.0,
            });
            let parent = doc.root();
            doc.apply(Command::AddNode {
                parent,
                index: 0,
                node: Box::new(node),
            })
            .unwrap();
            let pdf = chitrakar_codecs::export_pdf_document(&doc).unwrap();
            assert!(!String::from_utf8_lossy(&pdf).contains("/SMask"));
            let page = render_pdf_page(&pdf, 0, 72.0).unwrap();
            let surface = chitrakar_render::render(&doc).unwrap();
            for y in (3..117).step_by(6) {
                for x in (3..197).step_by(6) {
                    let own = |dx: i32, dy: i32| {
                        let at = (y + dy) * 200 + x + dx;
                        (surface.pixels[at as usize].a * 255.0).round() as i32
                    };
                    // (Away from an edge, which each lays its own way.)
                    let here = own(0, 0);
                    let near = [(-2, 0), (2, 0), (0, -2), (0, 2)];
                    if near.iter().any(|(dx, dy)| own(*dx, *dy) != here) {
                        continue;
                    }
                    let file = page.rgba8[((y * 200 + x) * 4 + 3) as usize];
                    assert!(
                        (here - i32::from(file)).abs() < 3,
                        "{invert}: {here}, {file} at {x}, {y}"
                    );
                }
            }
        }
    }

    /// A pixel of the page as the screen shows it on white paper.
    fn on_paper(p: chitrakar_color::LinearRgba) -> [i32; 3] {
        let a = p.a.clamp(0.0, 1.0);
        [p.r, p.g, p.b].map(|v| {
            let own = chitrakar_color::linear_to_srgb((v / a.max(1e-6)).clamp(0.0, 1.0));
            ((own * a + 1.0 - a) * 255.0).round() as i32
        })
    }

    /// What is see-through is as dark in the file as on the page, which
    /// mixes in light where a reader mixes the colours as they are shown:
    /// a black shadow at 60 per cent was 151 for the page's 208.
    #[test]
    fn what_is_see_through_is_as_dark_as_on_the_page() {
        use chitrakar_color::{AuthoredColor, ColorMode};
        use chitrakar_doc::{
            Command, Document, Effect, Mask, MaskKind, Node, NodeId, NodeKind, VectorShape,
        };
        let c = |r: f32, g: f32, b: f32, a: f32| AuthoredColor::Srgb { r, g, b, a };
        let mut doc = Document::new(300, 200, ColorMode::Rgb);
        let add = |doc: &mut Document, mut node: Node, [x, y]: [f32; 2]| -> NodeId {
            (node.transform.e, node.transform.f) = (x, y);
            let id = doc.peek_next_id();
            let index = doc.children_of(doc.root()).unwrap().len();
            doc.apply(Command::AddNode {
                parent: doc.root(),
                index,
                node: Box::new(node),
            })
            .unwrap();
            id
        };
        let rect = |width: f32, height: f32, fill: AuthoredColor| {
            let shape = VectorShape::Rect {
                width,
                height,
                radius: 0.0,
            };
            let mut node = Node::vector("r", shape);
            if let NodeKind::Vector { fill: f, .. } = &mut node.kind {
                *f = Some(fill);
            }
            node
        };
        add(
            &mut doc,
            rect(300.0, 60.0, c(0.1, 0.3, 0.7, 1.0)),
            [0.0, 0.0],
        );
        // Half black over white, by its colour and by its layer's fade.
        add(
            &mut doc,
            rect(30.0, 30.0, c(0.0, 0.0, 0.0, 0.5)),
            [10.0, 80.0],
        );
        let faded = add(
            &mut doc,
            rect(30.0, 30.0, c(0.0, 0.0, 0.0, 1.0)),
            [50.0, 80.0],
        );
        // Half white over blue.
        add(
            &mut doc,
            rect(30.0, 30.0, c(1.0, 1.0, 1.0, 0.5)),
            [10.0, 10.0],
        );
        // A shadow, and a mask that fades across.
        let shadowed = add(
            &mut doc,
            rect(40.0, 30.0, c(1.0, 1.0, 1.0, 1.0)),
            [110.0, 80.0],
        );
        let masked = add(
            &mut doc,
            rect(100.0, 30.0, c(0.0, 0.0, 0.0, 1.0)),
            [180.0, 80.0],
        );
        let mut in_group = rect(30.0, 30.0, c(0.0, 0.0, 0.0, 0.5));
        in_group.transform.e = 10.0;
        let group = add(&mut doc, Node::group("g"), [0.0, 140.0]);
        doc.apply(Command::AddNode {
            parent: group,
            index: 0,
            node: Box::new(in_group),
        })
        .unwrap();
        for cmd in [
            Command::SetOpacity {
                id: faded,
                opacity: 0.5,
            },
            Command::SetEffects {
                id: shadowed,
                effects: vec![Effect::DropShadow {
                    dx: 20.0,
                    dy: 20.0,
                    blur: 0.0,
                    color: c(0.0, 0.0, 0.0, 1.0),
                    opacity: 0.6,
                    spread: 0.0,
                }],
            },
            Command::SetMask {
                id: masked,
                mask: Some(Box::new(Mask {
                    kind: MaskKind::Gradient {
                        radial: false,
                        from: [180.0, 95.0],
                        to: [280.0, 95.0],
                    },
                    invert: false,
                    feather: 0.0,
                })),
            },
        ] {
            doc.apply(cmd).unwrap();
        }
        let page = render_pdf_page(
            &chitrakar_codecs::export_pdf_document(&doc).unwrap(),
            0,
            72.0,
        )
        .unwrap();
        let surface = chitrakar_render::render(&doc).unwrap();
        let mut worst = Vec::new();
        for (what, x, y) in [
            ("half black", 25usize, 95usize),
            ("a faded layer", 65, 95),
            ("half white over blue", 25, 25),
            ("a shadow", 165, 115),
            ("a mask's quarter", 205, 95),
            ("a mask's middle", 230, 95),
            ("a mask's end", 265, 95),
            ("in a group", 25, 155),
        ] {
            let i = (y * page.width as usize + x) * 4;
            let file = [0, 1, 2].map(|k| {
                let a = i32::from(page.rgba8[i + 3]);
                (i32::from(page.rgba8[i + k]) * a + 255 * (255 - a)) / 255
            });
            let p = surface.pixels[y * 300 + x];
            let shown = on_paper(p);
            let off = (0..3).map(|k| (file[k] - shown[k]).abs()).max().unwrap();
            // (Over a colour no one share is right for red, green and blue.)
            if off > if what.ends_with("blue") { 12 } else { 8 } {
                worst.push(format!("{what}: {file:?} for the page's {shown:?}"));
            }
        }
        assert!(worst.is_empty(), "{}", worst.join("\n"));
        // And so is the last of very many, past as far as each is looked under.
        let mut doc = Document::new(400, 100, ColorMode::Rgb);
        for i in 0..400 {
            let at = [(i % 40) as f32 * 10.0, (i / 40) as f32 * 10.0];
            add(&mut doc, rect(8.0, 8.0, c(0.0, 0.0, 0.0, 0.5)), at);
        }
        let page = render_pdf_page(
            &chitrakar_codecs::export_pdf_document(&doc).unwrap(),
            0,
            72.0,
        )
        .unwrap();
        for (x, y) in [(4, 4), (394, 94)] {
            let i = (y * page.width as usize + x) * 4;
            let shown = 255 - i32::from(page.rgba8[i + 3]);
            assert!((shown - 128).abs() < 4, "{shown} at {x}, {y}");
        }
    }

    /// Nor any darker inside a group with a mask, a fade or both of its own,
    /// on what the group holds or through it on the page.
    #[test]
    fn what_is_see_through_in_a_group_is_as_dark_as_on_the_page() {
        use chitrakar_color::{AuthoredColor, ColorMode};
        use chitrakar_doc::{
            BlendMode, Command, Document, Effect, Mask, MaskKind, Node, NodeId, NodeKind,
            VectorShape,
        };
        let c = |r: f32, g: f32, b: f32, a: f32| AuthoredColor::Srgb { r, g, b, a };
        let black = c(0.0, 0.0, 0.0, 1.0);
        let rect = |[x, y, width, height]: [f32; 4], fill: AuthoredColor| {
            let shape = VectorShape::Rect {
                width,
                height,
                radius: 0.0,
            };
            let mut node = Node::vector("r", shape);
            (node.transform.e, node.transform.f) = (x, y);
            if let NodeKind::Vector { fill: f, .. } = &mut node.kind {
                *f = Some(fill);
            }
            node
        };
        let soft = |x: f32, y: f32| {
            Some(Box::new(Mask {
                kind: MaskKind::Gradient {
                    radial: false,
                    from: [x + 20.0, y],
                    to: [x + 60.0, y],
                },
                invert: false,
                feather: 0.0,
            }))
        };
        let mut doc = Document::new(480, 360, ColorMode::Rgb);
        let add = |doc: &mut Document, parent: NodeId, node: Node| -> NodeId {
            let id = doc.peek_next_id();
            let index = doc.children_of(parent).unwrap().len();
            doc.apply(Command::AddNode {
                parent,
                index,
                node: Box::new(node),
            })
            .unwrap();
            id
        };
        let root = doc.root();
        add(
            &mut doc,
            root,
            rect([0.0, 180.0, 480.0, 180.0], c(0.9, 0.7, 0.4, 1.0)),
        );
        let wraps = [
            "plain",
            "masked",
            "faded",
            "masked and faded",
            "blended in",
            "nested",
        ];
        let kinds = [
            "see-through",
            "faded",
            "on white",
            "masked",
            "a shadow",
            "a fade",
        ];
        for ground in 0..2 {
            for (j, wrap) in wraps.iter().enumerate() {
                for (i, kind) in kinds.iter().enumerate() {
                    let (x, y) = (i as f32 * 80.0, j as f32 * 30.0 + ground as f32 * 180.0);
                    let mut parent = add(&mut doc, root, Node::group(wrap));
                    let mut cmds = Vec::new();
                    if wrap.starts_with("masked") || *wrap == "nested" {
                        cmds.push(Command::SetMask {
                            id: parent,
                            mask: soft(x, y),
                        });
                    }
                    if wrap.contains("faded") || *wrap == "nested" {
                        cmds.push(Command::SetOpacity {
                            id: parent,
                            opacity: 0.6,
                        });
                    }
                    if *wrap == "blended in" {
                        let on = rect([x + 70.0, y, 5.0, 5.0], c(0.5, 0.5, 0.5, 1.0));
                        let id = add(&mut doc, parent, on);
                        cmds.push(Command::SetBlendMode {
                            id,
                            blend: BlendMode::Multiply,
                        });
                    }
                    if *wrap == "nested" {
                        parent = add(&mut doc, parent, Node::group("in"));
                        cmds.push(Command::SetOpacity {
                            id: parent,
                            opacity: 0.8,
                        });
                    }
                    let at = [x + 2.0, y + 2.0, 60.0, 20.0];
                    if matches!(*kind, "on white" | "a shadow") {
                        add(&mut doc, parent, rect(at, c(1.0, 1.0, 1.0, 1.0)));
                    }
                    let half = c(0.0, 0.0, 0.0, 0.5);
                    let see_through = matches!(*kind, "see-through" | "on white" | "masked");
                    let mut node = rect(at, if see_through { half } else { black.clone() });
                    if *kind == "a shadow" {
                        node = rect([x + 2.0, y + 2.0, 60.0, 5.0], black.clone());
                    }
                    let id = add(&mut doc, parent, node);
                    match *kind {
                        "faded" | "a fade" => cmds.push(Command::SetOpacity {
                            id,
                            opacity: if *kind == "faded" { 0.5 } else { 0.15 },
                        }),
                        "masked" => cmds.push(Command::SetMask {
                            id,
                            mask: soft(x, y),
                        }),
                        "a shadow" => cmds.push(Command::SetEffects {
                            id,
                            effects: vec![Effect::DropShadow {
                                dx: 0.0,
                                dy: 8.0,
                                blur: 0.0,
                                color: black.clone(),
                                opacity: 0.6,
                                spread: 0.0,
                            }],
                        }),
                        _ => {}
                    }
                    for cmd in cmds {
                        doc.apply(cmd).unwrap();
                    }
                }
            }
        }
        let page = render_pdf_page(
            &chitrakar_codecs::export_pdf_document(&doc).unwrap(),
            0,
            72.0,
        )
        .unwrap();
        let surface = chitrakar_render::render(&doc).unwrap();
        let mut worst = Vec::new();
        for ground in 0..2 {
            for (j, wrap) in wraps.iter().enumerate() {
                for (i, kind) in kinds.iter().enumerate() {
                    let mut most = (0, 0, [0; 3], [0; 3]);
                    for dx in [8, 25, 35, 45, 55] {
                        let (x, y) = (i * 80 + dx, j * 30 + ground * 180 + 12);
                        let i = (y * page.width as usize + x) * 4;
                        let file = [0, 1, 2].map(|k| {
                            let a = i32::from(page.rgba8[i + 3]);
                            (i32::from(page.rgba8[i + k]) * a + 255 * (255 - a)) / 255
                        });
                        let p = surface.pixels[y * 480 + x];
                        let shown = on_paper(p);
                        let off = (0..3).map(|k| (file[k] - shown[k]).abs()).max().unwrap();
                        if off > most.0 {
                            most = (off, dx, file, shown);
                        }
                    }
                    let (off, dx, file, shown) = most;
                    // (Over a colour no one share is right for all three.)
                    if off > [6, 12][ground] {
                        worst.push(format!(
                            "{off}: {kind}, {wrap}, ground {ground}, at {dx}: {file:?} for {shown:?}"
                        ));
                    }
                }
            }
        }
        assert!(worst.is_empty(), "{}", worst.join("\n"));
    }

    /// A line painted with a gradient is on paper as on the page: round shapes
    /// and boxes with it inside, across and outside, rules with no height,
    /// dashes, tapers, one that fades away.
    #[test]
    fn a_lines_gradient_is_the_pages_in_a_pdf() {
        let doc = chitrakar_doc::fixture::ramped_lines();
        let surface = chitrakar_render::render(&doc).unwrap();
        let ours: Vec<[i32; 3]> = surface.pixels.iter().map(|p| on_paper(*p)).collect();
        let flat = |rgba: &[u8]| -> Vec<[i32; 3]> {
            rgba.chunks_exact(4)
                .map(|p| {
                    let a = i32::from(p[3]);
                    [0, 1, 2].map(|k| (i32::from(p[k]) * a + 255 * (255 - a)) / 255)
                })
                .collect()
        };
        let pdf = chitrakar_codecs::export_pdf_document(&doc).unwrap();
        assert!(
            !pdf.windows(15).any(|w| w == b"/Subtype /Image"),
            "as a shading, not a picture"
        );
        let page = render_pdf_page(&pdf, 0, 72.0).unwrap();
        for (what, file) in [("PDF", flat(&page.rgba8))] {
            let mut worst = vec![(0.0f32, 0usize); 36];
            for (i, row) in (0..6).map(|i| (i, i * 80)) {
                for j in 0..6 {
                    let (mut sum, mut most) = (0.0f32, 0usize);
                    for y in row..row + 80 {
                        for x in j * 80..j * 80 + 80 {
                            let k = y * 480 + x;
                            let off = (0..3)
                                .map(|q| (ours[k][q] - file[k][q]).abs())
                                .max()
                                .unwrap();
                            sum += off as f32;
                            most += usize::from(off > 48);
                        }
                    }
                    worst[i * 6 + j] = (sum / 6400.0, most);
                }
            }
            for (k, (mean, most)) in worst.iter().enumerate() {
                assert!(
                    *mean < 3.0 && *most < 130,
                    "{what}: shape {}, line {}: {mean} on the whole, {most} far off",
                    k / 6,
                    k % 6
                );
            }
        }
    }
}
