//! An SVG's words kept as words.
//!
//! The reader hands a text over as the outlines it set it in, and that is
//! how every text came in: a caption in somebody else's drawing could not be
//! put right without setting it again. Where a text layer of ours comes out
//! as what the reader drew — the same box, the same ink — it comes in as
//! that layer instead. What ours cannot say (letters each placed by itself,
//! text on a path, an outline, a gradient, a face only the file carries)
//! stays the outlines it was.

use chitrakar_color::AuthoredColor;
use chitrakar_doc::{Node, NodeKind, StyleRun, TextAlign, TextSpec, Transform};
use chitrakar_render::text;
use usvg::TextSpan;

/// The mark put after each letter of words that are set apart, for the
/// reader not to join them (`letters_apart`).
pub(crate) const MARK: char = '\u{180b}';

/// How one stretch of a text is set, as a text layer says it.
#[derive(Clone, PartialEq)]
struct Look {
    font: String,
    bold: bool,
    italic: bool,
    size: f32,
    fill: AuthoredColor,
}

/// One chunk of a text: words set from a point.
struct Chunk {
    x: f32,
    y: f32,
    anchor: usvg::TextAnchor,
    words: String,
    /// The looks, each to the byte it goes on to.
    looks: Vec<(usize, Look)>,
    /// Tracking, in ems.
    spacing: f32,
    em: f32,
}

thread_local! {
    /// The faces registered and the family each file says it is of, and at
    /// which count of the faces they were read.
    static FACES: std::cell::RefCell<(u64, Vec<(String, String)>)> =
        const { std::cell::RefCell::new((u64::MAX, Vec::new())) };
}

/// The registered face for a family at a weight and lean, as a text layer
/// names it, with whether the layer is then bold and italic itself.
fn face_of(family: &str, weight: u16, leans: bool) -> Option<(String, bool, bool)> {
    if family.eq_ignore_ascii_case("DejaVu Sans") {
        return Some((String::new(), weight >= 600, leans));
    }
    FACES.with(|f| {
        let mut f = f.borrow_mut();
        let now = text::faces_changed();
        if f.0 != now {
            f.1 = text::registered()
                .into_iter()
                .map(|(name, bytes)| {
                    let family = text::family_of(bytes).unwrap_or_default();
                    (name, family)
                })
                .collect();
            f.0 = now;
        }
        let of = |stem: &str| stem.eq_ignore_ascii_case(family);
        let spoken = match weight {
            0..=150 => "Thin",
            151..=250 => "ExtraLight",
            251..=350 => "Light",
            451..=550 => "Medium",
            551..=650 => "SemiBold",
            751..=850 => "ExtraBold",
            851.. => "Black",
            _ => "Regular",
        };
        // One made for that weight, and else the plain one, bold or not.
        let made = f.1.iter().find(|(name, _)| {
            let (stem, bold, italic) = text::cut_of(name);
            !bold
                && !italic
                && stem
                    .strip_suffix(spoken)
                    .and_then(|s| s.strip_suffix([' ', '-', '_']))
                    .is_some_and(of)
        });
        if let Some((name, _)) = made {
            return Some((name.clone(), false, leans));
        }
        let ours = |bold: bool, italic: bool| {
            f.1.iter().find(|(name, said)| {
                let (stem, b, i) = text::cut_of(name);
                (b, i) == (bold, italic) && (of(name) || of(stem) || of(said) && b == bold)
            })
        };
        let heavy = weight >= 600;
        ours(false, false)
            .map(|(name, _)| (name.clone(), heavy, leans))
            .or_else(|| ours(heavy, leans).map(|(name, _)| (name.clone(), false, false)))
    })
}

fn look_of(span: &TextSpan, opacity: f32) -> Option<Look> {
    let fill = span.fill()?;
    let usvg::Paint::Color(c) = fill.paint() else {
        return None;
    };
    let deco = span.decoration();
    let plain = span.stroke().is_none()
        && span.is_visible()
        && !span.small_caps()
        && span.text_length().is_none()
        && span.word_spacing() == 0.0
        && span.baseline_shift().is_empty()
        && deco.underline().is_none()
        && deco.overline().is_none()
        && deco.line_through().is_none();
    if !plain {
        return None;
    }
    let font = span.font();
    let leans = font.style() != usvg::FontStyle::Normal;
    let named = font.families().iter().find_map(|f| match f {
        usvg::FontFamily::Named(n) => face_of(n, font.weight(), leans),
        _ => Some((String::new(), font.weight() >= 600, leans)),
    });
    let (name, bold, italic) = named.unwrap_or((String::new(), font.weight() >= 600, leans));
    let size = span.font_size().get() / text::em_share(&name, bold, italic);
    Some(Look {
        font: name,
        bold,
        italic,
        size,
        fill: super::svg_import::color_of(*c, fill.opacity().get() * opacity),
    })
}

/// The words without the marks that keep their letters from joining
/// (`letters_apart`, which puts one after a letter): and how many bytes of
/// them are before a byte of what was read.
fn unmarked(read: &str) -> (String, impl Fn(usize) -> usize + '_) {
    let mark = |at: usize| {
        read[at..].starts_with(MARK) && read[..at].ends_with(|c: char| c.is_ascii_alphabetic())
    };
    let words = read
        .char_indices()
        .filter(|(at, _)| !mark(*at))
        .map(|(_, c)| c)
        .collect();
    let to = move |end: usize| {
        let gone = read
            .match_indices(MARK)
            .filter(|(at, _)| *at < end && mark(*at))
            .count();
        end - gone * MARK.len_utf8()
    };
    (words, to)
}

fn chunks_of(t: &usvg::Text, opacity: f32) -> Option<Vec<Chunk>> {
    let still = |v: &[f32]| v.iter().all(|v| *v == 0.0);
    if t.writing_mode() != usvg::WritingMode::LeftToRight
        || !still(t.dx())
        || !still(t.dy())
        || !still(t.rotate())
    {
        return None;
    }
    let mut out: Vec<Chunk> = Vec::new();
    for c in t.chunks() {
        if !matches!(c.text_flow(), usvg::TextFlow::Linear) {
            return None;
        }
        let (words, to) = unmarked(c.text().trim_end());
        let first = out.is_empty();
        // Where one gives only its line, it goes on from where the last
        // ended, which is not a place ours can say.
        let x = match c.x() {
            Some(x) => x,
            None if first => 0.0,
            None => return None,
        };
        let y = c.y().or(out.last().map(|l| l.y)).unwrap_or(0.0);
        let mut looks = Vec::new();
        let mut spacing = None;
        for s in c.spans() {
            let look = look_of(s, opacity)?;
            let em = s.font_size().get();
            let apart = s.letter_spacing() / em;
            if spacing.is_some_and(|was: f32| (was - apart).abs() > 1e-4) {
                return None;
            }
            spacing = Some(apart);
            looks.push((to(s.end().min(c.text().trim_end().len())), look));
        }
        let em = c.spans().first()?.font_size().get();
        if words.is_empty() {
            continue;
        }
        out.push(Chunk {
            x,
            y,
            anchor: c.anchor(),
            words,
            looks,
            spacing: spacing?,
            em,
        });
    }
    (!out.is_empty()).then_some(out)
}

/// The lines of a block, by the chunks they are: lines one under another
/// from one place across, evenly, set alike, are one block of text.
fn blocks_of(chunks: &[Chunk]) -> Vec<Vec<usize>> {
    let mut blocks: Vec<Vec<usize>> = Vec::new();
    for (i, c) in chunks.iter().enumerate() {
        let joins = blocks.last().is_some_and(|b| {
            let before = &chunks[*b.last().unwrap_or(&0)];
            let step = c.y - before.y;
            let same = (c.x - before.x).abs() < 0.01 * c.em
                && c.anchor == before.anchor
                && (c.em - before.em).abs() < 1e-3
                && (c.spacing - before.spacing).abs() < 1e-4;
            let even = match b.len() {
                1 => step > 0.5 * c.em && step < 3.0 * c.em,
                n => (step - (before.y - chunks[b[n - 2]].y)).abs() < 0.01 * c.em,
            };
            same && even
        });
        match blocks.last_mut() {
            Some(b) if joins => b.push(i),
            _ => blocks.push(vec![i]),
        }
    }
    blocks
}

/// A block of lines as a text layer, in the text's own space.
fn layer_of(chunks: &[Chunk], block: &[usize]) -> Option<Node> {
    let first = &chunks[*block.first()?];
    let base = first.looks.first()?.1.clone();
    let mut spec = TextSpec::new("", base.size, base.fill.clone());
    spec.font = base.font.clone();
    (spec.bold, spec.italic) = (base.bold, base.italic);
    // (Ours is a share of the size, which is not the em.)
    spec.letter_spacing = first.spacing * first.em / base.size.max(1e-3);
    spec.align = match first.anchor {
        usvg::TextAnchor::Start => TextAlign::Left,
        usvg::TextAnchor::Middle => TextAlign::Center,
        usvg::TextAnchor::End => TextAlign::Right,
    };
    for (k, i) in block.iter().enumerate() {
        let c = &chunks[*i];
        if k > 0 {
            spec.text.push('\n');
        }
        let at = spec.text.len();
        spec.text.push_str(&c.words);
        let mut from = 0;
        for (to, look) in &c.looks {
            let differs = |a: bool, b: bool| (a != b).then_some(a);
            if *to > from && *look != base {
                let mut run = StyleRun::over(at + from, at + to);
                run.fill = (look.fill != base.fill).then(|| look.fill.clone());
                run.bold = differs(look.bold, base.bold);
                run.italic = differs(look.italic, base.italic);
                run.font = (look.font != base.font).then(|| look.font.clone());
                run.size = ((look.size - base.size).abs() > 1e-3).then_some(look.size);
                spec.runs.push(run);
            }
            from = from.max(*to);
        }
    }
    if let [_, second, ..] = block {
        let step = text::set(&spec).step;
        if step.is_nan() || step <= 0.0 {
            return None;
        }
        spec.line_height = (chunks[*second].y - first.y) / step;
    }
    let set = text::set(&spec);
    let line = set.lines.first()?;
    let across = text::held_at(&spec).unwrap_or(line.x);
    let name: String = first.words.chars().take(40).collect();
    let mut node = Node::text(name.trim(), spec);
    node.transform = Transform::translation(first.x - across, first.y - line.top - line.ascent);
    Some(node)
}

/// What is inked: the box of it, and how much.
#[derive(Clone, Copy, Debug)]
struct Ink {
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    area: f32,
}

impl Ink {
    fn none() -> Self {
        Ink {
            x0: f32::MAX,
            y0: f32::MAX,
            x1: f32::MIN,
            y1: f32::MIN,
            area: 0.0,
        }
    }
    fn take(&mut self, x: f32, y: f32) {
        (self.x0, self.y0) = (self.x0.min(x), self.y0.min(y));
        (self.x1, self.y1) = (self.x1.max(x), self.y1.max(y));
    }
}

/// The ink of the outlines the reader set a text in.
fn drawn(group: &usvg::Group, ink: &mut Ink, points: &mut usize) -> Option<()> {
    use usvg::tiny_skia_path::PathSegment as S;
    for node in group.children() {
        match node {
            usvg::Node::Group(g) => drawn(g, ink, points)?,
            usvg::Node::Path(p) => {
                let (mut at, mut from) = match p.data().points().first() {
                    Some(q) => ([q.x, q.y], [q.x, q.y]),
                    None => continue,
                };
                let mut area = 0.0f64;
                let mut to = |at: &mut [f32; 2], x: f32, y: f32| {
                    area += f64::from(at[0]) * f64::from(y) - f64::from(x) * f64::from(at[1]);
                    ink.take(x, y);
                    *at = [x, y];
                };
                for s in p.data().segments() {
                    *points += 1;
                    match s {
                        S::MoveTo(q) => {
                            to(&mut at, from[0], from[1]);
                            (at, from) = ([q.x, q.y], [q.x, q.y]);
                        }
                        S::LineTo(q) => to(&mut at, q.x, q.y),
                        S::QuadTo(c, q) => {
                            let a = at;
                            for k in 1..=6 {
                                let t = k as f32 / 6.0;
                                let on = |a: f32, c: f32, q: f32| {
                                    (1.0 - t) * (1.0 - t) * a + 2.0 * t * (1.0 - t) * c + t * t * q
                                };
                                to(&mut at, on(a[0], c.x, q.x), on(a[1], c.y, q.y));
                            }
                        }
                        S::CubicTo(c, d, q) => {
                            let a = at;
                            for k in 1..=8 {
                                let t = k as f32 / 8.0;
                                let on = |a: f32, c: f32, d: f32, q: f32| {
                                    let u = 1.0 - t;
                                    u * u * u * a
                                        + 3.0 * u * u * t * c
                                        + 3.0 * u * t * t * d
                                        + t * t * t * q
                                };
                                to(&mut at, on(a[0], c.x, d.x, q.x), on(a[1], c.y, d.y, q.y));
                            }
                        }
                        S::Close => {
                            to(&mut at, from[0], from[1]);
                        }
                    }
                }
                to(&mut at, from[0], from[1]);
                ink.area += (area.abs() / 2.0) as f32;
            }
            _ => return None,
        }
    }
    Some(())
}

/// The ink of a text layer, in the space it stands in.
fn set_as(node: &Node, ink: &mut Ink) -> Option<f32> {
    let NodeKind::Text(spec) = &node.kind else {
        return None;
    };
    let em = text::em_of(spec).max(1e-3);
    // As large as tells a letter's box and weight, and no larger.
    let set = text::set(spec);
    let scale = (28.0 / em).min(3000.0 / set.width.max(set.height).max(1e-3));
    let r = text::rasterize_at(spec, scale);
    let (dx, dy) = (node.transform.e + r.origin.0, node.transform.f + r.origin.1);
    let w = r.width as usize;
    for (row, line) in r.coverage.chunks_exact(w.max(1)).enumerate() {
        let (mut l, mut h) = (None, 0);
        let mut most = 0.0f32;
        for (x, c) in line.iter().enumerate() {
            if *c > 0.0 {
                ink.area += c / (scale * scale);
                most = most.max(*c);
                l.get_or_insert(x);
                h = x;
            }
        }
        if let (Some(l), true) = (l, most > 0.0) {
            // (An edge pixel is inked as far as it is covered, near enough.)
            let left = l as f32 + 1.0 - line[l].min(1.0);
            let right = h as f32 + line[h].min(1.0);
            ink.take(dx + left / scale, dy + (row as f32 + 1.0 - most) / scale);
            ink.take(dx + right / scale, dy + (row as f32 + most) / scale);
        }
    }
    Some(1.0 / scale)
}

/// A text as text layers, in its own space, where they come out as what the
/// reader made of it.
pub(crate) fn live(t: &usvg::Text, opacity: f32) -> Option<Vec<Node>> {
    let chunks = chunks_of(t, opacity)?;
    let blocks = blocks_of(&chunks);
    // Letters placed one by one, as a PDF made into an SVG has them, are not
    // words to edit.
    let letters: usize = chunks.iter().map(|c| c.words.chars().count()).sum();
    if blocks.len() > 1 && letters < 3 * blocks.len() {
        return None;
    }
    let nodes: Vec<Node> = blocks
        .iter()
        .map(|b| layer_of(&chunks, b))
        .collect::<Option<_>>()?;
    let (mut was, mut now, mut points) = (Ink::none(), Ink::none(), 0);
    drawn(t.flattened(), &mut was, &mut points)?;
    let mut grain = 0.0f32;
    for n in &nodes {
        grain = grain.max(set_as(n, &mut now)?);
    }
    let em = chunks.iter().map(|c| c.em).fold(0.0, f32::max);
    let slack = 0.03 * em + 1.5 * grain;
    let wide = slack + 0.006 * (was.x1 - was.x0);
    let near = (was.x0 - now.x0).abs() <= wide
        && (was.x1 - now.x1).abs() <= wide
        && (was.y0 - now.y0).abs() <= slack
        && (was.y1 - now.y1).abs() <= slack
        && (was.area - now.area).abs() <= 0.06 * was.area + 0.02 * em * em;
    near.then_some(nodes)
}

/// A text layer put where its text stands: a text drawn larger or smaller
/// whole is type of that size, and says so.
pub(crate) fn stand(node: &mut Node, at: Transform) {
    let mut t = at.compose(node.transform);
    let k = t.a.hypot(t.b);
    let even = (t.d - t.a).abs() <= 1e-3 * k && (t.c + t.b).abs() <= 1e-3 * k;
    if let (true, NodeKind::Text(spec)) = (even && k > 1e-3 && k.is_finite(), &mut node.kind) {
        spec.size *= k;
        for size in spec.runs.iter_mut().filter_map(|r| r.size.as_mut()) {
            *size *= k;
        }
        (t.a, t.b, t.c, t.d) = (t.a / k, t.b / k, t.c / k, t.d / k);
    }
    node.transform = t;
}

#[cfg(test)]
mod tests {
    use chitrakar_doc::{Node, NodeKind, TextAlign, TextSpec};

    fn words(svg: &str) -> (Vec<Node>, Vec<String>) {
        let got = crate::import_svg_with_words(svg.as_bytes()).unwrap();
        (got.shapes, got.notes)
    }
    fn text(n: &Node) -> &TextSpec {
        match &n.kind {
            NodeKind::Text(t) => t,
            k => panic!("{k:?}"),
        }
    }

    /// Words in a drawing come in as words: where they stand, at their size,
    /// lines of one block as one, and what is set differently in a run.
    #[test]
    fn a_drawings_words_come_in_as_words() {
        let page = |body: &str| {
            format!(
                r#"<svg xmlns="http://www.w3.org/2000/svg" width="400" height="300">{body}</svg>"#
            )
        };
        let (got, notes) = words(&page(
            r##"<text x="40" y="60" font-family="DejaVu Sans" font-size="24" fill="#c02040">A caption</text>
            <text transform="translate(200 120) scale(2)" text-anchor="middle" font-size="10" font-family="sans-serif">
              <tspan x="0" y="0">Three lines</tspan><tspan x="0" y="14">set under one</tspan><tspan x="0" y="28">another</tspan></text>
            <text id="total" x="380" y="280" text-anchor="end" font-size="16" opacity="0.5">Total <tspan fill="#0000ff" font-size="20">9.40</tspan></text>
            <text x="40" y="200" transform="rotate(-90 40 200)" font-size="12">Upwards</text>"##,
        ));
        assert_eq!(notes, Vec::<String>::new());
        assert_eq!(got.len(), 4);
        let t = text(&got[0]);
        assert_eq!(
            (t.text.as_str(), got[0].name.as_str()),
            ("A caption", "A caption")
        );
        assert!((super::text::em_of(t) - 24.0).abs() < 0.01);
        assert!((got[0].transform.e - 40.0).abs() < 0.5);
        let t = text(&got[1]);
        assert_eq!(t.text, "Three lines\nset under one\nanother");
        assert_eq!(t.align, TextAlign::Center);
        assert!((super::text::em_of(t) - 20.0).abs() < 0.01);
        assert_eq!((got[1].transform.a, got[1].transform.b), (1.0, 0.0));
        let step = super::text::set(t).step;
        assert!((step - 28.0).abs() < 0.05, "{step}");
        let t = text(&got[2]);
        assert_eq!(
            (t.text.as_str(), got[2].name.as_str()),
            ("Total 9.40", "total")
        );
        assert_eq!((t.runs.len(), t.runs[0].start), (1, 6));
        assert!(t.runs[0].size.is_some() && t.runs[0].fill.is_some());
        assert_eq!(text(&got[3]).text, "Upwards");
        assert!((got[3].transform.b + 1.0).abs() < 1e-3);
    }

    /// Words set apart, by themselves or by a rule of the sheet, are the words
    /// and nothing between their letters.
    #[test]
    fn words_set_apart_are_words() {
        let got = |svg: String| {
            let (got, notes) = words(&svg);
            assert_eq!(notes, Vec::<String>::new());
            text(&got[0]).clone()
        };
        for apart in ["0.1em", "2px", "-0.02em", "-0.5px"] {
            let t = got(format!(
                r#"<svg xmlns="http://www.w3.org/2000/svg" width="400" height="60"><text x="9" y="40" font-size="20" letter-spacing="{apart}">Office <tspan fill="red">hours</tspan> &amp; more</text></svg>"#
            ));
            assert_eq!(t.text, "Office hours & more", "{apart}");
            assert_eq!((t.runs[0].start, t.runs[0].end), (7, 12));
            assert!(t.letter_spacing != 0.0);
        }
        let t = got(r#"<svg xmlns="http://www.w3.org/2000/svg" width="400" height="60"><style>.a{letter-spacing:3px}</style><text x="9" y="40" font-size="20">Open Saturday</text></svg>"#.into());
        assert_eq!((t.text.as_str(), t.letter_spacing), ("Open Saturday", 0.0));
    }

    /// What a text layer cannot say stays the shapes it was, and is said.
    #[test]
    fn words_a_text_layer_cannot_hold_stay_shapes() {
        for body in [
            r#"<text x="10 30 50 70" y="40" font-size="20">Apart</text>"#,
            r#"<text x="10" y="40" font-size="20" fill="none" stroke="red">Outlined</text>"#,
            r#"<text x="10" y="40" font-size="20" textLength="300">Stretched</text>"#,
            r#"<text x="10" y="40" font-size="20" rotate="20">Tumbled</text>"#,
        ] {
            let (got, notes) = words(&format!(
                r#"<svg xmlns="http://www.w3.org/2000/svg" width="400" height="100">{body}</svg>"#
            ));
            assert!(!got.is_empty(), "{body}");
            for n in &got {
                assert!(matches!(n.kind, NodeKind::Vector { .. }), "{body}");
            }
            assert!(
                notes.iter().any(|n| n.contains("comes in as shapes")),
                "{body} {notes:?}"
            );
        }
    }

    /// A face the drawing asks for and nobody has is said, whatever else in
    /// it is here.
    #[test]
    fn a_face_that_is_not_here_is_said_beside_one_that_is() {
        let (_, notes) = words(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="400" height="100">
            <text x="10" y="40" font-family="DejaVu Sans">Here</text>
            <text x="10" y="80" font-family="Acme Grotesk, sans-serif">Not here</text></svg>"#,
        );
        assert!(
            notes
                .iter()
                .any(|n| n.contains("Acme Grotesk") && !n.contains("“DejaVu")),
            "{notes:?}"
        );
    }

    /// A drawing's own layers and groups come in as groups, by the names a
    /// person gave them; one that is all there is, or holds one thing, is no
    /// group more.
    #[test]
    fn a_drawings_layers_keep_their_names() {
        let got = crate::import_svg_with_words(
            br##"<svg xmlns="http://www.w3.org/2000/svg" xmlns:inkscape="http://www.inkscape.org/namespaces/inkscape" width="100" height="100">
            <g id="all"><g id="layer1" inkscape:label="Sky and sea">
              <rect width="100" height="60" fill="#8cf"/><g id="Sun_x0020_rays"><rect y="60" width="100" height="40" fill="#048"/><rect id="r" data-name="A buoy" x="9" y="70" width="4" height="4"/></g></g>
            <g id="one"><rect x="40" y="40" width="9" height="9" fill="#fff"/></g></g></svg>"##,
        )
        .unwrap();
        let names: Vec<_> = got
            .groups
            .iter()
            .map(|g| (g.name.as_str(), g.within))
            .collect();
        assert_eq!(names, [("Sky and sea", None), ("Sun rays", Some(0))]);
        assert_eq!(got.shape_groups, [Some(0), Some(1), Some(1), None]);
        assert_eq!(got.shapes[2].name, "A buoy");
    }
}
