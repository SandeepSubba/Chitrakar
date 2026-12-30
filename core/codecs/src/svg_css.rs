//! An SVG's CSS as a browser reads it, written the way the reader
//! underneath (`usvg`, by `simplecss`) takes it.
//!
//! That reader stops a style at the first thing it does not know — a
//! bracket in a bracket (`drop-shadow(0 4px 6px rgba(0,0,0,.4))`), a value
//! with nothing in it — and loses all that comes after; lets a value it
//! cannot use win over the one before it, where CSS passes it over; reads a
//! sheet up to the first XML comment in it; and has no variables, no
//! `light-dark()` and none of the newer colours. draw.io's diagrams, Figma's
//! wide-gamut exports and shadows written by hand came in black.

use std::str::FromStr;

/// The properties that hold one colour, or a paint.
const COLOURS: [&str; 6] = [
    "fill",
    "stroke",
    "stop-color",
    "flood-color",
    "lighting-color",
    "color",
];

const OPACITIES: [&str; 5] = [
    "opacity",
    "fill-opacity",
    "stroke-opacity",
    "stop-opacity",
    "flood-opacity",
];

/// The longest a value may grow by its variables, how many deep, and how
/// many may be looked up for one: a value that names itself over and over
/// held the page for good.
const VALUE_MOST: usize = 1 << 16;
const VARIABLES_DEEP: usize = 8;
const VARIABLES_MOST: usize = 512;

/// How many brackets in brackets a value is read through.
const BRACKETS_MOST: usize = 32;

thread_local! {
    /// Whether what is being read is placed by its own box
    /// (`transform-box: fill-box`).
    static BOXED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// What becomes of one declaration.
enum Said {
    Kept,
    Put(String),
    /// Not a value of that property: the one before it holds.
    Dropped,
}

/// The file with its CSS put as the reader takes it, or `None` where it
/// already is; and whether a colour was written in a way not read here.
pub(crate) fn as_read(data: &[u8]) -> (Option<Vec<u8>>, bool) {
    let nothing = (None, false);
    let Ok(text) = std::str::from_utf8(data) else {
        return nothing;
    };
    // (Entities move what is where.)
    if text.contains("<!ENTITY") {
        return nothing;
    }
    let options = usvg::roxmltree::ParsingOptions {
        allow_dtd: true,
        ..Default::default()
    };
    let Ok(doc) = usvg::roxmltree::Document::parse_with_options(text, options) else {
        return nothing;
    };
    let mut edits: Vec<(std::ops::Range<usize>, String)> = Vec::new();
    let mut unread = false;
    let sheets: Vec<_> = doc
        .descendants()
        .filter(|n| n.has_tag_name("style") && n.has_children())
        .map(|n| {
            let css: String = n
                .children()
                .filter(|c| c.is_text())
                .filter_map(|c| c.text())
                .collect();
            (n, css)
        })
        .collect();
    // One for paper, or for a dark screen, or in no language of a browser's,
    // is none: every one was read, and a drawing with two came in dark.
    let size = crate::svg_vars::page_size(&doc);
    let elsewhere = |n: &usvg::roxmltree::Node| {
        let kind = n.attribute("type").unwrap_or("").trim();
        let media = n.attribute("media").unwrap_or("").trim();
        !(kind.is_empty() || kind.eq_ignore_ascii_case("text/css"))
            || !(media.is_empty() || crate::svg_vars::on_a_screen(media, size, true))
    };
    let (sheets, away): (Vec<_>, Vec<_>) = sheets.into_iter().partition(|(n, _)| !elsewhere(n));
    for (n, _) in &away {
        if let (Some(first), Some(last)) = (n.first_child(), n.last_child()) {
            edits.push((first.range().start..last.range().end, String::new()));
        }
    }
    // Which are placed by their own boxes. (A rule may be of any element, and
    // an element of any rule. `box-sizing: border-box` in a page's reset is
    // neither, and it stopped every transform in the file.)
    let boxed_by_sheet = sheets.iter().any(|(_, css)| by_own_box(css));
    let boxed_here = |n: usvg::roxmltree::Node| {
        n.attribute("style").is_some_and(by_own_box)
            || n.attribute("transform-box").is_some_and(own_box)
    };
    let boxed_by_any =
        boxed_by_sheet || text.contains("transform-box") && doc.descendants().any(boxed_here);
    // What the variables stand for, where any is asked for: one for the whole
    // page, or another on each element.
    let cascade = asks(text).then(|| {
        let css: Vec<&str> = sheets.iter().map(|(_, css)| css.as_str()).collect();
        crate::svg_vars::Cascade::new(&doc, &css)
    });
    let one_for_all = cascade.as_ref().is_none_or(|c| c.of_the_page());
    let of_the_page = |v: &str| cascade.as_ref()?.put_on(doc.root_element(), v);
    BOXED.set(boxed_by_any);
    for (n, css) in &sheets {
        let put = rewritten(css, false, &mut |name, value| {
            // (Said on each of the elements below, a sheet being one for all.)
            if !one_for_all && !name.starts_with("--") && asks(value) {
                return Said::Dropped;
            }
            declared(name, value, &of_the_page, &mut unread)
        });
        let whole = n.children().all(|c| c.is_text());
        if put.is_none() && whole {
            continue;
        }
        let (Some(first), Some(last)) = (n.first_child(), n.last_child()) else {
            continue;
        };
        let css = put.as_deref().unwrap_or(css);
        edits.push((first.range().start..last.range().end, escaped(css)));
    }
    for n in doc.descendants().filter(|n| n.is_element()) {
        let variable = |v: &str| cascade.as_ref()?.put_on(n, v);
        BOXED.set(boxed_by_sheet || boxed_here(n));
        let given = match &cascade {
            Some(c) if !one_for_all => given(c, n, &variable, &mut unread),
            _ => String::new(),
        };
        if !given.is_empty() && n.attribute("style").is_none() {
            let start = n.range().start + 1;
            let end = text[start..].find(|c: char| c.is_whitespace() || c == '>' || c == '/');
            if let Some(at) = end.map(|e| start + e) {
                edits.push((at..at, format!(" style=\"{}\"", escaped(&given))));
            }
        }
        for a in n.attributes() {
            if a.namespace().is_some() {
                continue;
            }
            let name = a.name();
            if name == "style" {
                let put = rewritten(a.value(), true, &mut |name, value| {
                    declared(name, value, &variable, &mut unread)
                });
                if put.is_some() || !given.is_empty() {
                    let css = put.as_deref().unwrap_or(a.value());
                    edits.push((
                        a.range(),
                        format!("style=\"{}{}\"", escaped(&given), escaped(css)),
                    ));
                }
            } else if COLOURS.contains(&name) || OPACITIES.contains(&name) {
                match declared(name, a.value().trim(), &variable, &mut unread) {
                    Said::Kept => {}
                    Said::Put(v) => edits.push((a.range(), format!("{name}=\"{}\"", escaped(&v)))),
                    Said::Dropped => edits.push((a.range(), String::new())),
                }
            }
        }
    }
    if edits.is_empty() {
        return (None, unread);
    }
    edits.sort_by_key(|(r, _)| r.start);
    let mut out = String::with_capacity(text.len() + 64);
    let mut from = 0;
    for (range, put) in &edits {
        let Some(before) = text.get(from..range.start) else {
            return (None, unread);
        };
        out.push_str(before);
        out.push_str(put);
        from = range.end;
    }
    out.push_str(&text[from..]);
    (Some(out.into_bytes()), unread)
}

/// Whether a `transform-box` is of the element's own. (One by a variable may
/// be.)
fn own_box(value: &str) -> bool {
    let value = value.trim_start().to_ascii_lowercase();
    [
        "fill-box",
        "stroke-box",
        "content-box",
        "border-box",
        "var(",
    ]
    .iter()
    .any(|b| value.starts_with(b))
}

/// Whether CSS places anything by its own box.
fn by_own_box(css: &str) -> bool {
    let mut rest = css;
    let mut plain = String::new();
    while let Some(at) = rest.find("/*") {
        plain.push_str(&rest[..at]);
        rest = rest[at + 2..]
            .find("*/")
            .map_or("", |e| &rest[at + 2 + e + 2..]);
    }
    plain.push_str(rest);
    plain.make_ascii_lowercase();
    plain.match_indices("transform-box").any(|(at, name)| {
        plain[at + name.len()..]
            .trim_start()
            .strip_prefix(':')
            .is_some_and(own_box)
    })
}

/// What the sheets come to on `n` for each property some rule gives by a
/// variable: to be said before its own style.
fn given<'a, 'i>(
    cascade: &crate::svg_vars::Cascade<'a, 'i>,
    n: usvg::roxmltree::Node<'a, 'i>,
    variable: &dyn Fn(&str) -> Option<String>,
    unread: &mut bool,
) -> String {
    let mut out = String::new();
    for (name, values) in cascade.given(n).iter() {
        // The heaviest that is read: of a kind not read, what a lesser rule
        // says is nearer.
        let mut said = None;
        for (important, value) in values {
            if !cascade.one_more() {
                return out;
            }
            let mut new = false;
            let put = match declared(name, value, variable, &mut new) {
                Said::Put(v) => v,
                Said::Kept => value.to_string(),
                Said::Dropped if new || !asks(value) => {
                    *unread |= new;
                    continue;
                }
                // Found to be nothing once its variables are in it, it is as
                // though it had not been said — nor anything lesser.
                Said::Dropped => match name.as_str() {
                    "fill" | "stroke" | "color" | "fill-opacity" | "stroke-opacity"
                    | "stroke-width" => "inherit",
                    "opacity" | "stop-opacity" | "flood-opacity" => "1",
                    "stop-color" | "flood-color" => "#000000",
                    _ => break,
                }
                .to_string(),
            };
            said = Some((*important, put));
            break;
        }
        let Some((important, said)) = said else {
            continue;
        };
        // (What is only what is round it is not said where nothing else is:
        // the reader takes the first place it is written for what is round
        // a part of a symbol, and not the place it is put.)
        if said == "inherit" && values.len() < 2 && n.attribute(name.as_str()).is_none() {
            continue;
        }
        if !cascade.room_for(name.len() + said.len()) {
            return out;
        }
        let tail = if important { " !important" } else { "" };
        out.push_str(&format!("{name}:{said}{tail};"));
    }
    out
}

/// Whether a value asks for a variable.
pub(crate) fn asks(value: &str) -> bool {
    value.to_ascii_lowercase().contains("var(")
}

fn escaped(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// CSS — a `style` attribute's declarations (`inline`), or a sheet's rules
/// — with each declaration as `said` has it: asked by its name, in small
/// letters but for a variable's, and its value, without its `!important`.
/// `None` where nothing changed.
fn rewritten(css: &str, inline: bool, said: &mut dyn FnMut(&str, &str) -> Said) -> Option<String> {
    let bytes = css.as_bytes();
    let mut out = String::with_capacity(css.len());
    let (mut changed, mut skipped) = (false, false);
    let (mut from, mut i) = (0, 0);
    let (mut level, mut deep) = (0usize, 0usize);
    let mut quote = None;
    let mut one = |segment: &str, out: &mut String, live: bool| {
        if !live {
            out.push_str(segment);
            return;
        }
        match declaration(segment, said) {
            Some(put) => {
                changed = true;
                out.push_str(&put);
            }
            None => out.push_str(segment),
        }
    };
    while i < bytes.len() {
        let c = bytes[i];
        if let Some(q) = quote {
            match c {
                b'\\' => i += 1,
                _ if c == q => quote = None,
                _ => {}
            }
            i += 1;
            continue;
        }
        match c {
            b'\\' => i += 1,
            b'"' | b'\'' => quote = Some(c),
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                i = css[i + 2..]
                    .find("*/")
                    .map_or(bytes.len(), |at| i + 2 + at + 1);
            }
            b'(' | b'[' => deep += 1,
            b')' | b']' => deep = deep.saturating_sub(1),
            b'{' if deep == 0 => {
                match read_of(&css[from..i]) {
                    Some(some) if !inline => {
                        skipped = true;
                        out.push_str(&some);
                        out.push('{');
                    }
                    _ => out.push_str(&css[from..=i]),
                }
                from = i + 1;
                level += 1;
            }
            b';' | b'}' if deep == 0 => {
                let live = inline || level > 0;
                let at = out.len();
                one(&css[from..i], &mut out, live);
                // (A `;` after nothing ends the style for the reader.)
                if c == b'}' || !live || !out[at..].trim().is_empty() {
                    out.push(c as char);
                } else {
                    skipped = true;
                }
                from = i + 1;
                if c == b'}' {
                    level = level.saturating_sub(1);
                }
            }
            _ => {}
        }
        i += 1;
    }
    // (Left open, a bracket or a string is closed by the end.)
    let whole = deep == 0 && quote.is_none();
    one(&css[from..], &mut out, whole && (inline || level > 0));
    (changed || skipped).then_some(out)
}

/// A rule's list of selectors without those the reader does not take, an
/// attribute's by its end or its middle (`[id$="-start"]`), where there are
/// others: it lets the whole rule go for one, and what a diagram gives its
/// `.marker` in one breath with such a one was lost, the arrows black.
/// `None` where every one is read, or none is.
fn read_of(list: &str) -> Option<String> {
    if !(list.contains("$=") || list.contains("*=")) || list.trim_start().starts_with('@') {
        return None;
    }
    let (mut deep, mut quote, mut from) = (0usize, None, 0);
    let mut parts = Vec::new();
    let mut escaped = false;
    for (i, c) in list.char_indices() {
        if std::mem::take(&mut escaped) {
            continue;
        }
        match (c, quote) {
            ('\\', _) => escaped = true,
            (_, Some(q)) => {
                if c == q {
                    quote = None;
                }
            }
            ('"' | '\'', None) => quote = Some(c),
            ('(' | '[', None) => deep += 1,
            (')' | ']', None) => deep = deep.saturating_sub(1),
            (',', None) if deep == 0 => {
                parts.push(&list[from..i]);
                from = i + 1;
            }
            _ => {}
        }
    }
    parts.push(&list[from..]);
    let read: Vec<&str> = parts
        .iter()
        .copied()
        .filter(|p| !(p.contains("$=") || p.contains("*=")))
        .collect();
    (!read.is_empty() && read.len() < parts.len()).then(|| read.join(","))
}

/// One declaration as it is to be written, or `None` as it stands.
fn declaration(segment: &str, said: &mut dyn FnMut(&str, &str) -> Said) -> Option<String> {
    let plain;
    let css = if segment.contains("/*") {
        plain = without_comments(segment);
        plain.trim()
    } else {
        segment.trim()
    };
    if css.is_empty() || css.starts_with('@') {
        return None;
    }
    let Some((name, value)) = css.split_once(':') else {
        // Nothing CSS knows, and the end of the style for the reader.
        return Some(String::new());
    };
    let name = name.trim();
    let name = if name.starts_with("--") {
        name.to_string()
    } else {
        name.to_ascii_lowercase()
    };
    let value = value.trim();
    let (value, important) = match value.rsplit_once('!') {
        Some((v, i)) if i.trim().eq_ignore_ascii_case("important") => (v.trim_end(), true),
        _ => (value, false),
    };
    let tail = if important { " !important" } else { "" };
    match said(&name, value) {
        Said::Kept => None,
        Said::Put(v) => Some(format!("{name}:{v}{tail}")),
        Said::Dropped => Some(String::new()),
    }
}

fn without_comments(css: &str) -> String {
    let mut out = String::with_capacity(css.len());
    let mut rest = css;
    while let Some(at) = rest.find("/*") {
        out.push_str(&rest[..at]);
        out.push(' ');
        rest = rest[at + 2..].split_once("*/").map_or("", |(_, r)| r);
    }
    out + rest
}

/// What a property's value is to be written as.
fn declared(
    name: &str,
    value: &str,
    variable: &dyn Fn(&str) -> Option<String>,
    unread: &mut bool,
) -> Said {
    if name.starts_with("--") {
        // Read already, where it is asked for.
        return Said::Dropped;
    }
    if brackets_deep(value) > BRACKETS_MOST {
        return Said::Dropped;
    }
    let given;
    let mut now = value;
    if asks(value) {
        match with_variables(value, variable) {
            Some(v) => {
                given = v;
                now = given.trim();
            }
            None => return Said::Dropped,
        }
    }
    if now.is_empty() {
        return Said::Dropped;
    }
    let put = |now: &str| {
        if now == value {
            Said::Kept
        } else {
            Said::Put(now.to_string())
        }
    };
    if COLOURS.contains(&name) {
        return match paint(now) {
            Some(None) => put(now),
            Some(Some(hex)) => Said::Put(hex),
            None => {
                // (One of the newer kinds, and not a word mistyped.)
                *unread |= now.contains('(') && now.ends_with(')');
                Said::Dropped
            }
        };
    }
    if OPACITIES.contains(&name) {
        let number = now.strip_suffix('%').unwrap_or(now).trim();
        let ok = number.parse::<f32>().is_ok_and(f32::is_finite) || anywhere(now);
        return if ok { put(now) } else { Said::Dropped };
    }
    // Placed the CSS way, `rotate(30deg)` and `translate(40px, 20px)`,
    // which is not the attribute's.
    // (Not of an element turned about its own box, which is not read: turned
    // about the page's corner or middle it went across the page, and left as
    // it is it is in its place.)
    if name == "transform" && !BOXED.get() {
        if let Some(plain) = plain_transform(now) {
            return put(&plain);
        }
    }
    // The colours in it by their numbers, and a bracket in a bracket after
    // that is more than the reader takes. (Nor does it take how far apart
    // lines are, in a font all said at once.)
    let now = if now.contains('(') {
        with_plain_colours(now)
    } else if name == "font" {
        without_leading(now)
    } else {
        now.to_string()
    };
    // (Nor is one of a thousand colours: the reader takes a time over each
    // that grows with how much there is.)
    if brackets_deep(&now) > 1 || now.matches('#').count() > 1000 || !whole(name, &now) {
        return Said::Dropped;
    }
    put(&now)
}

/// A CSS `transform` as the attribute says it: no units, and nothing out of
/// the page. `None` where it is a word, or asks for something not known here
/// (a share of a box, a turn in depth).
fn plain_transform(value: &str) -> Option<String> {
    let number = |v: &str| v.trim().parse::<f64>().ok().filter(|v| v.is_finite());
    // (A number and what it is in.)
    let with_unit = |v: &str| {
        let v = v.trim().to_ascii_lowercase();
        let at = v
            .rfind(|c: char| !(c.is_ascii_alphabetic() || c == '%'))
            .map_or(0, |i| i + 1);
        Some((number(&v[..at])?, v[at..].to_string()))
    };
    let length = |v: &str| {
        let (n, unit) = with_unit(v)?;
        Some(match unit.as_str() {
            "" | "px" => n,
            "in" => n * 96.0,
            "cm" => n * 96.0 / 2.54,
            "mm" => n * 96.0 / 25.4,
            "q" => n * 96.0 / 101.6,
            "pt" => n * 96.0 / 72.0,
            "pc" => n * 16.0,
            _ => return None,
        })
    };
    let angle = |v: &str| {
        let (n, unit) = with_unit(v)?;
        Some(match unit.as_str() {
            "" | "deg" => n,
            "rad" => n.to_degrees(),
            "grad" => n * 0.9,
            "turn" => n * 360.0,
            _ => return None,
        })
    };
    let share = |v: &str| {
        let (n, unit) = with_unit(v)?;
        match unit.as_str() {
            "" => Some(n),
            "%" => Some(n / 100.0),
            _ => None,
        }
    };
    let mut out: Vec<String> = Vec::new();
    let mut rest = value.trim();
    while !rest.is_empty() {
        let open = rest.find('(')?;
        let name = rest[..open].trim().to_ascii_lowercase();
        let end = closing(&rest[open + 1..])?;
        let inside = rest[open + 1..open + 1 + end].trim();
        // (Commas are CSS's; spaces are the attribute's, which are let be
        // where nothing is in units. With them, and with a comma between two,
        // it is neither's, and is not read.)
        let args: Vec<&str> = if inside.contains(',') {
            inside.split(',').collect()
        } else {
            inside.split_whitespace().collect()
        };
        let units = args.iter().any(|a| number(a).is_none());
        rest = rest[open + end + 2..].trim_start();
        if (args.len() > 1 && units && !inside.contains(',')) || rest.starts_with(',') {
            return None;
        }
        let all = |read: &dyn Fn(&str) -> Option<f64>| -> Option<Vec<f64>> {
            args.iter().map(|v| read(v)).collect()
        };
        let one = |read: &dyn Fn(&str) -> Option<f64>| match args[..] {
            [v] => read(v),
            _ => None,
        };
        out.push(match name.as_str() {
            "translate" => match all(&length)?[..] {
                [x] => format!("translate({x} 0)"),
                [x, y] => format!("translate({x} {y})"),
                _ => return None,
            },
            "translate3d" if args.len() == 3 => {
                format!("translate({} {})", length(args[0])?, length(args[1])?)
            }
            "translatex" => format!("translate({} 0)", one(&length)?),
            "translatey" => format!("translate(0 {})", one(&length)?),
            "translatez" => continue,
            "scale" => match all(&share)?[..] {
                [s] => format!("scale({s})"),
                [x, y] => format!("scale({x} {y})"),
                _ => return None,
            },
            "scale3d" if args.len() == 3 => {
                format!("scale({} {})", share(args[0])?, share(args[1])?)
            }
            "scalex" => format!("scale({} 1)", one(&share)?),
            "scaley" => format!("scale(1 {})", one(&share)?),
            "scalez" => continue,
            "rotate" => match args[..] {
                [a] => format!("rotate({})", angle(a)?),
                // The attribute's own, about a point.
                [a, x, y] => format!("rotate({} {} {})", number(a)?, number(x)?, number(y)?),
                _ => return None,
            },
            "rotatez" => format!("rotate({})", one(&angle)?),
            "skewx" => format!("skewX({})", one(&angle)?),
            "skewy" => format!("skewY({})", one(&angle)?),
            "skew" => match all(&angle)?[..] {
                [x] => format!("skewX({x})"),
                [x, y] => format!(
                    "matrix(1 {} {} 1 0 0)",
                    y.to_radians().tan(),
                    x.to_radians().tan()
                ),
                _ => return None,
            },
            "matrix" => match all(&length)?[..] {
                [a, b, c, d, e, f] => format!("matrix({a} {b} {c} {d} {e} {f})"),
                _ => return None,
            },
            "matrix3d" => match all(&number)?[..] {
                [a, b, _, _, c, d, _, _, _, _, _, _, x, y, _, 1.0] => {
                    format!("matrix({a} {b} {c} {d} {x} {y})")
                }
                _ => return None,
            },
            _ => return None,
        });
    }
    if out.is_empty() {
        out.push("translate(0 0)".to_string());
    }
    (!value.trim().is_empty()).then(|| out.join(" "))
}

/// `12px/1.5 Arial` as `12px Arial`.
fn without_leading(font: &str) -> String {
    let Some((size, rest)) = font.split_once('/') else {
        return font.to_string();
    };
    match rest.trim_start().split_once(char::is_whitespace) {
        Some((_, family)) => format!("{} {}", size.trim_end(), family.trim_start()),
        None => size.trim_end().to_string(),
    }
}

/// Whether a value is read to its end: what is not ends the style there.
fn whole(name: &str, value: &str) -> bool {
    let css = format!("{name}:{value}");
    let mut read = simplecss::DeclarationTokenizer::from(css.as_str());
    read.next().is_some_and(|d| d.value.len() == value.len())
}

/// A word any property takes.
fn anywhere(value: &str) -> bool {
    ["inherit", "initial", "unset", "revert", "revert-layer"]
        .iter()
        .any(|w| w.eq_ignore_ascii_case(value))
}

/// A value with its variables in place of their names; `None` where one is
/// not to be had and says nothing to take instead.
pub(crate) fn with_variables(
    value: &str,
    variable: &dyn Fn(&str) -> Option<String>,
) -> Option<String> {
    put_in(value, variable, 0, &std::cell::Cell::new(VARIABLES_MOST))
}

fn put_in(
    value: &str,
    variable: &dyn Fn(&str) -> Option<String>,
    depth: usize,
    left: &std::cell::Cell<usize>,
) -> Option<String> {
    if depth > VARIABLES_DEEP || value.len() > VALUE_MOST {
        return None;
    }
    let mut out = String::new();
    let mut rest = value;
    while let Some(at) = rest.to_ascii_lowercase().find("var(") {
        left.set(left.get().checked_sub(1)?);
        out.push_str(&rest[..at]);
        let inside = &rest[at + 4..];
        let end = closing(inside)?;
        let mut parts = split_top(&inside[..end], ',').into_iter();
        let name = parts.next()?.trim();
        let instead = inside[..end].split_once(',').map(|(_, v)| v.trim());
        // (What a name stands for has no names left in it.)
        let said = variable(name).or_else(|| put_in(instead?, variable, depth + 1, left))?;
        out.push_str(said.trim());
        if out.len() > VALUE_MOST {
            return None;
        }
        rest = &inside[end + 1..];
    }
    out.push_str(rest);
    Some(out)
}

/// Where the bracket opened before `text` closes in it.
fn closing(text: &str) -> Option<usize> {
    let mut deep = 0usize;
    for (i, c) in text.bytes().enumerate() {
        match c {
            b'(' => deep += 1,
            b')' if deep == 0 => return Some(i),
            b')' => deep -= 1,
            _ => {}
        }
    }
    None
}

/// The parts of a value between its own commas, or spaces.
fn split_top(text: &str, at: char) -> Vec<&str> {
    let (mut deep, mut from) = (0usize, 0);
    let mut parts = Vec::new();
    for (i, c) in text.char_indices() {
        match c {
            '(' => deep += 1,
            ')' => deep = deep.saturating_sub(1),
            c if c == at && deep == 0 => {
                parts.push(&text[from..i]);
                from = i + c.len_utf8();
            }
            _ => {}
        }
    }
    parts.push(&text[from..]);
    parts
}

fn brackets_deep(text: &str) -> usize {
    let (mut deep, mut most) = (0usize, 0);
    for c in text.bytes() {
        match c {
            b'(' => deep += 1,
            b')' => deep = deep.saturating_sub(1),
            _ => {}
        }
        most = most.max(deep);
    }
    most
}

/// A value with every colour written as a function said by its number.
fn with_plain_colours(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut rest = value;
    while let Some(open) = rest.find('(') {
        let name_at = rest[..open]
            .rfind(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '_'))
            .map_or(0, |i| i + 1);
        let Some(end) = closing(&rest[open + 1..]) else {
            break;
        };
        let after = open + 1 + end + 1;
        // (An address is no list of values.)
        let hex = colour(&rest[name_at..after], 0).map(hex_of);
        if let Some(hex) = hex {
            out.push_str(&rest[..name_at]);
            out.push_str(&hex);
        } else {
            out.push_str(&rest[..=open]);
            if rest[name_at..open].eq_ignore_ascii_case("url") {
                out.push_str(&rest[open + 1..after]);
            } else {
                out.push_str(&with_plain_colours(&rest[open + 1..after - 1]));
                out.push(')');
            }
        }
        rest = &rest[after..];
    }
    out.push_str(rest);
    out
}

/// A paint: `None` for what is none, `Some(None)` for one the reader takes as
/// it stands, or how it is to be written.
fn paint(value: &str) -> Option<Option<String>> {
    let words = [
        "none",
        "currentcolor",
        "transparent",
        "context-fill",
        "context-stroke",
    ];
    if anywhere(value) || words.iter().any(|w| w.eq_ignore_ascii_case(value)) {
        return Some(None);
    }
    if value.len() > 4 && value.as_bytes()[..4].eq_ignore_ascii_case(b"url(") {
        let end = 4 + closing(&value[4..])? + 1;
        let instead = value[end..].trim();
        if instead.is_empty() {
            return Some(None);
        }
        // (What is taken instead is a colour, and no other address.)
        let word = instead.get(..4).unwrap_or("");
        if word.eq_ignore_ascii_case("url(") {
            return Some(Some(value[..end].to_string()));
        }
        return Some(match paint(instead) {
            Some(None) => None,
            Some(Some(hex)) => Some(format!("{} {hex}", &value[..end])),
            None => Some(value[..end].to_string()),
        });
    }
    // A press's colour beside the screen's, which a browser reads past.
    let lower = value.to_ascii_lowercase();
    if let Some(at) = ["icc-color(", "device-cmyk("]
        .iter()
        .filter_map(|f| lower.find(f))
        .min()
    {
        let screen = value[..at].trim();
        if !screen.is_empty() {
            return paint(screen).map(|p| Some(p.unwrap_or_else(|| screen.to_string())));
        }
    }
    let known = svgtypes::Color::from_str(value).ok();
    let mine = colour(value, 0).map(hex_of);
    // (A function it reads its own way, a part in a hundred among parts of
    // 255, is said by its number.)
    match (known, mine) {
        (Some(c), Some(hex))
            if value.contains('(')
                && hex != hex_of([c.red, c.green, c.blue, c.alpha].map(|v| v as f32 / 255.0)) =>
        {
            Some(Some(hex))
        }
        (Some(_), _) => Some(None),
        (None, hex) => hex.map(Some),
    }
}

fn hex_of([r, g, b, a]: [f32; 4]) -> String {
    let byte = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    let mut hex = format!("#{:02x}{:02x}{:02x}", byte(r), byte(g), byte(b));
    if byte(a) < 255 {
        hex.push_str(&format!("{:02x}", byte(a)));
    }
    hex
}

/// One number of a colour's: `per` is what a hundred per cent of it is.
fn part(text: &str, per: f32) -> Option<f32> {
    let text = text.trim();
    if text.eq_ignore_ascii_case("none") {
        return Some(0.0);
    }
    let v = match text.strip_suffix('%') {
        Some(p) => p.parse::<f32>().ok()? / 100.0 * per,
        None => text.parse::<f32>().ok()?,
    };
    v.is_finite().then_some(v)
}

/// A hue, in degrees.
fn hue(text: &str) -> Option<f32> {
    let text = text.trim().to_ascii_lowercase();
    let (number, by) = [
        ("deg", 1.0),
        ("grad", 0.9),
        ("rad", 180.0 / std::f32::consts::PI),
        ("turn", 360.0),
    ]
    .iter()
    .find_map(|(unit, by)| Some((text.strip_suffix(unit)?.to_string(), *by)))
    .unwrap_or((text, 1.0));
    Some((part(&number, 360.0)? * by).rem_euclid(360.0))
}

/// A colour written as a function, as sRGB's red, green, blue and how much
/// of it there is, each up to one.
fn colour(text: &str, depth: usize) -> Option<[f32; 4]> {
    let text = text.trim();
    if depth > VARIABLES_DEEP {
        return None;
    }
    let Some((name, rest)) = text.split_once('(') else {
        // The one name CSS has that the reader does not.
        if text.eq_ignore_ascii_case("rebeccapurple") {
            return Some([0.4, 0.2, 0.6, 1.0]);
        }
        let c = svgtypes::Color::from_str(text).ok()?;
        return Some([c.red, c.green, c.blue, c.alpha].map(|v| v as f32 / 255.0));
    };
    let inside = rest.strip_suffix(')')?;
    let name = name.trim().to_ascii_lowercase();
    if name == "light-dark" {
        let [light, _] = split_top(inside, ',')[..] else {
            return None;
        };
        return colour(light, depth + 1);
    }
    if inside.contains('(') {
        return None;
    }
    // Three numbers and how much, by commas or by spaces and a slash.
    let (main, last) = match inside.split_once('/') {
        Some((m, a)) => (m, Some(a)),
        None => (inside, None),
    };
    let mut parts: Vec<&str> = if main.contains(',') {
        main.split(',').map(str::trim).collect()
    } else {
        main.split_whitespace().collect()
    };
    let space = (name == "color").then(|| {
        if parts.is_empty() {
            String::new()
        } else {
            parts.remove(0).to_ascii_lowercase()
        }
    });
    let alpha = match (last, parts.len()) {
        (Some(a), 3) => part(a, 1.0)?,
        (None, 4) if main.contains(',') => part(parts.pop()?, 1.0)?,
        (None, 3) => 1.0,
        _ => return None,
    };
    let [a, b, c] = parts[..] else {
        return None;
    };
    let lin = |v: f32| {
        let s = v.abs();
        let l = if s <= 0.04045 {
            s / 12.92
        } else {
            ((s + 0.055) / 1.055).powf(2.4)
        };
        l.copysign(v)
    };
    let shown = |v: f32| {
        if v <= 0.0031308 {
            v * 12.92
        } else {
            1.055 * v.powf(1.0 / 2.4) - 0.055
        }
    };
    let by = |m: [[f32; 3]; 3], v: [f32; 3]| m.map(|r| r[0] * v[0] + r[1] * v[1] + r[2] * v[2]);
    let from_xyz = [
        [3.240_97, -1.537_383_2, -0.498_610_76],
        [-0.969_243_65, 1.875_967_5, 0.041_555_06],
        [0.055_630_08, -0.203_976_96, 1.056_971_5],
    ];
    let polar = |chroma: f32, hue: f32| {
        let (s, c) = hue.to_radians().sin_cos();
        [chroma * c, chroma * s]
    };
    let from_lab = |l: f32, [a, b]: [f32; 2]| {
        let fy = (l.clamp(0.0, 100.0) + 16.0) / 116.0;
        let (fx, fz) = (fy + a / 500.0, fy - b / 200.0);
        let back = |f: f32| {
            if f.powi(3) > 216.0 / 24389.0 {
                f.powi(3)
            } else {
                (116.0 * f - 16.0) / (24389.0 / 27.0)
            }
        };
        let white = [0.964_295_7, 1.0, 0.825_104_6];
        let there = [back(fx) * white[0], back(fy), back(fz) * white[2]];
        // From the press's daylight to the screen's.
        let xyz = by(
            [
                [0.955_473_4, -0.023_098_46, 0.063_259_24],
                [-0.028_369_71, 1.009_995_4, 0.021_041_44],
                [0.012_314_01, -0.020_507_65, 1.330_366],
            ],
            there,
        );
        by(from_xyz, xyz).map(shown)
    };
    let from_oklab = |l: f32, [a, b]: [f32; 2]| {
        let l = l.clamp(0.0, 1.0);
        let lms = by(
            [
                [1.0, 0.396_337_78, 0.215_803_76],
                [1.0, -0.105_561_346, -0.063_854_17],
                [1.0, -0.089_484_18, -1.291_485_5],
            ],
            [l, a, b],
        )
        .map(|v| v.powi(3));
        by(
            [
                [4.076_741_7, -3.307_711_6, 0.230_969_94],
                [-1.268_438, 2.609_757_4, -0.341_319_4],
                [-0.004_196_086_3, -0.703_418_6, 1.707_614_7],
            ],
            lms,
        )
        .map(shown)
    };
    let turned = |h: f32, low: f32, high: f32| {
        // Red, green and blue each a third of a turn on.
        [0.0f32, 8.0, 4.0].map(|n| {
            let k = (n + h / 30.0) % 12.0;
            let t = (k - 3.0).min(9.0 - k).clamp(-1.0, 1.0);
            high - (high - low) * (t + 1.0) / 2.0
        })
    };
    let rgb = match name.as_str() {
        "rgb" | "rgba" => [part(a, 255.0)?, part(b, 255.0)?, part(c, 255.0)?].map(|v| v / 255.0),
        "hsl" | "hsla" => {
            let (h, s) = (hue(a)?, part(b, 100.0)?.clamp(0.0, 100.0) / 100.0);
            let l = part(c, 100.0)?.clamp(0.0, 100.0) / 100.0;
            let chroma = s * l.min(1.0 - l);
            turned(h, l - chroma, l + chroma)
        }
        "hwb" => {
            let (h, w) = (hue(a)?, part(b, 100.0)?.max(0.0) / 100.0);
            let k = part(c, 100.0)?.max(0.0) / 100.0;
            if w + k >= 1.0 {
                [w / (w + k); 3]
            } else {
                turned(h, w, 1.0 - k)
            }
        }
        "lab" => from_lab(part(a, 100.0)?, [part(b, 125.0)?, part(c, 125.0)?]),
        "lch" => from_lab(part(a, 100.0)?, polar(part(b, 150.0)?.max(0.0), hue(c)?)),
        "oklab" => from_oklab(part(a, 1.0)?, [part(b, 0.4)?, part(c, 0.4)?]),
        "oklch" => from_oklab(part(a, 1.0)?, polar(part(b, 0.4)?.max(0.0), hue(c)?)),
        "color" => {
            let v = [part(a, 1.0)?, part(b, 1.0)?, part(c, 1.0)?];
            match space?.as_str() {
                "srgb" => v,
                "srgb-linear" => v.map(shown),
                "display-p3" => by(
                    [
                        [1.224_940_2, -0.224_940_18, 0.0],
                        [-0.042_056_955, 1.042_056_9, 0.0],
                        [-0.019_637_555, -0.078_636_04, 1.098_273_6],
                    ],
                    v.map(lin),
                )
                .map(shown),
                "xyz" | "xyz-d65" => by(from_xyz, v).map(shown),
                _ => return None,
            }
        }
        _ => return None,
    };
    let [r, g, b] = rgb.map(|v| v.clamp(0.0, 1.0));
    Some([r, g, b, alpha.clamp(0.0, 1.0)])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(css: &str) -> String {
        colour(css, 0).map_or("none".into(), hex_of)
    }

    /// The newer colours come out as a browser draws them (Chromium's
    /// answers).
    #[test]
    fn newer_colours_are_a_browsers() {
        for (css, want) in [
            ("rgb(255 136 0 / 50%)", "#ff880080"),
            ("rgba(255, 136, 0, 50%)", "#ff880080"),
            ("hsl(120deg 100% 50%)", "#00ff00"),
            ("hsl(0.5turn 100% 25%)", "#008080"),
            ("hsl(30 50% 40%)", "#996633"),
            ("hwb(194 0% 0%)", "#00c3ff"),
            ("hwb(0 60% 60%)", "#808080"),
            ("lab(50% 40 59.5)", "#bf5700"),
            ("lab(29% 39 20)", "#7c2328"),
            ("lch(52.2% 72.2 50)", "#cd561a"),
            ("lch(70% 40 200deg)", "#26bec3"),
            ("oklab(59% 0.1 0.1)", "#c05d2b"),
            ("oklch(40% 0.268735435 34.568626)", "#ac0000"),
            ("oklch(0.7 0.1 30)", "#d58679"),
            ("color(srgb 1 0.5 0)", "#ff8000"),
            ("color(display-p3 1 0 0)", "#ff0000"),
            ("color(display-p3 0.2 0.6 0.3)", "#009c42"),
            ("color(srgb-linear 0.5 0.2 0.1)", "#bc7c59"),
            ("color(xyz 0.3 0.4 0.2)", "#8bb66b"),
            ("color(display-p3 0.5 0.5 0.5 / .5)", "#80808080"),
            ("light-dark(rgb(1, 2, 3), white)", "#010203"),
            ("rebeccapurple", "#663399"),
            ("rgb(78% 160 188)", "#c7a0bc"),
            ("hsl(27 57% 9)", "#24160a"),
            ("color-mix(in srgb, red, blue)", "none"),
            ("bogus", "none"),
        ] {
            let got = hex(css);
            let close = want.starts_with('#')
                && got.len() == want.len()
                && (1..got.len()).step_by(2).all(|i| {
                    let n = |s: &str| i32::from_str_radix(&s[i..i + 2], 16).unwrap_or(-9);
                    (n(&got) - n(want)).abs() <= 2
                });
            assert!(close || got == want, "{css}: {got}, not {want}");
        }
    }

    /// One made to be read for ever, or to run the reader out of its stack,
    /// is neither.
    #[test]
    fn a_style_made_to_hang_the_reader_does_not() {
        let nested = format!("fill:{}red{}", "a(".repeat(50_000), ")".repeat(50_000));
        let over = format!("--a:{};fill:var(--a,#080)", "var(--a,)".repeat(14));
        let many = format!("fill:{}", "url(#a)".repeat(50_000));
        let deep = format!(
            "fill:{}red{}",
            "var(--n,".repeat(50_000),
            ")".repeat(50_000)
        );
        for style in [nested, over, many, deep] {
            let svg =
                format!(r#"<svg xmlns="http://www.w3.org/2000/svg"><rect style="{style}"/></svg>"#);
            let (put, _) = as_read(svg.as_bytes());
            assert!(put.is_some_and(|p| p.len() < 400), "{}", &style[..20]);
        }
    }

    /// Each style as the reader is given it.
    #[test]
    fn a_style_is_put_as_the_reader_takes_it() {
        let put = |css: &str| {
            let mut unread = false;
            let said = |v: &str| (v == "--a").then(|| "#123456".to_string());
            rewritten(css, true, &mut |n, v| declared(n, v, &said, &mut unread))
                .unwrap_or_else(|| css.to_string())
        };
        for (css, want) in [
            (
                "filter:drop-shadow(0 4px 6px rgba(0,0,0,.4));fill:#33aaff",
                "filter:drop-shadow(0 4px 6px #00000066);fill:#33aaff",
            ),
            ("fill:red;fill:nonsense(3)", "fill:red;"),
            ("fill:nonsense(3);;x:3", "x:3"),
            ("fill:bogus", ""),
            ("opacity:.5;opacity:bad", "opacity:.5;"),
            ("fill:var(--a)!important", "fill:#123456 !important"),
            ("fill:var(--b, var(--c, blue))", "fill:blue"),
            ("width:calc((1px + 2px) * 2);x:3", "x:3"),
            ("fill:url(#g) hwb(0 0% 0%)", "fill:url(#g) #ff0000"),
            ("fill:url(#g)", "fill:url(#g)"),
            ("fill:url(#g) rebeccapurple", "fill:url(#g) #663399"),
            ("stroke:VAR(--a)", "stroke:#123456"),
            ("fill:rgb(1, 2, 3)", "fill:rgb(1, 2, 3)"),
            ("fill:red icc-color(a, 1, 2)", "fill:red"),
            ("fill:;stroke:red", "stroke:red"),
            ("fill:/* a;b */ red;x:1", "fill:/* a;b */ red;x:1"),
            ("font:12px/1.5 Arial;fill:red", "font:12px Arial;fill:red"),
        ] {
            assert_eq!(put(css), want, "{css}");
        }
    }

    /// A selector the reader does not take leaves its rule to the others:
    /// the whole rule went, and with it a diagram's arrows.
    #[test]
    fn a_rule_keeps_the_selectors_that_are_read() {
        assert_eq!(
            read_of(r#".a rect, [id$="-x,y"] path , #b"#).as_deref(),
            Some(".a rect, #b")
        );
        assert_eq!(read_of(".a, .b"), None);
        assert_eq!(read_of(r#"[id$="x"]"#), None);
        let svg = r#"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="20"><style>.a, [id*="q"] path { fill: #ff0000 }</style><rect class="a" width="20" height="20"/></svg>"#;
        let read = String::from_utf8(as_read(svg.as_bytes()).0.unwrap()).unwrap();
        assert!(
            read.contains("<style>.a{") && !read.contains("*="),
            "{read}"
        );
    }
}
