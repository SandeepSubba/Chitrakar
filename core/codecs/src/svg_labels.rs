//! The words a drawing keeps as a page's own markup (`<foreignObject>`),
//! said as text the reader can set.
//!
//! Mermaid writes every label so, and draw.io every one with a text beside
//! it, cut short, for programs that cannot read the first. The reader here
//! passes a `<foreignObject>` over: a flowchart came in as empty boxes, or
//! with "Lamp plu..." for "Lamp plugged in?", and nothing was said. Each is
//! put in as lines of text where its box lays them; what is not words in it
//! (a formula's layout, a picture) is not.

use chitrakar_doc::TextSpec;
use usvg::roxmltree::{Document, Node, ParsingOptions};

/// What a label says and how it is set, as far as is read.
struct Label {
    lines: Vec<String>,
    size: Option<f32>,
    family: Option<String>,
    colour: Option<String>,
    bold: bool,
    italic: bool,
    /// Whether its lines may be broken to its box.
    wraps: bool,
    /// The height of a line in sizes.
    leading: f32,
    /// Where in its box a line stands: 0 at the start, 1 at the end.
    across: f32,
}

/// The file with its labels as text; `None` where it has none to read.
pub(crate) fn labels_read(data: &[u8]) -> Option<Vec<u8>> {
    let text = std::str::from_utf8(data).ok()?;
    if !text.contains("<foreignObject") {
        return None;
    }
    let options = ParsingOptions {
        allow_dtd: true,
        ..Default::default()
    };
    let doc = Document::parse_with_options(text, options).ok()?;
    let mut edits: Vec<(std::ops::Range<usize>, String)> = Vec::new();
    for at in doc
        .descendants()
        .filter(|n| n.is_element() && n.tag_name().name() == "foreignObject")
    {
        // (Illustrator keeps a copy of its own file in one, which is no label.)
        if at.attribute("requiredExtensions").is_some()
            || at
                .ancestors()
                .skip(1)
                .any(|a| a.tag_name().name() == "foreignObject")
        {
            continue;
        }
        let Some(label) = read(at) else { continue };
        let Some(set) = laid(at, &label) else {
            continue;
        };
        // In a switch, in place of what stands there for a reader that
        // cannot read it.
        let whole = at
            .parent()
            .filter(|p| p.is_element() && p.tag_name().name() == "switch")
            .unwrap_or(at);
        edits.push((whole.range(), set));
    }
    if edits.is_empty() {
        return None;
    }
    edits.sort_by_key(|(at, _)| at.start);
    let mut out = String::with_capacity(text.len());
    let mut upto = 0;
    for (at, said) in edits {
        if at.start < upto {
            continue;
        }
        out.push_str(&text[upto..at.start]);
        out.push_str(&said);
        upto = at.end;
    }
    out.push_str(&text[upto..]);
    Some(out.into_bytes())
}

/// A property of an element's own style, lower case and without its unit's
/// room round it.
fn styled<'a>(node: Node<'a, '_>, what: &str) -> Option<&'a str> {
    node.attribute("style")?.split(';').rev().find_map(|d| {
        let (name, value) = d.split_once(':')?;
        (name.trim().eq_ignore_ascii_case(what))
            .then(|| value.trim().trim_end_matches("!important").trim())
    })
}

/// A length in pixels.
fn length(value: &str) -> Option<f32> {
    let v = value.trim();
    let digits = v
        .find(|c: char| !(c.is_ascii_digit() || matches!(c, '.' | '-' | '+')))
        .unwrap_or(v.len());
    let n: f32 = v[..digits].parse().ok()?;
    let k = match v[digits..].trim() {
        "" | "px" => 1.0,
        "pt" => 4.0 / 3.0,
        "em" | "rem" => 16.0,
        _ => return None,
    };
    let n = n * k;
    (n.is_finite() && n.abs() < 1e7).then_some(n)
}

fn is_block(name: &str) -> bool {
    matches!(
        name,
        "div"
            | "p"
            | "li"
            | "ul"
            | "ol"
            | "tr"
            | "table"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "pre"
            | "section"
            | "blockquote"
            | "hr"
    )
}

fn read(at: Node) -> Option<Label> {
    let mut lines = vec![String::new()];
    let mut first = None;
    fn walk<'a, 'i>(
        at: Node<'a, 'i>,
        lines: &mut Vec<String>,
        first: &mut Option<Node<'a, 'i>>,
        depth: u32,
    ) {
        if depth > 200 {
            return;
        }
        for child in at.children() {
            if child.is_text() {
                for (k, word) in child
                    .text()
                    .unwrap_or("")
                    .split(char::is_whitespace)
                    .enumerate()
                {
                    let line = lines.last_mut().unwrap();
                    if k > 0 && !line.is_empty() && !line.ends_with(' ') {
                        line.push(' ');
                    }
                    line.push_str(word);
                    if !word.is_empty() && first.is_none() {
                        *first = Some(at);
                    }
                }
                continue;
            }
            if !child.is_element() {
                continue;
            }
            let name = child.tag_name().name();
            if matches!(
                name,
                "style" | "script" | "title" | "annotation" | "svg" | "head"
            ) || styled(child, "display") == Some("none")
            {
                continue;
            }
            if name == "br" {
                lines.push(String::new());
                continue;
            }
            let breaks = is_block(name);
            if breaks && !lines.last().unwrap().trim().is_empty() {
                lines.push(String::new());
            }
            walk(child, lines, first, depth + 1);
            if breaks && !lines.last().unwrap().trim().is_empty() {
                lines.push(String::new());
            }
        }
    }
    walk(at, &mut lines, &mut first, 0);
    let mut lines: Vec<String> = lines.iter().map(|l| l.trim().to_string()).collect();
    while lines.last().is_some_and(|l| l.is_empty()) {
        lines.pop();
    }
    while lines.first().is_some_and(|l| l.is_empty()) {
        lines.remove(0);
    }
    let first = first?;
    if lines.is_empty() || lines.iter().map(|l| l.len()).sum::<usize>() > 20_000 {
        return None;
    }
    // Each thing said by the nearest round the first of the words.
    let said = |what: &str| {
        first
            .ancestors()
            .take_while(|a| *a != at)
            .find_map(|a| styled(a, what))
    };
    let tagged = |names: [&str; 2]| {
        first
            .ancestors()
            .take_while(|a| *a != at)
            .any(|a| names.contains(&a.tag_name().name()))
    };
    let heavy =
        |w: &str| matches!(w, "bold" | "bolder") || w.parse::<u32>().is_ok_and(|n| n >= 600);
    let across = match said("text-align").unwrap_or("") {
        "center" => 0.5,
        "right" | "end" => 1.0,
        _ => match said("justify-content").unwrap_or("") {
            j if j.ends_with("center") => 0.5,
            j if j.ends_with("end") || j.ends_with("right") => 1.0,
            _ => 0.0,
        },
    };
    let size = said("font-size").and_then(length).filter(|s| *s > 0.1);
    let leading = said("line-height")
        .and_then(|l| {
            l.parse::<f32>().ok().or_else(|| {
                let px = length(l)?;
                Some(px / size.unwrap_or(16.0))
            })
        })
        .filter(|l| (0.5..=5.0).contains(l))
        .unwrap_or(1.2);
    Some(Label {
        size,
        family: said("font-family").map(str::to_string),
        colour: said("color").map(str::to_string),
        bold: said("font-weight").map_or_else(|| tagged(["b", "strong"]), heavy),
        italic: said("font-style").map_or_else(|| tagged(["i", "em"]), |s| s != "normal"),
        wraps: !matches!(said("white-space").unwrap_or(""), "nowrap" | "pre"),
        leading,
        across,
        lines,
    })
}

/// How wide a line is set at `size`, near enough to break it by.
fn wide(line: &str, size: f32, bold: bool) -> f32 {
    let Ok(mut spec) = serde_json::from_str::<TextSpec>(
        r#"{"text":"","size":100,"fill":{"Srgb":{"r":0,"g":0,"b":0,"a":1}}}"#,
    ) else {
        return 0.0;
    };
    spec.text = line.to_string();
    spec.bold = bold;
    let em = chitrakar_render::text::em_of(&spec).max(1.0);
    chitrakar_render::text::measure(&spec).0 * size / em
}

/// The lines as `<text>`, where the label's box puts them.
fn laid(at: Node, label: &Label) -> Option<String> {
    // The size it takes from what it is in, where it says none.
    let size = label.size.or_else(|| {
        at.ancestors().find_map(|a| {
            styled(a, "font-size")
                .or_else(|| a.attribute("font-size"))
                .and_then(length)
        })
    });
    let em = size.unwrap_or(16.0);
    let own = |name: &str| at.attribute(name).and_then(length);
    let (x, y) = (own("x").unwrap_or(0.0), own("y").unwrap_or(0.0));
    // draw.io's box is the whole drawing, and its first element's margin
    // and padding say where the label is: a line to stand on, under, or
    // about, and how wide it may be.
    let first = at.children().find(|c| c.is_element());
    let hung = first.and_then(|d| {
        let down = styled(d, "padding-top").and_then(length)?;
        let along = styled(d, "margin-left").and_then(length)?;
        let room = styled(d, "width").and_then(length).unwrap_or(0.0);
        let by = |what: &str| match styled(d, what).unwrap_or("") {
            v if v.ends_with("center") => 0.5,
            v if v.ends_with("flex-end") || v.ends_with(" end") => 1.0,
            _ => 0.0,
        };
        Some((
            x + along,
            y + down,
            room,
            by("justify-content"),
            by("align-items"),
        ))
    });
    let (room, height) = match hung {
        Some((_, _, room, _, _)) => (room, None),
        None => (own("width").unwrap_or(0.0), own("height")),
    };
    let mut lines: Vec<String> = Vec::new();
    for line in &label.lines {
        // (A hair more than its room: it is measured in another face than
        // it was laid out in.)
        if !label.wraps || room < em || wide(line, em, label.bold) <= room * 1.12 {
            lines.push(line.clone());
            continue;
        }
        let mut now = String::new();
        for word in line.split_whitespace() {
            let longer = if now.is_empty() {
                word.to_string()
            } else {
                format!("{now} {word}")
            };
            if now.is_empty() || wide(&longer, em, label.bold) <= room * 1.06 {
                now = longer;
            } else {
                lines.push(std::mem::replace(&mut now, word.to_string()));
            }
        }
        lines.push(now);
    }
    let step = em * label.leading;
    let tall = step * lines.len() as f32;
    let (left, top, across) = match hung {
        Some((left, down, room, across, over)) => {
            (left + room * across, down - tall * over, across)
        }
        None => {
            // A box a little shorter than the lines it was made for is
            // filled from its middle.
            let spare = height.map_or(0.0, |h| h - tall);
            let down = if spare < 0.0 || spare < step * 0.6 {
                spare / 2.0
            } else {
                0.0
            };
            (x + room * label.across, y + down, label.across)
        }
    };
    let escaped = |v: &str| {
        v.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
            .replace('"', "&quot;")
    };
    let anchor = if across == 0.5 {
        "middle"
    } else if across == 1.0 {
        "end"
    } else {
        "start"
    };
    let mut out = format!("<text xml:space=\"preserve\" text-anchor=\"{anchor}\" stroke=\"none\"");
    let mut css = String::new();
    if let Some(s) = size {
        css.push_str(&format!("font-size:{s}px;"));
    }
    if let Some(f) = &label.family {
        css.push_str(&format!("font-family:{f};"));
    }
    if let Some(c) = &label.colour {
        css.push_str(&format!("fill:{c};"));
    }
    if label.bold {
        css.push_str("font-weight:bold;");
    }
    if label.italic {
        css.push_str("font-style:italic;");
    }
    if !css.is_empty() {
        out.push_str(&format!(" style=\"{}\"", escaped(&css)));
    }
    out.push('>');
    for (k, line) in lines.iter().enumerate().filter(|(_, l)| !l.is_empty()) {
        // The letters about the middle of their line.
        let base = top + step * (k as f32 + 0.5) + em * 0.345;
        out.push_str(&format!(
            "<tspan x=\"{left}\" y=\"{base}\">{}</tspan>",
            escaped(line)
        ));
    }
    out.push_str("</text>");
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(body: &str) -> String {
        let svg = format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 300 200">{body}</svg>"##
        );
        labels_read(svg.as_bytes())
            .map(|b| String::from_utf8(b).unwrap())
            .unwrap_or_default()
    }

    /// A label in the page's own markup comes in as the words it says, where
    /// its box puts them, in the size and colour it says.
    #[test]
    fn a_diagrams_labels_are_its_words() {
        const HTML: &str = r##"xmlns="http://www.w3.org/1999/xhtml""##;
        // As Mermaid writes them.
        let said = read(&format!(
            r##"<g transform="translate(20 30)"><foreignObject width="80" height="24"><div {HTML} style="display: table-cell; white-space: nowrap; line-height: 1.5; text-align: center;"><span class="nodeLabel"><p>Fix &amp; go</p></span></div></foreignObject></g>"##
        ));
        assert!(
            said.contains(r##"<tspan x="40" y="17.52">Fix &amp; go</tspan>"##),
            "{said}"
        );
        assert!(said.contains("text-anchor=\"middle\"") && !said.contains("foreignObject"));
        // As draw.io does, with the short one for others beside it: broken to
        // its width, about its middle.
        let said = read(&format!(
            r##"<switch><foreignObject width="100%" height="100%" style="overflow: visible"><div {HTML} style="display: flex; align-items: unsafe center; justify-content: unsafe center; width: 78px; height: 1px; padding-top: 130px; margin-left: 21px;"><div style="font-size: 0px; text-align: center;"><div style="display: inline-block; font-size: 12px; font-family: Helvetica; color: rgb(9, 0, 0); line-height: 1.2; white-space: normal;">Lamp plugged in?<br/><b>Now</b></div></div></div></foreignObject><text x="60" y="134">Lamp...</text></switch>"##
        ));
        assert!(
            !said.contains("Lamp...") && !said.contains("switch"),
            "{said}"
        );
        assert!(
            said.contains(">Lamp</tspan>")
                && said.contains(">plugged in?</tspan>")
                && said.contains(">Now</tspan>"),
            "{said}"
        );
        assert!(said.contains("font-size:12px;font-family:Helvetica;fill:rgb(9, 0, 0);"));
        assert!(said.contains(r##"x="60""##));
        // Nothing in it to say, or another program's own file: left alone.
        assert_eq!(
            read(&format!(
                r##"<foreignObject width="9" height="9"><div {HTML}> </div></foreignObject>"##
            )),
            ""
        );
        assert_eq!(
            read(r##"<foreignObject requiredExtensions="x"><p>abc</p></foreignObject>"##),
            ""
        );
        // And what comes in is drawn.
        let svg = format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 300 200"><foreignObject width="80" height="24"><p {HTML}>Words</p></foreignObject></svg>"##
        );
        assert!(crate::svg_import::import_svg(svg.as_bytes()).is_ok());
    }
}
