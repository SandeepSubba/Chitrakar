//! Copied layers handed from one open page to another.
//!
//! Each browser tab has an engine of its own, and so a clipboard of its own.
//! What was copied in one is asked for by the other: told as text what the
//! layers are (`told`), then each picture and raw file by itself (`part`),
//! so that no page holds more than one of them twice.

use super::*;
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize)]
struct Layer {
    id: NodeId,
    node: Node,
    children: Vec<Layer>,
    space: Transform,
    framed: bool,
}

#[derive(Serialize, Deserialize)]
struct Picture {
    id: String,
    width: u32,
    height: u32,
    #[serde(default)]
    capture: Option<chitrakar_doc::Capture>,
    /// Which of the originals its inks are (`Resource::inks`).
    #[serde(default)]
    inks: Option<String>,
    /// Still the PNG its file had, too large to open (`Document::unread`).
    #[serde(default)]
    unread: bool,
}

#[derive(Serialize, Deserialize)]
struct Told {
    layers: Vec<Layer>,
    pictures: Vec<Picture>,
    originals: Vec<String>,
    /// The faces its words are set in that are not the editor's own.
    #[serde(default)]
    faces: Vec<String>,
    region: bool,
}

/// What is being taken in, until all of it has come.
struct Coming {
    told: Told,
    parts: Vec<Vec<u8>>,
}

thread_local! {
    static COMING: std::cell::RefCell<Option<Coming>> = const { std::cell::RefCell::new(None) };
}

fn tell(clip: &ClipNode) -> Layer {
    Layer {
        id: clip.id,
        node: clip.node.clone(),
        children: clip.children.iter().map(tell).collect(),
        space: clip.space,
        framed: clip.framed,
    }
}

/// The faces copied words are set in, but for those every page has.
fn faces(clip: &Clipboard) -> Vec<(String, &'static [u8])> {
    fn walk(layer: &ClipNode, names: &mut std::collections::BTreeSet<String>) {
        if let NodeKind::Text(spec) = &layer.node.kind {
            names.extend(chitrakar_render::text::faces_used(spec));
        }
        for child in &layer.children {
            walk(child, names);
        }
    }
    let mut names = std::collections::BTreeSet::new();
    for root in &clip.roots {
        walk(root, &mut names);
    }
    chitrakar_render::text::registered()
        .into_iter()
        .filter(|(name, _)| names.contains(name) && !name.starts_with("DejaVu"))
        .collect()
}

fn hear(layer: Layer) -> ClipNode {
    ClipNode {
        id: layer.id,
        node: layer.node,
        children: layer.children.into_iter().map(hear).collect(),
        space: layer.space,
        framed: layer.framed,
    }
}

/// What is on this page's clipboard, as text, and how many parts go with it;
/// nothing where nothing is.
pub fn told() -> Option<String> {
    CLIPBOARD.with(|c| {
        let c = c.borrow();
        let clip = c.as_ref()?;
        let read = clip.resources.iter().map(|p| Picture {
            id: p.id.clone(),
            width: p.width,
            height: p.height,
            capture: p.capture.clone(),
            inks: p.inks.clone(),
            unread: false,
        });
        let unread = clip.unread.iter().map(|(id, width, height, _)| Picture {
            id: id.clone(),
            width: *width,
            height: *height,
            capture: None,
            inks: None,
            unread: true,
        });
        serde_json::to_string(&Told {
            layers: clip.roots.iter().map(tell).collect(),
            pictures: read.chain(unread).collect(),
            originals: clip.originals.iter().map(|o| o.0.clone()).collect(),
            faces: faces(clip).into_iter().map(|f| f.0).collect(),
            region: clip.region,
        })
        .ok()
    })
}

/// How many parts there are: the pictures, the unread ones, the raw files,
/// the faces.
pub fn parts() -> usize {
    CLIPBOARD.with(|c| {
        c.borrow().as_ref().map_or(0, |clip| {
            clip.resources.len() + clip.unread.len() + clip.originals.len() + faces(clip).len()
        })
    })
}

/// One of them, in that order.
pub fn part(mut at: usize) -> Option<Vec<u8>> {
    CLIPBOARD.with(|c| {
        let c = c.borrow();
        let clip = c.as_ref()?;
        if let Some(p) = clip.resources.get(at) {
            return Some(p.rgba8.to_vec());
        }
        at -= clip.resources.len();
        if let Some(u) = clip.unread.get(at) {
            return Some(u.3.to_vec());
        }
        at -= clip.unread.len();
        if let Some(o) = clip.originals.get(at) {
            return Some(o.1.to_vec());
        }
        at -= clip.originals.len();
        faces(clip).get(at).map(|f| f.1.to_vec())
    })
}

fn wrong(why: &str) -> EngineError {
    EngineError::BadCommand(why.into())
}

/// Begin taking in what another page has told.
pub fn hear_of(json: &str) -> Result<(), EngineError> {
    let told: Told = serde_json::from_str(json)
        .map_err(|_| wrong("the other tab is of another version of the editor: reload both"))?;
    if told.layers.is_empty() {
        return Err(wrong("nothing to paste"));
    }
    COMING.with(|c| {
        *c.borrow_mut() = Some(Coming {
            told,
            parts: Vec::new(),
        })
    });
    Ok(())
}

/// The next part of it.
pub fn take_part(bytes: Vec<u8>) -> Result<(), EngineError> {
    COMING.with(|c| {
        c.borrow_mut()
            .as_mut()
            .ok_or_else(|| wrong("nothing is being pasted"))?
            .parts
            .push(bytes);
        Ok(())
    })
}

/// All of it here: put on this page's clipboard, in place of what was.
pub fn all_here() -> Result<(), EngineError> {
    let Coming { told, parts } = COMING
        .with(|c| c.borrow_mut().take())
        .ok_or_else(|| wrong("nothing is being pasted"))?;
    if parts.len() != told.pictures.len() + told.originals.len() + told.faces.len() {
        return Err(wrong("not all of the pictures came"));
    }
    let mut parts = parts.into_iter();
    let (mut resources, mut unread) = (Vec::new(), Vec::new());
    for p in told.pictures {
        let bytes = parts.next().unwrap_or_default();
        if p.unread {
            unread.push((p.id, p.width, p.height, std::sync::Arc::new(bytes)));
            continue;
        }
        if bytes.len() as u64 != p.width as u64 * p.height as u64 * 4 {
            return Err(wrong("a picture did not come whole"));
        }
        resources.push(ClippedPicture {
            id: p.id,
            width: p.width,
            height: p.height,
            rgba8: std::sync::Arc::new(bytes),
            capture: p.capture,
            inks: p.inks,
        });
    }
    let originals = told
        .originals
        .into_iter()
        .zip(parts.by_ref())
        .map(|(name, bytes)| (name, bytes.into()))
        .collect();
    // One this page has under that name is its own; one it cannot read is
    // left out, and the words say in the panel what they lack.
    let here: Vec<String> = chitrakar_render::text::registered()
        .into_iter()
        .map(|f| f.0)
        .collect();
    for (name, bytes) in told.faces.into_iter().zip(parts) {
        if !here.contains(&name) {
            let _ = chitrakar_render::text::register_font(&name, bytes);
        }
    }
    CLIPBOARD.with(|c| {
        *c.borrow_mut() = Some(Clipboard {
            roots: told.layers.into_iter().map(hear).collect(),
            resources,
            unread,
            originals,
            // No document of this page's: each page counts its own.
            from: u64::MAX,
            followed: Default::default(),
            styles: Default::default(),
            region: told.region,
        })
    });
    Ok(())
}

/// Let go of what was coming, the other page having stopped answering.
pub fn stop() {
    COMING.with(|c| *c.borrow_mut() = None);
}
