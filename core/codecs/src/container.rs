//! The `.chitra` document container: a ZIP with a versioned JSON manifest
//! and (as they arrive) embedded source resources, ICC profiles, and
//! thumbnails (docs/PLAN.md §2).

use chitrakar_doc::Document;
use serde::{Deserialize, Serialize};
use std::io::{Cursor, Read, Write};
use zip::write::SimpleFileOptions;
use zip::{ZipArchive, ZipWriter};

/// Bumped on breaking manifest-schema changes; readers refuse newer majors.
pub const FORMAT_VERSION: u32 = 2;

/// The last version whose copies said stand-ins as *positions* among the
/// original's layers rather than as the layers themselves. Both are lists
/// of numbers in the JSON, so the version is the only thing that says
/// which a file meant.
const STAND_INS_BY_POSITION_THROUGH: u32 = 1;

const MANIFEST_PATH: &str = "manifest.json";

/// The most a manifest may be, written or read.
const MANIFEST_MOST: u64 = 512 << 20;

#[derive(Debug, thiserror::Error)]
pub enum ContainerError {
    #[error("zip error: {0}")]
    Zip(#[from] zip::result::ZipError),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("manifest error: {0}")]
    Manifest(#[from] serde_json::Error),
    #[error("made by a newer version of the editor (its format is {found}; this one reads up to {supported}): open it in that version, or update this one")]
    UnsupportedVersion { found: u32, supported: u32 },
    #[error("{}", bad_canvas(*width, *height))]
    BadCanvas { width: u32, height: u32 },
    /// The layers a file names and what it says each group holds are two
    /// separate lists, and they can disagree in ways no document this
    /// editor makes ever does.
    #[error("that file's layers do not make sense together: {0}")]
    BadStructure(chitrakar_doc::DocError),
    #[error("that file holds a number past what the editor can hold, so it is damaged")]
    PastSinglePrecision,
    #[error("the list of its layers is not text the editor can read (UTF-8), so it is damaged, or was saved again by another program")]
    NotText,
    #[error("that file numbers its layers past what the editor can count")]
    IdsTooLarge,
}

/// Whether any number in a manifest is past what single precision holds.
/// Every number a document keeps as a fraction is single precision, and
/// no count or size it keeps comes near.
fn past_f32(json: &str) -> Result<bool, serde_json::Error> {
    serde_json::from_str::<PastF32>(json).map(|PastF32(past)| past)
}

/// Whether any number in a piece of JSON is past single precision, read
/// as it goes by and kept nowhere. Read into a tree first, a manifest of
/// a quarter of a gigabyte — an unknown field of noughts, 255 KB zipped —
/// became one ten times its size, and the engine stopped.
struct PastF32(bool);

impl<'de> Deserialize<'de> for PastF32 {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Look;
        impl<'de> serde::de::Visitor<'de> for Look {
            type Value = PastF32;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("JSON")
            }
            fn visit_f64<E>(self, v: f64) -> Result<PastF32, E> {
                Ok(PastF32(v.abs() > f32::MAX as f64))
            }
            fn visit_i64<E>(self, _: i64) -> Result<PastF32, E> {
                Ok(PastF32(false))
            }
            fn visit_u64<E>(self, _: u64) -> Result<PastF32, E> {
                Ok(PastF32(false))
            }
            fn visit_bool<E>(self, _: bool) -> Result<PastF32, E> {
                Ok(PastF32(false))
            }
            fn visit_str<E>(self, _: &str) -> Result<PastF32, E> {
                Ok(PastF32(false))
            }
            fn visit_unit<E>(self) -> Result<PastF32, E> {
                Ok(PastF32(false))
            }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<PastF32, A::Error> {
                let mut past = false;
                while let Some(PastF32(p)) = seq.next_element()? {
                    past |= p;
                }
                Ok(PastF32(past))
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<PastF32, A::Error> {
                let mut past = false;
                while let Some((serde::de::IgnoredAny, PastF32(p))) = map.next_entry()? {
                    past |= p;
                }
                Ok(PastF32(past))
            }
        }
        d.deserialize_any(Look)
    }
}

/// The version a manifest says, read past everything else in it.
#[derive(Deserialize)]
struct VersionSaid {
    #[serde(default)]
    format_version: Option<serde_json::Value>,
}

/// Whether a zip entry unpacks to more than any file of its kind could
/// be packed from: past 16 MB, and over thirty times what it was packed
/// to. A camera's raw file and a face are packed already, or nearly; a
/// megabyte of deflate that is a gigabyte of noughts is neither, and was
/// read to its end before its bytes were found to be no file at all.
/// Whether the first bytes of a PNG are its signature and a header of
/// this size (either way round, as `says_size` takes it).
fn png_header_says(head: &[u8], width: u32, height: u32) -> bool {
    if head.len() < 24 || &head[..8] != b"\x89PNG\r\n\x1a\n" || &head[12..16] != b"IHDR" {
        return false;
    }
    let w = u32::from_be_bytes([head[16], head[17], head[18], head[19]]);
    let h = u32::from_be_bytes([head[20], head[21], head[22], head[23]]);
    (w, h) == (width, height) || (h, w) == (width, height)
}

fn bombed(entry: &zip::read::ZipFile<'_>) -> bool {
    entry.size() > 16 << 20 && entry.size() / entry.compressed_size().max(1) > 30
}

/// What is wrong with a page a file says it has: none at all, or more
/// than can be drawn. A page with no width was said to be too large.
fn bad_canvas(width: u32, height: u32) -> String {
    if width == 0 || height == 0 {
        format!("that file says its page is {width} × {height}, which is no page at all")
    } else {
        format!("that file says its page is {width} × {height}, which is more than can be drawn")
    }
}

#[derive(Serialize, Deserialize)]
struct Manifest {
    format_version: u32,
    document: Document,
    /// Faces the document's text is set in, carried under `fonts/` so it
    /// reads the same wherever it is opened. Additive: an older reader
    /// ignores the field and the entries alike.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    fonts: Vec<EmbeddedFont>,
}

/// The manifest as it is written: the same fields, the document borrowed.
/// Owned, it was a clone of the whole document — every picture's pixels
/// with it, which the manifest never writes (`Resource::rgba8` is skipped)
/// — so saving a document holding a 12-megapixel photograph held a second
/// 48 MB copy of it for nothing, and the recover draft does that on its
/// own every little while. An engine's memory, once grown, is not handed
/// back.
#[derive(Serialize)]
struct ManifestOut<'a> {
    format_version: u32,
    document: &'a Document,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    fonts: Vec<EmbeddedFont>,
}

/// One face inside the container: the name text blocks set themselves in,
/// and the entry holding its file. The entry is numbered rather than named
/// after the face so any name, however it is spelled, makes a valid path.
#[derive(Serialize, Deserialize)]
struct EmbeddedFont {
    name: String,
    file: String,
}

/// A font to carry: the name text blocks know it by, and its file.
pub type FontFile<'a> = (&'a str, &'a [u8]);

/// What comes out of a container: the document, and the fonts that came
/// with it, for the caller to make available before rendering.
pub struct Opened {
    pub doc: Document,
    pub fonts: Vec<(String, Vec<u8>)>,
    /// What the file holds that could not be read and was left out, said
    /// in words for the person opening it.
    pub lost: Vec<String>,
    /// The pictures' PNGs as the file has them, for what is saved next:
    /// each was made again, half a second a photograph on the page's own
    /// thread, though the file just read held it.
    pub written: WrittenPictures,
}

/// Serialize a document to `.chitra` bytes. Resource pixels are stored as
/// PNG entries under `resources/`; the manifest carries only their metadata.
pub fn save_chitra(doc: &Document) -> Result<Vec<u8>, ContainerError> {
    save_chitra_with_fonts(doc, &[])
}

/// [`save_chitra`], carrying `fonts` inside the container as well.
pub fn save_chitra_with_fonts(
    doc: &Document,
    fonts: &[FontFile],
) -> Result<Vec<u8>, ContainerError> {
    save_chitra_keeping(doc, fonts, &mut WrittenPictures::default())
}

/// The PNG each picture was written as, kept from one save to the next.
/// A picture never changes, so its PNG is made once: a document holding
/// photographs was otherwise encoded whole every time it was saved —
/// seconds, on the page, every time the draft was kept after an edit.
#[derive(Default)]
pub struct WrittenPictures {
    /// By id: the picture's fingerprint, and its PNG.
    by_id: std::collections::HashMap<String, (u64, std::sync::Arc<Vec<u8>>)>,
}

impl WrittenPictures {
    /// How many pictures' PNGs are kept.
    pub fn len(&self) -> usize {
        self.by_id.len()
    }

    pub fn is_empty(&self) -> bool {
        self.by_id.is_empty()
    }

    /// How large the PNG kept of the picture `id` is, where one is.
    pub fn size_of(&self, id: &str) -> Option<usize> {
        self.by_id.get(id).map(|(_, png)| png.len())
    }

    /// Where in memory each is, and how long: what would be free without it.
    pub fn places(&self) -> impl Iterator<Item = (usize, usize)> + '_ {
        self.by_id
            .values()
            .map(|(_, png)| (png.as_ptr() as usize, png.capacity()))
    }

    /// Let them go, to be made again when next asked for.
    pub fn clear(&mut self) {
        self.by_id.clear();
    }
}

/// [`save_chitra_with_fonts`], taking each picture's PNG from `kept` where
/// it was written before, and leaving there what this save wrote —
/// only the pictures this document still holds.
pub fn save_chitra_keeping(
    doc: &Document,
    fonts: &[FontFile],
    kept: &mut WrittenPictures,
) -> Result<Vec<u8>, ContainerError> {
    write_chitra(doc, fonts, kept, true)
}

/// The document as a `.chitra` without its pictures or the files they
/// were made from — everything else, which is the part an edit changes:
/// what a draft writes after every edit, beside the parts it has
/// (`draft_parts`, `draft_part`), each written once. A file that does not
/// hold a picture opens with the picture missing, to be put back
/// (`Document::restore_resource_bytes`).
pub fn save_chitra_skeleton(doc: &Document, fonts: &[FontFile]) -> Result<Vec<u8>, ContainerError> {
    write_chitra(doc, fonts, &mut WrittenPictures::default(), false)
}

/// The names of the parts a skeleton leaves out, as a whole file holds
/// them: `resources/<id>.png` for each picture and `originals/<id>` for
/// each file one was made from. Only those `kept` holds a PNG for, or
/// this document still holds, stay in `kept`.
pub fn draft_parts(doc: &Document, kept: &mut WrittenPictures) -> Vec<String> {
    let used = doc.in_use();
    kept.by_id
        .retain(|id, _| doc.resource(id).is_some() && used.pictures.contains(id));
    doc.resources()
        .filter(|(id, r)| {
            (!r.rgba8.is_empty() || doc.unread(id).is_some()) && used.pictures.contains(*id)
        })
        .map(|(id, _)| format!("resources/{id}.png"))
        .chain(
            doc.originals()
                .filter(|(id, o)| !o.bytes.is_empty() && used.originals.contains(*id))
                .map(|(id, _)| format!("{ORIGINALS}{id}")),
        )
        .collect()
}

/// One of `draft_parts`: a picture's PNG (made once, and kept in `kept`)
/// or an original's bytes. `None` for a name the document has nothing
/// under.
pub fn draft_part(
    doc: &Document,
    kept: &mut WrittenPictures,
    name: &str,
) -> Result<Option<std::sync::Arc<Vec<u8>>>, ContainerError> {
    if let Some(id) = name.strip_prefix(ORIGINALS) {
        return Ok(doc
            .original(id)
            .filter(|o| !o.bytes.is_empty())
            .map(|o| std::sync::Arc::new(o.bytes.to_vec())));
    }
    let Some(id) = name
        .strip_prefix("resources/")
        .and_then(|n| n.strip_suffix(".png"))
    else {
        return Ok(None);
    };
    if let Some(png) = doc.unread(id) {
        return Ok(Some(png.clone()));
    }
    let Some(res) = doc.resource(id).filter(|r| !r.rgba8.is_empty()) else {
        return Ok(None);
    };
    picture_png(doc, kept, id, res).map(Some)
}

/// A picture's PNG made somewhere else (a worker of the page's), kept as if
/// it had been made here. `false` where it is not a picture of that size, or
/// is no longer the document's.
pub fn keep_part(doc: &Document, kept: &mut WrittenPictures, name: &str, png: Vec<u8>) -> bool {
    let Some(id) = name
        .strip_prefix("resources/")
        .and_then(|n| n.strip_suffix(".png"))
    else {
        return false;
    };
    let Some(res) = doc
        .resource(id)
        .filter(|r| !r.rgba8.is_empty() && crate::says_size(&png, r.width, r.height))
    else {
        return false;
    };
    if room_for(doc, kept, png.len(), ROOM_TO_WORK) {
        kept.by_id.insert(
            id.to_string(),
            (res.fingerprint(), std::sync::Arc::new(png)),
        );
    }
    true
}

/// The picture a part is made from, where the part has yet to be made: its
/// size and its pixels.
pub fn part_unmade<'a>(
    doc: &'a Document,
    kept: &WrittenPictures,
    name: &str,
) -> Option<&'a chitrakar_doc::Resource> {
    let id = name.strip_prefix("resources/")?.strip_suffix(".png")?;
    let res = doc.resource(id).filter(|r| !r.rgba8.is_empty())?;
    let made = kept
        .by_id
        .get(id)
        .is_some_and(|(p, _)| *p == res.fingerprint());
    (!made).then_some(res)
}

/// A picture's PNG: kept from before if it was made from a picture like
/// this one, else made now and kept.
fn picture_png(
    doc: &Document,
    kept: &mut WrittenPictures,
    id: &str,
    res: &chitrakar_doc::Resource,
) -> Result<std::sync::Arc<Vec<u8>>, ContainerError> {
    let print = res.fingerprint();
    if let Some((_, png)) = kept.by_id.get(id).filter(|(p, _)| *p == print) {
        return Ok(png.clone());
    }
    // Room for one that does not compress, and for it to be grown into.
    // (Short of it, what can be made again goes first: the smaller copies
    // pictures are drawn from, then the PNGs kept from the last save.)
    if !room_for(doc, kept, res.rgba8.len() * 2, 0) {
        chitrakar_render::pyramid::let_go();
        if !room_for(doc, kept, res.rgba8.len() * 2, 0) {
            kept.by_id.clear();
            if !room_for(doc, kept, res.rgba8.len() * 2, 0) {
                return Err(no_room());
            }
        }
    }
    let png = std::sync::Arc::new(
        crate::encode_png(res.width, res.height, &res.rgba8).map_err(|e| match e.to_string() {
            e if e.contains(crate::NO_ROOM_FOR_PNG) => no_room(),
            e => ContainerError::Io(std::io::Error::other(e)),
        })?,
    );
    // (Made again another time where there is little left beside it.)
    if room_for(doc, kept, 0, ROOM_TO_WORK) {
        kept.by_id.insert(id.to_string(), (print, png.clone()));
    }
    Ok(png)
}

/// What is left free for the page to be drawn in and edited, in bytes, when
/// pictures are put back or their PNGs kept.
const ROOM_TO_WORK: usize = 400_000_000;

/// A manifest being written, no longer than a file's may be.
struct Bounded(Vec<u8>);

impl std::io::Write for Bounded {
    fn write(&mut self, more: &[u8]) -> std::io::Result<usize> {
        if (self.0.len() + more.len()) as u64 > MANIFEST_MOST {
            return Err(std::io::ErrorKind::FileTooLarge.into());
        }
        self.0
            .try_reserve(more.len())
            .map_err(|_| std::io::ErrorKind::OutOfMemory)?;
        self.0.extend_from_slice(more);
        Ok(more.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Whether there is room for `bytes` more beside the document, and a picture
/// of `pixels` bytes made of them. Asked of the memory itself only once much
/// of it is taken: the asking takes what it asks for, and a browser's engine
/// never gives that back, so every small document saved held four hundred
/// megabytes for nothing.
fn room_for(doc: &Document, kept: &WrittenPictures, pixels: usize, bytes: usize) -> bool {
    const PLENTY: usize = 1_000_000_000;
    // In pieces, but for the picture: what is free after another document
    // has gone is in as many as it was.
    const PIECE: usize = 64_000_000;
    let held: usize = doc
        .resources()
        .map(|(id, r)| r.rgba8.len() + doc.unread(id).map_or(0, |png| png.len()))
        .sum::<usize>()
        + doc.originals().map(|(_, o)| o.bytes.len()).sum::<usize>()
        + kept.by_id.values().map(|(_, png)| png.len()).sum::<usize>();
    // (In a browser the document is not all there is: the one it is opened
    // in place of, or another's frames.)
    #[cfg(target_arch = "wasm32")]
    let held = held.max(
        core::arch::wasm32::memory_size(0)
            .saturating_mul(1 << 16)
            .saturating_sub(1_000_000_000),
    );
    // (In a browser these are 32 bits, and past four gigabytes together the
    // sum came round to next to nothing.)
    if held.saturating_add(pixels).saturating_add(bytes) < PLENTY {
        return true;
    }
    let mut pieces = vec![PIECE; bytes / PIECE];
    pieces.extend([bytes % PIECE, pixels]);
    chitrakar_render::can_have_each(&pieces)
}

fn no_room() -> ContainerError {
    ContainerError::Io(std::io::Error::other(
        "there is not enough memory left to put the file together; close what else is open, or take some pictures out",
    ))
}

/// Put back a part a skeleton left out — what a whole file would have
/// held under `name` — into the document it was opened as; the PNG kept
/// in `kept` too, so it is not made again. False for a name that is not
/// a part, or bytes that are not what the document says belongs there.
pub fn restore_part(
    doc: &mut Document,
    kept: &mut WrittenPictures,
    name: &str,
    bytes: Vec<u8>,
    coming: usize,
) -> bool {
    restore_part_within(doc, kept, name, bytes, coming, PICTURES_MOST)
}

/// [`restore_part`] with another picture budget than the engine's: what a
/// test of a picture kept unread restores with, at a size a test can make.
#[doc(hidden)]
pub fn restore_part_within(
    doc: &mut Document,
    kept: &mut WrittenPictures,
    name: &str,
    bytes: Vec<u8>,
    coming: usize,
    pictures_most: u64,
) -> bool {
    if let Some(id) = name.strip_prefix(ORIGINALS) {
        return room_for(doc, kept, bytes.len(), 0) && doc.restore_original_bytes(id, bytes);
    }
    let Some(id) = name
        .strip_prefix("resources/")
        .and_then(|n| n.strip_suffix(".png"))
    else {
        return false;
    };
    let Some((w, h)) = doc
        .resource(id)
        .filter(|r| crate::says_size(&bytes, r.width, r.height))
        .map(|r| (r.width as u64, r.height as u64))
    else {
        return false;
    };
    // Held to what opening holds pictures to: past it, kept as it came and
    // not drawn, as the file it was a draft of kept it. Decoded whole, a
    // draft of a document whose pictures passed the budget stopped the
    // engine at its first frame, every time Restore was pressed.
    let held: u64 = doc.resources().map(|(_, r)| r.rgba8.len() as u64).sum();
    let pixels = (w * h * 4) as usize;
    // And room for a page of them drawn small: each picture's levels are
    // two thirds of it again (`chitrakar_render::pyramid`).
    let levels = |held: usize| held / 3 * 2;
    if held + w * h * 4 > pictures_most
        || !room_for(
            doc,
            kept,
            pixels,
            (pixels + ROOM_TO_WORK + levels(held as usize + pixels)).saturating_add(coming),
        )
    {
        doc.keep_unread(id, bytes);
        keep_small(doc, kept, id, coming);
        return true;
    }
    let Ok(img) = crate::decode(&bytes) else {
        return false;
    };
    if !doc.restore_resource_bytes(id, img.rgba8) {
        return false;
    }
    let roomy = room_for(
        doc,
        kept,
        0,
        (ROOM_TO_WORK + levels(held as usize + pixels)).saturating_add(coming),
    );
    if let Some(res) = doc.resource(id).filter(|_| roomy) {
        kept.by_id.insert(
            id.to_string(),
            (res.fingerprint(), std::sync::Arc::new(bytes)),
        );
    }
    true
}

/// A picture just kept unread (`Document::keep_unread`) at half its size
/// too, to be drawn from, where there is room for that: read whole for a
/// moment, and a quarter of it kept.
fn keep_small(doc: &mut Document, kept: &WrittenPictures, id: &str, coming: usize) {
    let Some(png) = doc.unread(id).cloned() else {
        return;
    };
    let Some(pixels) = doc
        .resource(id)
        .map(|r| r.width as usize * r.height as usize * 4)
    else {
        return;
    };
    let roomy = || {
        room_for(
            doc,
            kept,
            pixels,
            (pixels / 2 + (64 << 20)).saturating_add(coming),
        )
    };
    if !roomy() {
        chitrakar_render::pyramid::let_go();
        if !roomy() {
            return;
        }
    }
    if let Some(small) = crate::small_of(&png) {
        doc.keep_small(id, small);
    }
}

fn write_chitra(
    doc: &Document,
    fonts: &[FontFile],
    kept: &mut WrittenPictures,
    whole: bool,
) -> Result<Vec<u8>, ContainerError> {
    let manifest = ManifestOut {
        format_version: FORMAT_VERSION,
        document: doc,
        fonts: fonts
            .iter()
            .enumerate()
            .map(|(i, (name, _))| EmbeddedFont {
                name: name.to_string(),
                file: format!("fonts/{i}.ttf"),
            })
            .collect(),
    };
    // Every picture's PNG first — made, or taken from `kept` — so the
    // file's size is known before it is written: grown as it went, a
    // document of photographs was copied whole each time it doubled.
    // Only what something in the document points at: the stores keep
    // every picture ever placed, for undo, and a file has no undo.
    let used = doc.in_use();
    let mut written = std::collections::HashMap::new();
    let mut pictures = Vec::new();
    for (id, res) in doc.resources().filter(|_| whole) {
        if !used.pictures.contains(id) {
            continue;
        }
        // Too large to open beside the rest, and written back as it came.
        if let Some(png) = doc.unread(id) {
            pictures.push((id, png.clone()));
            continue;
        }
        if res.rgba8.is_empty() {
            continue; // metadata-only entry (bytes were never restored)
        }
        let png = picture_png(doc, kept, id, res)?;
        written.insert(id.to_string(), (res.fingerprint(), png.clone()));
        pictures.push((id, png));
    }
    let originals: Vec<_> = doc
        .originals()
        .filter(|(id, o)| whole && !o.bytes.is_empty() && used.originals.contains(*id))
        .collect();
    // Compact: an indented manifest is several times the size, and one
    // past what the reader takes made a file that would not open again.
    // Held to that as it is made, and to what memory there is: made whole
    // before its size was looked at, one past both stopped the engine.
    let mut json = Bounded(Vec::new());
    let made = doc.leaving_out_unused(|| serde_json::to_writer(&mut json, &manifest));
    if let Err(e) = made {
        return Err(match e.io_error_kind() {
            Some(std::io::ErrorKind::FileTooLarge) => ContainerError::Io(std::io::Error::other(
                "the document is past what a file can hold and open again",
            )),
            Some(_) => no_room(),
            None => e.into(),
        });
    }
    let json = json.0;
    let size = json.len()
        + fonts.iter().map(|(_, b)| b.len()).sum::<usize>()
        + pictures.iter().map(|(_, png)| png.len()).sum::<usize>()
        + originals.iter().map(|(_, o)| o.bytes.len()).sum::<usize>()
        + doc.cmyk_profile_bytes().map_or(0, |b| b.len())
        // Each entry's headers, twice (local and central), with its name.
        + (fonts.len() + pictures.len() + originals.len() + 2) * 256;
    // A name that would make a path of its own — a crafted file's
    // picture kept unread is not checked against its contents — is not
    // written out: inside the saved file it named a place outside the
    // folder a tool unpacked it into.
    let plain = |id: &str| {
        !id.is_empty()
            && !id.contains("..")
            && id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    };
    if let Some((id, _)) = pictures.iter().find(|(id, _)| !plain(id)) {
        return Err(ContainerError::Io(std::io::Error::other(format!(
            "a picture is named \"{id}\", which is not a name this editor gives one"
        ))));
    }
    if let Some((id, _)) = originals.iter().find(|(id, _)| !plain(id)) {
        return Err(ContainerError::Io(std::io::Error::other(format!(
            "an original is named \"{id}\", which is not a name this editor gives one"
        ))));
    }
    let mut room = Vec::new();
    room.try_reserve_exact(size).map_err(|_| no_room())?;
    let mut zip = ZipWriter::new(Cursor::new(room));
    // A draft's manifest stored rather than deflated, as its fonts are: a
    // document of much brushwork held the page a second after every edit
    // while eighteen megabytes were deflated, every time.
    zip.start_file(
        MANIFEST_PATH,
        if whole {
            SimpleFileOptions::default()
        } else {
            SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored)
        },
    )?;
    zip.write_all(&json)?;
    // A draft (`whole` false) is written after every edit, and its fonts
    // never change between two: deflated each time, four faces held the
    // page half a second after every pause (two at a phone's speed).
    // Stored, they are copied. A file saved is written once, and smaller.
    let font_options = if whole {
        SimpleFileOptions::default()
    } else {
        SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored)
    };
    for (entry, (_, bytes)) in manifest.fonts.iter().zip(fonts) {
        zip.start_file(&entry.file, font_options)?;
        zip.write_all(bytes)?;
    }
    for (id, png) in &pictures {
        // PNG is already compressed; recompressing wastes time.
        zip.start_file(
            format!("resources/{id}.png"),
            SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored),
        )?;
        zip.write_all(png)?;
    }
    // The files pictures were made from, as they came: a camera's raw
    // file is its own compression already.
    for (id, original) in originals {
        zip.start_file(
            format!("{ORIGINALS}{id}"),
            SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored),
        )?;
        zip.write_all(&original.bytes)?;
    }
    if let Some(icc) = doc.cmyk_profile_bytes() {
        // As it is in a draft, written a breath after every edit: packed
        // each time, a two-megabyte profile took a tenth of a second of the
        // page's own thread.
        let packing = if whole {
            SimpleFileOptions::default()
        } else {
            SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored)
        };
        zip.start_file(CMYK_PROFILE_PATH, packing)?;
        zip.write_all(icc)?;
    }
    let bytes = zip.finish()?.into_inner();
    if whole {
        kept.by_id = written;
    }
    Ok(bytes)
}

const CMYK_PROFILE_PATH: &str = "profiles/cmyk.icc";
/// Where the files pictures were made from are kept, by content id.
const ORIGINALS: &str = "originals/";

/// Load a document from `.chitra` bytes, leaving any fonts it carries
/// inside.
pub fn load_chitra(bytes: &[u8]) -> Result<Document, ContainerError> {
    load_chitra_with_fonts(bytes).map(|o| o.doc)
}

/// Load a document and the fonts it carries from `.chitra` bytes.
pub fn load_chitra_with_fonts(bytes: &[u8]) -> Result<Opened, ContainerError> {
    load_within(bytes, PICTURES_MOST)
}

/// Every picture together, no more than the engine can hold at once and
/// still draw beside: at three gigabytes, five pictures of 150 megapixels
/// opened and the first frame stopped the engine. A picture past it is
/// kept as the file wrote it, unread and not drawn, and a save writes it
/// back (`Document::keep_unread`) — left out, the next save lost it for
/// good.
const PICTURES_MOST: u64 = 2 << 30;

/// [`load_chitra_with_fonts`] with another picture budget than the
/// engine's: what a test of a picture kept unread opens with, at a size a
/// test can make.
#[doc(hidden)]
pub fn load_chitra_within(bytes: &[u8], pictures_most: u64) -> Result<Opened, ContainerError> {
    load_within(bytes, pictures_most)
}

fn load_within(bytes: &[u8], pictures_most: u64) -> Result<Opened, ContainerError> {
    // A zip ends with one record saying where its directory is; the
    // reader looks for a directory from every record it finds, and a
    // file of ninety thousand of them held the page for minutes before
    // it was called damaged. A file of ours has one, and the pictures
    // inside it may hold the four bytes by chance a few times at most.
    // Counted only when the last of them is not a true end, whose
    // directory starts where it says: the reader finds that one first.
    // A picture of ours can hold the four bytes as often as it likes —
    // one of a colour 80,75,5,6 held two thousand, and the file it was
    // saved in was refused.
    let true_end = |at: usize| -> bool {
        let Some(r) = bytes.get(at..at + 22) else {
            return false;
        };
        let word = |i: usize| u32::from_le_bytes([r[i], r[i + 1], r[i + 2], r[i + 3]]) as usize;
        let (size, start) = (word(12), word(16));
        // A zip64 end says its directory is elsewhere, in a locator just
        // before it: taken at its word without one, a last end saying so
        // let ninety thousand false ones be tried again.
        // And the locator is read, not only seen: the zip64 end it points
        // at, and the directory that names, must be there — its four bytes
        // alone let two hundred thousand false ends hold the page a minute.
        let long = |b: &[u8], i: usize| -> Option<usize> {
            let w: [u8; 8] = b.get(i..i + 8)?.try_into().ok()?;
            usize::try_from(u64::from_le_bytes(w)).ok()
        };
        let zip64 = || -> Option<bool> {
            let loc = at.checked_sub(20)?;
            if bytes.get(loc..loc + 4)? != b"PK\x06\x07" {
                return Some(false);
            }
            let end64 = long(bytes, loc + 8)?;
            if end64 >= loc || bytes.get(end64..end64 + 4)? != b"PK\x06\x06" {
                return Some(false);
            }
            let (size, start) = (long(bytes, end64 + 40)?, long(bytes, end64 + 48)?);
            Some(
                start.checked_add(size).is_some_and(|e| e <= end64)
                    && bytes.get(start..start + 4) == Some(b"PK\x01\x02"),
            )
        };
        (start == 0xFFFF_FFFF && zip64() == Some(true))
            || (start.checked_add(size).is_some_and(|e| e <= at)
                && bytes.get(start..start + 4) == Some(b"PK\x01\x02"))
    };
    let last = bytes.windows(4).rposition(|w| w == b"PK\x05\x06");
    let ends = if last.is_some_and(true_end) {
        0
    } else {
        bytes.windows(4).filter(|w| *w == b"PK\x05\x06").count()
    };
    if ends > 64 {
        return Err(ContainerError::Zip(zip::result::ZipError::InvalidArchive(
            "more ends than a zip has",
        )));
    }
    let mut zip = ZipArchive::new(Cursor::new(bytes))?;
    // Each entry's name as written and as meant: a file zipped again on
    // Windows by an older tool names its entries with backslashes, and
    // opened with every picture said to be missing.
    let entries: Vec<(String, String)> = zip
        .file_names()
        .map(|n| {
            // And "./resources/…", as some tools write a folder's own.
            let meant = n.replace('\\', "/");
            (n.to_string(), meant.trim_start_matches("./").to_string())
        })
        .collect();
    // Looked up, not searched for: asked once a listed face of a file
    // holding tens of thousands of entries, the open took over a minute.
    // The first entry of a name answers, as a search from the start did.
    let mut by_meant: std::collections::HashMap<&str, &str> =
        std::collections::HashMap::with_capacity(entries.len());
    for (written, meant) in &entries {
        by_meant.entry(meant.as_str()).or_insert(written.as_str());
    }
    let named = |wanted: &str| {
        by_meant
            .get(wanted)
            .map(|written| written.to_string())
            .unwrap_or_else(|| wanted.to_string())
    };
    // Read no further than any document's could be: a manifest of four
    // kilobytes that inflated to gigabytes was read to its end first.
    let mut manifest_json = String::new();
    zip.by_name(&named(MANIFEST_PATH))?
        .take(MANIFEST_MOST + 1)
        .read_to_string(&mut manifest_json)
        .map_err(|e| {
            if e.kind() == std::io::ErrorKind::InvalidData {
                ContainerError::NotText
            } else {
                e.into()
            }
        })?;
    if manifest_json.len() as u64 > MANIFEST_MOST {
        return Err(ContainerError::Io(std::io::Error::other(
            "its manifest is past what any document's could be",
        )));
    }
    // A manifest saved by a text editor that begins it with a byte-order
    // mark was refused as damaged.
    let text = manifest_json.trim_start_matches('\u{feff}');
    // A number past single precision came in as infinity, which a file
    // cannot say: the document opened, and saved as one that would not.
    // Each question is asked of the text as it goes by: nothing about the
    // manifest is built but the document itself.
    if past_f32(text)? {
        return Err(ContainerError::PastSinglePrecision);
    }
    // Its version asked before the rest is read: a newer version's file
    // with a kind of layer or a blend this one does not know was called
    // damaged, in the words of whatever it could not read.
    if let Some(found) = serde_json::from_str::<VersionSaid>(text)?
        .format_version
        .and_then(|v| v.as_u64())
        .filter(|v| *v > FORMAT_VERSION as u64)
    {
        return Err(ContainerError::UnsupportedVersion {
            found: found.min(u32::MAX as u64) as u32,
            supported: FORMAT_VERSION,
        });
    }
    let manifest: Manifest = serde_json::from_str(text)?;
    drop(manifest_json);
    if manifest.format_version > FORMAT_VERSION {
        return Err(ContainerError::UnsupportedVersion {
            found: manifest.format_version,
            supported: FORMAT_VERSION,
        });
    }
    let mut doc = manifest.document;
    // The id counter, if the file says a number behind the ids it holds.
    // A file can say that, and the next layer added to such a document
    // would take an id that is already somebody's and overwrite the node
    // under it. Bookkeeping rather than artwork, so it is put right rather
    // than being grounds to refuse the file.
    doc.settle_next_id();
    doc.drop_lists_off_the_tree();
    doc.give_holders_lists();
    // Layers are named to the page by number, and the page's numbers are
    // exact only to two to the fifty-third: past it a layer opened and
    // could not be picked, and at the very top the count wrapped round
    // to nought and the next layer drawn replaced the page's own.
    if doc
        .highest_id()
        .is_some_and(|id| id >= chitrakar_doc::LAST_SAFE_ID)
    {
        return Err(ContainerError::IdsTooLarge);
    }
    // A resolution the file says that is no resolution: printed at it,
    // a page of nought or minus three hundred came out eighty inches.
    if !(doc.meta.dpi.is_finite() && (1.0..=100_000.0).contains(&doc.meta.dpi)) {
        doc.meta.dpi = 72.0;
    }
    // And what each copy's own layers stand in for, if the file says it
    // in the older way. A stand-in used to be a position among the
    // original's layers and is the layer itself now, because a position
    // slides the moment those layers are added to or reordered.
    if manifest.format_version <= STAND_INS_BY_POSITION_THROUGH {
        doc.settle_stand_ins_from_positions();
    }
    // And the colours that stand for palette entries, if the file says one
    // means something the palette disagrees with. Bookkeeping too: the
    // palette is where the name is defined, so the page is drawn in what
    // it says rather than in whatever the layer was carrying.
    doc.settle_swatches();
    // And that the layers are a tree at all. A file names the layers and
    // names what each group holds as two separate lists, and nothing about
    // the format stops one of them naming a layer that is not in the other
    // or naming one of its own ancestors — which is a walk that never
    // ends, so opening such a file and drawing it took the process with
    // it. Refused rather than repaired: there is no version of a cycle
    // that is what somebody meant.
    doc.check_structure()
        .map_err(ContainerError::BadStructure)?;
    // A page that opens has to be one the engine could draw: the surface
    // is sixteen bytes a pixel, so a file claiming an enormous one would
    // ask for memory nobody has rather than fail honestly here.
    if !chitrakar_doc::canvas_fits(doc.meta.width, doc.meta.height) {
        return Err(ContainerError::BadCanvas {
            width: doc.meta.width,
            height: doc.meta.height,
        });
    }
    // Only the originals a layer develops from, and no more of them all
    // together than a shoot's worth: three hundred listed that nothing
    // used, a few kilobytes each packed and sixteen megabytes each read,
    // took the engine's memory with them, and the document already open
    // could not be exported after.
    let used = doc.in_use();
    const ORIGINALS_MOST: u64 = 2 << 30;
    let mut read_so_far: u64 = 0;
    // Where each entry read so far keeps its bytes. A zip's directory can
    // name one stream under a hundred names, each inflating to a
    // gigabyte for the price of its line in the directory: a 1 MB file
    // held the page for a minute and a half. A stream is read once, under
    // the first name that points at it; the rest are left out.
    let mut streams_read = std::collections::HashSet::new();
    for (written, name) in &entries {
        let Some(id) = name.strip_prefix(ORIGINALS) else {
            continue;
        };
        if !used.originals.contains(id) {
            continue;
        }
        // One that cannot be read is left out, as a picture's is: the
        // layer keeps its development and says its raw file is missing.
        // A flipped bit in a 40-megabyte raw refused the whole document.
        // And one the document does not name is not read at all, nor one
        // past any camera's file: an entry that inflated to gigabytes
        // was read to its end before its bytes were found not to match.
        const ORIGINAL_MOST: u64 = 1 << 30;
        if !doc.originals().any(|(named, _)| named == id) {
            continue;
        }
        let mut bytes = Vec::new();
        let Ok(entry) = zip.by_name(written) else {
            continue;
        };
        if bombed(&entry) || !streams_read.insert(entry.data_start()) {
            continue;
        }
        if read_so_far + entry.size() > ORIGINALS_MOST {
            continue;
        }
        if entry
            .take(ORIGINAL_MOST + 1)
            .read_to_end(&mut bytes)
            .is_err()
            || bytes.len() as u64 > ORIGINAL_MOST
        {
            continue;
        }
        read_so_far += bytes.len() as u64;
        // Kept only when they are the bytes the manifest names: a file
        // that has been tampered with is not developed from.
        doc.restore_original_bytes(id, bytes);
    }
    // Those kept unread are held to a budget of their own; past that one,
    // a picture is left out as before.
    const UNREAD_MOST: u64 = 1 << 30;
    let mut pictures_so_far: u64 = 0;
    let mut unread_so_far: u64 = 0;
    // The PNGs kept as they were read, as far as there is room for them
    // beside the pictures still to come and a page being worked on.
    let mut written_as_read = WrittenPictures::default();
    let pictures_all: u64 = doc
        .resources()
        .filter(|(id, _)| used.pictures.contains(id.as_str()))
        .map(|(_, r)| u64::from(r.width) * u64::from(r.height) * 4)
        .sum::<u64>()
        .min(pictures_most);
    for (written, name) in &entries {
        let Some(id) = name
            .strip_prefix("resources/")
            .and_then(|n| n.strip_suffix(".png"))
            .map(String::from)
        else {
            continue;
        };
        // Only the pictures something shows, as only the originals a layer
        // develops from: the rest go at the next save in any case.
        if !used.pictures.contains(&id) {
            continue;
        }
        // A picture that cannot be read is left out, as one that is not
        // there is: the document opens and says which layers name what it
        // does not hold (`missing_pictures`). One damaged mask's picture
        // refused the whole document, every other layer with it.
        // Read no further than a PNG of the picture the manifest says
        // could be: its pixels whole, with room for PNG's own framing. An
        // entry of four megabytes that inflated to four gigabytes was read
        // to the end, and the engine kept the memory.
        // And no picture is larger than the editor holds: the manifest
        // said 100000 × 100000, and forty gigabytes were allowed for.
        let Some((w, h)) = doc
            .resource(&id)
            .map(|r| (r.width, r.height))
            .filter(|(w, h)| (*w as u64) * (*h as u64) <= crate::MAX_PICTURE_PIXELS)
        else {
            continue;
        };
        let pixels = (w as u64) * (h as u64) * 4;
        let over = pictures_so_far + pixels > pictures_most;
        let most = pixels * 101 / 100 + (1 << 20);
        let mut png = Vec::new();
        let Ok(mut entry) = zip.by_name(written) else {
            continue;
        };
        if !streams_read.insert(entry.data_start()) {
            continue;
        }
        // Its header first, which says its size in its first few bytes:
        // the whole entry was read before a picture of another size was
        // found out.
        if (&mut entry).take(33).read_to_end(&mut png).is_err() || !png_header_says(&png, w, h) {
            continue;
        }
        if entry.take(most + 1).read_to_end(&mut png).is_err() || png.len() as u64 > most {
            continue;
        }
        if over {
            if unread_so_far + png.len() as u64 <= UNREAD_MOST {
                unread_so_far += png.len() as u64;
                doc.keep_unread(&id, png);
                keep_small(&mut doc, &WrittenPictures::default(), &id, 0);
            }
            continue;
        }
        pictures_so_far += pixels;
        if !doc
            .resource(&id)
            .is_some_and(|r| crate::says_size(&png, r.width, r.height))
        {
            continue;
        }
        let img = match crate::decode(&png) {
            Ok(img) => img,
            // One there is no room for is kept as it came, and said: left
            // out, the next save went without it.
            Err(e) if e.to_string().contains("enough memory") => {
                if unread_so_far + png.len() as u64 <= UNREAD_MOST {
                    unread_so_far += png.len() as u64;
                    doc.keep_unread(&id, png);
                    keep_small(&mut doc, &WrittenPictures::default(), &id, 0);
                }
                continue;
            }
            Err(_) => continue,
        };
        // Silently ignores entries the manifest doesn't reference or whose
        // size disagrees — the manifest is the source of truth.
        if doc.restore_resource_bytes(&id, img.rgba8) {
            let to_come = pictures_all.saturating_sub(pictures_so_far) as usize;
            let levels = pictures_all as usize / 3 * 2;
            if room_for(
                &doc,
                &written_as_read,
                png.len(),
                ROOM_TO_WORK + to_come + levels,
            ) {
                if let Some(res) = doc.resource(&id) {
                    png.shrink_to_fit();
                    let print = res.fingerprint();
                    written_as_read
                        .by_id
                        .insert(id, (print, std::sync::Arc::new(png)));
                }
            }
        }
    }
    let mut lost = Vec::new();
    if let Ok(entry) = zip.by_name(&named(CMYK_PROFILE_PATH)) {
        let mut icc = Vec::new();
        // No press profile is near this; one that inflates past it is
        // not one, and is not read to its end.
        let mut entry = entry.take(chitrakar_color::cms::PROFILE_MOST as u64 + 1);
        // Best effort: a profile that cannot be read, or no longer
        // parses, is dropped rather than the document — and said, since
        // the next save goes without it.
        if entry.read_to_end(&mut icc).is_err()
            || icc.len() > chitrakar_color::cms::PROFILE_MOST
            || doc.set_cmyk_profile(icc).is_err()
        {
            lost.push(
                "its press profile could not be read and is left out; load it again with Load press profile…"
                    .to_string(),
            );
        }
    }
    let mut fonts = Vec::new();
    // Each face's file read once, however many times it is listed: one
    // entry listed four thousand times was read and registered four
    // thousand times, two gigabytes for a file of 220 KB.
    let mut faces_read = std::collections::HashSet::new();
    // All the faces together, no more than a type library's worth: three
    // hundred listed under sixteen megabytes each took the engine's whole
    // memory from a 43 KB file.
    const FACES_MOST: u64 = 512 << 20;
    let mut faces_so_far: u64 = 0;
    // Which faces the file's text, or a style it keeps, is set in: those
    // are read first and only those said of. A manifest listing a hundred
    // thousand that nothing used read every one and said of each that its
    // text was set in the bundled face.
    let mut used: std::collections::HashSet<String> = doc
        .nodes()
        .flat_map(|(_, n)| match &n.kind {
            chitrakar_doc::NodeKind::Text(spec) => chitrakar_render::text::faces_used(spec),
            _ => Vec::new(),
        })
        .collect();
    for style in doc.styles() {
        if let Some(look) = &style.look.text {
            let mut spec = chitrakar_doc::TextSpec::new(
                "",
                look.size.max(1.0),
                chitrakar_color::AuthoredColor::Srgb {
                    r: 0.0,
                    g: 0.0,
                    b: 0.0,
                    a: 1.0,
                },
            );
            look.give(&mut spec);
            used.extend(chitrakar_render::text::faces_used(&spec));
        }
    }
    // And the bold and italic faces such text asks for by name, which only
    // a face already loaded is known to have: one of those that could not
    // be read was left out without a word, its bold drawn by thickening,
    // and the next save went without it.
    let mut twins: std::collections::HashSet<String> = doc
        .nodes()
        .flat_map(|(_, n)| match &n.kind {
            chitrakar_doc::NodeKind::Text(spec) => chitrakar_render::text::twins_wanted(spec),
            _ => Vec::new(),
        })
        .collect();
    twins.retain(|t| !used.contains(t));
    let instead = |name: &str| {
        if twins.contains(name) {
            "its bold or italic text is drawn from another cut of the face"
        } else {
            "its text is set in the bundled face"
        }
    };
    // And no more faces than a type library holds, however small each.
    const FACES_COUNT_MOST: usize = 512;
    let mut listed = manifest.fonts;
    listed.sort_by_key(|f| !(used.contains(&f.name) || twins.contains(&f.name)));
    for font in listed {
        let in_use = used.contains(&font.name) || twins.contains(&font.name);
        if !faces_read.insert(font.file.clone()) {
            continue;
        }
        if faces_read.len() > FACES_COUNT_MOST {
            if in_use {
                lost.push(format!(
                    "its font \"{}\" is left out, the file listing more than {FACES_COUNT_MOST} fonts, and {}",
                    font.name,
                    instead(&font.name)
                ));
            }
            continue;
        }
        // A listed face whose file is missing is left out rather than
        // failing the open; its text falls back to the bundled face.
        // And one that cannot be read, the same — said, as a damaged raw
        // original is.
        // No face is larger than this; an entry that inflates past it is
        // not one, and is not read to its end.
        const FACE_MOST: u64 = chitrakar_render::text::FACE_MOST as u64;
        // Past what the faces together may come to, said as that: called
        // unreadable, a sound face left out for the others' size was
        // taken for a damaged one.
        if zip
            .by_name(&named(&font.file))
            .is_ok_and(|entry| faces_so_far + entry.size() > FACES_MOST)
        {
            if in_use {
                lost.push(format!(
                    "its font \"{}\" is left out, the file's fonts together being more than {} MB, and {}",
                    font.name,
                    FACES_MOST >> 20,
                    instead(&font.name)
                ));
            }
            continue;
        }
        let read = zip.by_name(&named(&font.file)).ok().and_then(|entry| {
            if bombed(&entry) || !streams_read.insert(entry.data_start()) {
                return None;
            }
            let mut bytes = Vec::new();
            entry
                .take(FACE_MOST + 1)
                .read_to_end(&mut bytes)
                .ok()
                .filter(|_| bytes.len() as u64 <= FACE_MOST)
                .map(|_| bytes)
        });
        match read {
            Some(bytes) => {
                faces_so_far += bytes.len() as u64;
                fonts.push((font.name, bytes))
            }
            None if in_use => lost.push(format!(
                "its font \"{}\" could not be read, and {}",
                font.name,
                instead(&font.name)
            )),
            None => {}
        }
    }
    Ok(Opened {
        doc,
        fonts,
        lost,
        written: written_as_read,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use chitrakar_color::ColorMode;
    use chitrakar_doc::{Command, Node, VectorShape};

    /// A picture past what can be opened beside the rest is kept as the
    /// file wrote it, not drawn, and written back by the next save: left
    /// out, it was lost for good.
    #[test]
    fn a_picture_too_large_to_open_is_kept_for_the_next_save() {
        let mut doc = Document::new(16, 16, ColorMode::Rgb);
        let red = doc.add_resource(4, 4, [255, 0, 0, 255].repeat(16));
        let blue = doc.add_resource(4, 4, [0, 0, 255, 255].repeat(16));
        showing(&mut doc, &red, None);
        showing(&mut doc, &blue, None);
        let saved = save_chitra(&doc).unwrap();
        // Room for one picture of the two.
        let opened = load_within(&saved, 64 + 8).unwrap().doc;
        let drawn = [&red, &blue]
            .iter()
            .filter(|id| opened.resource(id).is_some_and(|r| !r.rgba8.is_empty()))
            .count();
        assert_eq!(drawn, 1, "one opened");
        let kept = [&red, &blue]
            .iter()
            .filter(|id| opened.unread(id).is_some())
            .count();
        assert_eq!(kept, 1, "and one kept unread");
        // Saved again and opened whole, both are there.
        let again = save_chitra(&opened).unwrap();
        let whole = load_chitra(&again).unwrap();
        for id in [&red, &blue] {
            assert!(
                whole.resource(id).is_some_and(|r| !r.rgba8.is_empty()),
                "{id} kept"
            );
        }
        // And a draft lists it and gives it back.
        let mut written = WrittenPictures::default();
        let parts = draft_parts(&opened, &mut written);
        assert_eq!(
            parts.iter().filter(|p| p.starts_with("resources/")).count(),
            2
        );
        for p in &parts {
            assert!(
                draft_part(&opened, &mut written, p).unwrap().is_some(),
                "{p}"
            );
        }
        // Restored from the draft under the same budget: one drawn, one
        // kept unread again, rather than both decoded whole.
        let skeleton = save_chitra_skeleton(&opened, &[]).unwrap();
        let mut back = load_chitra(&skeleton).unwrap();
        let mut kept_back = WrittenPictures::default();
        for p in &parts {
            let bytes = draft_part(&opened, &mut written, p)
                .unwrap()
                .unwrap()
                .to_vec();
            assert!(
                restore_part_within(&mut back, &mut kept_back, p, bytes, 0, 64 + 8),
                "{p}"
            );
        }
        let drawn = [&red, &blue]
            .iter()
            .filter(|id| back.resource(id).is_some_and(|r| !r.rgba8.is_empty()))
            .count();
        let kept = [&red, &blue]
            .iter()
            .filter(|id| back.unread(id).is_some())
            .count();
        assert_eq!((drawn, kept), (1, 1), "restored as opened");
    }

    /// A file of ninety thousand zip end records is refused at once: the
    /// reader looks for a directory from each, and held the page for
    /// minutes before calling it damaged.
    #[test]
    fn a_zip_of_endless_ends_is_refused_at_once() {
        let mut bytes = b"PK\x03\x04".to_vec();
        bytes.resize(200_000, 0);
        for _ in 0..90_000 {
            bytes.extend_from_slice(b"PK\x05\x06");
            bytes.extend_from_slice(&[0, 0, 0, 0, 1, 0, 1, 0, 46, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        }
        let at = std::time::Instant::now();
        assert!(load_chitra(&bytes).is_err());
        assert!(at.elapsed().as_secs_f32() < 2.0, "{:?}", at.elapsed());
        // And with a last one saying its directory is a zip64's, with no
        // locator to say where.
        let mut zip64 = bytes.clone();
        zip64.extend_from_slice(b"PK\x05\x06");
        zip64.extend_from_slice(&[
            0, 0, 0, 0, 1, 0, 1, 0, 46, 0, 0, 0, 0xFF, 0xFF, 0xFF, 0xFF, 0, 0,
        ]);
        let at = std::time::Instant::now();
        assert!(load_chitra(&zip64).is_err());
        assert!(
            at.elapsed().as_secs_f32() < 2.0,
            "zip64's word: {:?}",
            at.elapsed()
        );
        // Nor with a locator's four bytes before it that point at nothing.
        let mut located = bytes.clone();
        located.extend_from_slice(b"PK\x06\x07");
        located.extend_from_slice(&[0; 16]);
        located.extend_from_slice(b"PK\x05\x06");
        located.extend_from_slice(&[
            0, 0, 0, 0, 1, 0, 1, 0, 46, 0, 0, 0, 0xFF, 0xFF, 0xFF, 0xFF, 0, 0,
        ]);
        let at = std::time::Instant::now();
        assert!(load_chitra(&located).is_err());
        assert!(
            at.elapsed().as_secs_f32() < 2.0,
            "a locator's bytes alone: {:?}",
            at.elapsed()
        );

        // A file whose stored entry holds the four bytes two thousand
        // times, as a picture of the colour 80,75,5,6 does, still opens:
        // its last end is a true one.
        let doc = Document::new(16, 16, ColorMode::Rgb);
        let plain = save_chitra(&doc).unwrap();
        let mut from = ZipArchive::new(Cursor::new(&plain[..])).unwrap();
        let mut out = ZipWriter::new(Cursor::new(Vec::new()));
        for i in 0..from.len() {
            out.raw_copy_file(from.by_index(i).unwrap()).unwrap();
        }
        out.start_file(
            "extra.bin",
            SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored),
        )
        .unwrap();
        out.write_all(&b"PK\x05\x06".repeat(2000)).unwrap();
        let ours = out.finish().unwrap().into_inner();
        assert!(
            load_chitra(&ours).is_ok(),
            "a file with the bytes inside opens"
        );
    }

    /// Put a layer on the page showing `picture` — developed from
    /// `original` when there is one — since a file keeps only the
    /// pictures something points at.
    fn showing(doc: &mut Document, picture: &str, original: Option<&str>) {
        let root = doc.root();
        let index = doc.children_of(root).unwrap().len();
        doc.apply(Command::AddNode {
            parent: root,
            index,
            node: Box::new(Node::raster(
                "picture",
                chitrakar_doc::RasterRef {
                    resource_id: picture.into(),
                    width: 2,
                    height: 2,
                    corners: None,
                    develop: original.map(|o| chitrakar_doc::Developed {
                        original: o.into(),
                        settings: Default::default(),
                    }),
                },
            )),
        })
        .unwrap();
    }

    /// A stroke painted inside a region read off a picture carries that
    /// picture as its confinement, on a paint layer and on a brushed mask
    /// alike — and nothing else may point at it once the region is let
    /// go of. The file kept the strokes and lost the picture, and they
    /// drew nowhere when it was opened again.
    #[test]
    fn a_stroke_keeps_the_picture_it_was_confined_to() {
        let mut doc = Document::new(16, 16, ColorMode::Rgb);
        let matte = doc.add_resource(2, 2, [255, 255, 255, 255].repeat(4));
        let other = doc.add_resource(2, 2, [9, 9, 9, 255].repeat(4));
        let confined = |id: &str| chitrakar_doc::PaintStroke {
            points: vec![[1.0, 1.0], [8.0, 8.0]],
            radii: vec![2.0],
            color: chitrakar_color::AuthoredColor::Srgb {
                r: 1.0,
                g: 0.0,
                b: 0.0,
                a: 1.0,
            },
            softness: 0.0,
            opacity: 1.0,
            erase: false,
            source: [0.0, 0.0],
            heal: false,
            clip: Some(std::sync::Arc::new(chitrakar_doc::Mask {
                kind: chitrakar_doc::MaskKind::Raster {
                    resource_id: id.into(),
                    width: 2,
                    height: 2,
                    transform: Default::default(),
                },
                invert: false,
                feather: 0.0,
            })),
        };
        let root = doc.root();
        let mut paint = Node::paint("paint");
        if let chitrakar_doc::NodeKind::Paint { strokes } = &mut paint.kind {
            strokes.push(confined(&matte));
        }
        let mut masked = Node::paint("masked");
        masked.mask = Some(chitrakar_doc::Mask {
            kind: chitrakar_doc::MaskKind::Painted {
                strokes: vec![confined(&other)],
            },
            invert: false,
            feather: 0.0,
        });
        for (index, node) in [paint, masked].into_iter().enumerate() {
            doc.apply(Command::AddNode {
                parent: root,
                index,
                node: Box::new(node),
            })
            .unwrap();
        }
        let back = load_chitra(&save_chitra(&doc).unwrap()).unwrap();
        for id in [&matte, &other] {
            assert!(
                back.resource(id).is_some_and(|r| !r.rgba8.is_empty()),
                "the picture a stroke was confined to travels: {id}"
            );
        }
    }

    /// The stores keep every picture and raw file ever put in them, which
    /// undo needs; a file keeps only those a layer still shows. A
    /// photograph placed and deleted, or a raw developed again, stayed
    /// in every file saved after it — 75 MB for a page holding one
    /// rectangle.
    #[test]
    fn a_file_keeps_only_the_pictures_something_shows() {
        let mut doc = Document::new(16, 16, ColorMode::Rgb);
        let gone = doc.add_resource(2, 2, [255, 0, 0, 255].repeat(4));
        let kept_raw = doc.add_original("kept.dng", b"the raw still shown".to_vec());
        let _gone_raw = doc.add_original("gone.dng", b"a raw developed again".to_vec());
        let shown = doc.add_resource(2, 2, [0, 0, 255, 255].repeat(4));
        let _older = doc.add_resource(2, 2, [0, 255, 0, 255].repeat(4));
        showing(&mut doc, &shown, Some(&kept_raw));
        let mut kept = WrittenPictures::default();
        let bytes = save_chitra_keeping(&doc, &[], &mut kept).unwrap();
        let back = load_chitra(&bytes).unwrap();
        let pictures: Vec<&String> = back.resources().map(|(id, _)| id).collect();
        assert_eq!(pictures, vec![&shown], "only the picture shown");
        let originals: Vec<&String> = back.originals().map(|(id, _)| id).collect();
        assert_eq!(originals, vec![&kept_raw], "only the raw it came from");
        assert_eq!(kept.len(), 1);
        assert!(!bytes.windows(gone.len()).any(|w| w == gone.as_bytes()));
        assert_eq!(
            draft_parts(&doc, &mut kept),
            vec![
                format!("resources/{shown}.png"),
                format!("originals/{kept_raw}")
            ],
            "nor does a draft"
        );
        // The document itself still holds them: undo may want them back.
        assert_eq!(doc.resources().count(), 3);
        assert_eq!(doc.originals().count(), 2);
    }

    /// A picture's entry that inflates far past what the picture could be
    /// is not read to its end: the picture is left out (said missing),
    /// and the document opens. Read whole, one of four megabytes that
    /// inflated to four gigabytes held the engine's memory.
    #[test]
    fn a_picture_entry_inflating_past_its_picture_is_left_out() {
        let mut doc = Document::new(16, 16, ColorMode::Rgb);
        let red = doc.add_resource(2, 2, [255, 0, 0, 255].repeat(4));
        showing(&mut doc, &red, None);
        let whole = save_chitra(&doc).unwrap();
        // The same file with the picture's entry swapped for 40 MB of
        // nothing, which deflates to a few kilobytes.
        let mut zip = ZipArchive::new(Cursor::new(&whole[..])).unwrap();
        let mut out = ZipWriter::new(Cursor::new(Vec::new()));
        for i in 0..zip.len() {
            let mut e = zip.by_index(i).unwrap();
            let name = e.name().to_string();
            let mut body = Vec::new();
            e.read_to_end(&mut body).unwrap();
            out.start_file(&name, SimpleFileOptions::default()).unwrap();
            if name.starts_with("resources/") {
                out.write_all(&vec![0u8; 40 << 20]).unwrap();
            } else {
                out.write_all(&body).unwrap();
            }
        }
        let bomb = out.finish().unwrap().into_inner();
        assert!(bomb.len() < 1 << 20, "small on disk: {}", bomb.len());
        let opened = load_chitra(&bomb).unwrap();
        assert!(opened.resource(&red).unwrap().rgba8.is_empty(), "left out");
    }

    /// A picture the manifest says is larger than the editor holds is not
    /// read at all, nor one whose header says another size: a hundred
    /// names in a 1 MB file, each declared 100000 × 100000, were each read
    /// to the forty gigabytes allowed for them.
    #[test]
    fn a_picture_declared_past_what_is_held_is_not_read() {
        let mut doc = Document::new(16, 16, ColorMode::Rgb);
        let red = doc.add_resource(2, 2, [255, 0, 0, 255].repeat(4));
        showing(&mut doc, &red, None);
        let whole = save_chitra(&doc).unwrap();
        let mut zip = ZipArchive::new(Cursor::new(&whole[..])).unwrap();
        let mut out = ZipWriter::new(Cursor::new(Vec::new()));
        for i in 0..zip.len() {
            let mut e = zip.by_index(i).unwrap();
            let name = e.name().to_string();
            let mut body = Vec::new();
            e.read_to_end(&mut body).unwrap();
            if name == MANIFEST_PATH {
                let mut v: serde_json::Value = serde_json::from_slice(&body).unwrap();
                let r = &mut v["document"]["resources"][&red];
                r["width"] = serde_json::json!(100000);
                r["height"] = serde_json::json!(100000);
                body = v.to_string().into_bytes();
            }
            out.start_file(&name, SimpleFileOptions::default()).unwrap();
            out.write_all(&body).unwrap();
        }
        let tampered = out.finish().unwrap().into_inner();
        let opened = load_chitra(&tampered).unwrap();
        assert!(
            opened.resource(&red).is_none_or(|r| r.rgba8.is_empty()),
            "left out"
        );
        assert!(!png_header_says(
            b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\x02\0\0\0\x03",
            2,
            2
        ));
        assert!(png_header_says(
            b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\x02\0\0\0\x02",
            2,
            2
        ));
    }

    /// A draft's fonts are stored, not deflated — they are written after
    /// every edit and never change between two — and open as they went
    /// in; a file saved still deflates them.
    #[test]
    fn a_drafts_fonts_are_stored_and_come_back() {
        let mut doc = Document::new(16, 16, ColorMode::Rgb);
        let mut spec = chitrakar_doc::TextSpec::new(
            "a",
            12.0,
            chitrakar_color::AuthoredColor::Srgb {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 1.0,
            },
        );
        spec.font = "Face".into();
        let root = doc.root();
        doc.apply(Command::AddNode {
            parent: root,
            index: 0,
            node: Box::new(Node::text("t", spec)),
        })
        .unwrap();
        // A face's worth of bytes that deflate well, as a font's tables do.
        let face: Vec<u8> = (0..200_000u32).map(|i| (i % 7) as u8).collect();
        let fonts = [("Face", face.as_slice())];
        let skeleton = save_chitra_skeleton(&doc, &fonts).unwrap();
        let whole = save_chitra_with_fonts(&doc, &fonts).unwrap();
        assert!(skeleton.len() > face.len(), "stored: {}", skeleton.len());
        assert!(whole.len() < face.len() / 10, "deflated: {}", whole.len());
        for bytes in [&skeleton, &whole] {
            let opened = load_chitra_with_fonts(bytes).unwrap();
            assert_eq!(opened.fonts, vec![("Face".to_string(), face.clone())]);
        }
    }

    /// A face the file lists that no text of it is set in is not said
    /// of: a manifest listing a hundred thousand filled the notes with
    /// faces nothing used.
    #[test]
    fn a_listed_face_no_text_uses_is_passed_over() {
        let doc = Document::new(16, 16, ColorMode::Rgb);
        let face = vec![1u8; 64];
        let fonts = [("Unused", face.as_slice()), ("Unread", &[][..])];
        let saved = save_chitra_with_fonts(&doc, &fonts).unwrap();
        let opened = load_chitra_with_fonts(&saved).unwrap();
        assert!(opened.lost.is_empty(), "{:?}", opened.lost);
    }

    /// A draft is a skeleton and its parts: the skeleton holds neither the
    /// pictures nor the originals, and opened with its parts put back it
    /// is the document a whole save would have opened as.
    #[test]
    fn a_skeleton_with_its_parts_put_back_is_the_whole_document() {
        let mut doc = Document::new(16, 16, ColorMode::Rgb);
        let red = doc.add_resource(2, 2, [255, 0, 0, 255].repeat(4));
        let raw = doc.add_original("photo.dng", b"a camera's raw file".to_vec());
        showing(&mut doc, &red, Some(&raw));
        let mut kept = WrittenPictures::default();
        let skeleton = save_chitra_skeleton(&doc, &[]).unwrap();
        let whole = save_chitra(&doc).unwrap();
        // Without the original's bytes or the picture's entry: by size it
        // cannot be told, since its manifest is stored and the whole
        // file's deflated.
        let holds = |zip: &[u8], what: &[u8]| zip.windows(what.len()).any(|w| w == what);
        assert!(!holds(&skeleton, b"a camera's raw file"));
        assert!(holds(&whole, b"a camera's raw file"));
        assert!(!holds(&skeleton, format!("resources/{red}.png").as_bytes()));
        let parts = draft_parts(&doc, &mut kept);
        assert_eq!(
            parts,
            vec![format!("resources/{red}.png"), format!("originals/{raw}")]
        );

        let mut opened = load_chitra(&skeleton).unwrap();
        assert!(
            opened.resource(&red).unwrap().rgba8.is_empty(),
            "the skeleton holds no pixels"
        );
        assert!(opened.original(&raw).is_none());
        let mut theirs = WrittenPictures::default();
        for name in &parts {
            let bytes = draft_part(&doc, &mut kept, name).unwrap().unwrap();
            assert!(
                restore_part(&mut opened, &mut theirs, name, bytes.to_vec(), 0),
                "{name}"
            );
        }
        let from_whole = load_chitra(&whole).unwrap();
        assert_eq!(spelled_out(&opened), spelled_out(&from_whole));
        assert_eq!(
            opened.resource(&red).unwrap().rgba8,
            from_whole.resource(&red).unwrap().rgba8
        );
        assert_eq!(
            opened.original(&raw).unwrap().bytes,
            from_whole.original(&raw).unwrap().bytes
        );
        // The PNG put back is kept, so the next save does not make it again.
        assert_eq!(theirs.len(), 1);
        // Bytes that are not what the document says belong there are not
        // taken, nor is a name that is not a part.
        assert!(!restore_part(
            &mut opened,
            &mut theirs,
            &format!("originals/{raw}"),
            b"else".to_vec(),
            0
        ));
        assert!(!restore_part(
            &mut opened,
            &mut theirs,
            "manifest.json",
            Vec::new(),
            0
        ));
        assert!(draft_part(&doc, &mut kept, "resources/nothing.png")
            .unwrap()
            .is_none());
    }

    /// A file's pictures are written again as they were read, and one made
    /// elsewhere (a worker's) as if it had been made here: made again, each
    /// was half a second of the page's own time after every photograph
    /// opened. Only a PNG of that picture's size is taken.
    #[test]
    fn pictures_read_or_made_elsewhere_are_not_made_again() {
        let mut doc = Document::new(16, 16, ColorMode::Rgb);
        let red = doc.add_resource(2, 3, [255, 0, 0, 255].repeat(6));
        showing(&mut doc, &red, None);
        let name = format!("resources/{red}.png");
        let file = save_chitra(&doc).unwrap();
        let opened = load_chitra_with_fonts(&file).unwrap();
        assert_eq!(opened.written.len(), 1);
        assert!(part_unmade(&opened.doc, &opened.written, &name).is_none());

        let mut kept = WrittenPictures::default();
        let unmade = part_unmade(&doc, &kept, &name).expect("yet to be made");
        let png = crate::encode_png(unmade.width, unmade.height, &unmade.rgba8).unwrap();
        let other = crate::encode_png(5, 5, &[9; 100]).unwrap();
        assert!(!keep_part(&doc, &mut kept, &name, other));
        assert!(!keep_part(
            &doc,
            &mut kept,
            "resources/none.png",
            png.clone()
        ));
        assert!(!keep_part(&doc, &mut kept, "manifest.json", png.clone()));
        assert!(kept.is_empty());
        assert!(keep_part(&doc, &mut kept, &name, png.clone()));
        assert!(part_unmade(&doc, &kept, &name).is_none());
        assert_eq!(*draft_part(&doc, &mut kept, &name).unwrap().unwrap(), png);
    }

    /// A picture's PNG is made once and written again by the next save;
    /// what a save keeps is only what its document holds; and a picture
    /// that is not the one a PNG was kept for under its id is encoded
    /// afresh.
    #[test]
    fn a_pictures_png_is_kept_from_one_save_to_the_next() {
        let mut doc = Document::new(16, 16, ColorMode::Rgb);
        let red = doc.add_resource(2, 2, [255, 0, 0, 255].repeat(4));
        let blue = doc.add_resource(2, 2, [0, 0, 255, 255].repeat(4));
        showing(&mut doc, &red, None);
        showing(&mut doc, &blue, None);
        let mut kept = WrittenPictures::default();
        let first = save_chitra_keeping(&doc, &[], &mut kept).unwrap();
        assert_eq!(kept.len(), 2);
        let png_of = |k: &WrittenPictures, id: &str| k.by_id[id].1.clone();
        let red_png = png_of(&kept, &red);
        let second = save_chitra_keeping(&doc, &[], &mut kept).unwrap();
        assert_eq!(first, second, "the same file");
        assert!(
            std::sync::Arc::ptr_eq(&red_png, &png_of(&kept, &red)),
            "not encoded again"
        );
        assert_eq!(
            first,
            save_chitra(&doc).unwrap(),
            "and the file a save without them writes"
        );

        let mut other = Document::new(16, 16, ColorMode::Rgb);
        other.add_resource(2, 2, [255, 0, 0, 255].repeat(4));
        showing(&mut other, &red, None);
        save_chitra_keeping(&other, &[], &mut kept).unwrap();
        assert_eq!(kept.len(), 1, "only the pictures still held");
        assert!(!kept.by_id.contains_key(&blue));

        // Other pixels under an id are not taken for it: a picture is
        // found by what it is, so they would have stood in for the real
        // one wherever it was placed again.
        assert!(!other.restore_resource_bytes(&red, [0, 255, 0, 255].repeat(4)));
        assert_eq!(&other.resource(&red).unwrap().rgba8[..4], &[255, 0, 0, 255]);
    }

    /// A document written out in full, in a fixed order: every field of
    /// every node, the page's own settings, its guides, its swatches,
    /// its resources and what is picked out.
    ///
    /// Spelled out rather than serialized, because serializing is the
    /// thing under test — two documents compared as JSON agree about
    /// every field the JSON has, and say nothing at all about a field it
    /// has lost. `Debug` prints what is there. The order is the tree's
    /// own, since the nodes live in a hash map and its order says
    /// nothing.
    ///
    /// Every accessor the document has, and a new piece of document
    /// state has to be added here — the same rule the shared fixture
    /// keeps for commands. Anything left out is invisible to the audit,
    /// which is exactly as bad as not having written the audit: the
    /// regions a document keeps by name were added a chunk after this
    /// and slipped through until they were named here too.
    fn spelled_out(doc: &Document) -> String {
        fn walk(doc: &Document, id: chitrakar_doc::NodeId, out: &mut String) {
            out.push_str(&format!("{id:?} {:#?}\n", doc.node(id).unwrap()));
            for child in doc.children_of(id).unwrap_or_default() {
                walk(doc, *child, out);
            }
        }
        let mut out = format!(
            // On one line each: a difference is reported as the line it
            // fell on, and a pretty-printed list puts its own bracket on
            // a line of its own, which says nothing about what changed.
            "{:?}\n{:?}\n{:?}\n{:?}\n{:?}\n{:?}\nprofile {:?} bytes\n",
            doc.meta,
            doc.selection(),
            doc.guides(),
            doc.swatches(),
            doc.styles(),
            doc.regions(),
            doc.cmyk_profile_bytes().map(<[u8]>::len)
        );
        for (id, resource) in doc.resources() {
            out.push_str(&format!(
                "resource {id} {}x{} {} bytes\n",
                resource.width,
                resource.height,
                resource.rgba8.len()
            ));
        }
        for (id, original) in doc.originals() {
            out.push_str(&format!(
                "original {id} {:?} {} bytes\n",
                original.name,
                original.bytes.len()
            ));
        }
        walk(doc, doc.root(), &mut out);
        out
    }

    /// The first line of two written-out documents that differs, for a
    /// message that says something without printing either of them.
    fn first_difference(a: &str, b: &str) -> String {
        a.lines()
            .zip(b.lines())
            .find(|(x, y)| x != y)
            .map(|(x, y)| format!("{} became {}", x.trim(), y.trim()))
            .unwrap_or_else(|| "one is longer than the other".into())
    }

    /// A file can say anything.
    ///
    /// A `.chitra` is a thing a person opens, and what it says about
    /// itself is the only account of it there is: the page's size, and
    /// every resource's, come out of a manifest, while the pixels come
    /// out of entries beside it. So the sizes are numbers arriving from
    /// outside exactly as the ones the app sends are, and they end the
    /// same two ways — an allocation nobody can serve, or arithmetic
    /// that overflows before anything is checked. Refused is the
    /// answer; opening it and falling over is not.
    #[test]
    fn a_file_that_says_anything_is_refused_rather_than_believed() {
        // A document with a picture in it, to have something real to
        // take apart.
        let mut doc = Document::new(20, 16, ColorMode::Rgb);
        let id = doc.add_resource(2, 2, vec![255u8; 16]);
        let root = doc.root();
        doc.apply(Command::AddNode {
            parent: root,
            index: 0,
            node: Box::new(Node::raster(
                "picture",
                chitrakar_doc::RasterRef {
                    resource_id: id,
                    width: 2,
                    height: 2,
                    corners: None,
                    develop: None,
                },
            )),
        })
        .unwrap();
        let good = save_chitra(&doc).unwrap();
        assert!(load_chitra(&good).is_ok(), "the honest one opens");

        // Nothing, noise, and a truncation: each a file somebody could
        // hand over, none of them one of ours.
        for bytes in [
            Vec::new(),
            b"not a zip at all".to_vec(),
            good[..good.len() / 2].to_vec(),
            good[..8].to_vec(),
        ] {
            assert!(
                load_chitra(&bytes).is_err(),
                "a file that is not one of ours is refused"
            );
        }

        // A manifest is JSON in a zip, so a hostile one is a zip we can
        // write ourselves. The sizes are what it can lie about.
        let rewrite = |patch: &dyn Fn(&mut serde_json::Value)| -> Vec<u8> {
            let mut zip = ZipArchive::new(Cursor::new(good.clone())).unwrap();
            let mut manifest = String::new();
            zip.by_name(MANIFEST_PATH)
                .unwrap()
                .read_to_string(&mut manifest)
                .unwrap();
            let mut value: serde_json::Value = serde_json::from_str(&manifest).unwrap();
            patch(&mut value);
            // Everything else carried over, the resource entries above
            // all: without them the manifest's account of a picture is
            // never held against any bytes, which is the check being
            // aimed at.
            let others: Vec<String> = zip
                .file_names()
                .filter(|n| *n != MANIFEST_PATH)
                .map(String::from)
                .collect();
            let mut out = Vec::new();
            {
                let mut w = ZipWriter::new(Cursor::new(&mut out));
                w.start_file(MANIFEST_PATH, SimpleFileOptions::default())
                    .unwrap();
                w.write_all(value.to_string().as_bytes()).unwrap();
                for name in others {
                    let mut body = Vec::new();
                    zip.by_name(&name).unwrap().read_to_end(&mut body).unwrap();
                    w.start_file(&name, SimpleFileOptions::default()).unwrap();
                    w.write_all(&body).unwrap();
                }
                w.finish().unwrap();
            }
            out
        };

        // A page bigger than can be drawn. Sixteen bytes a pixel, so
        // believing it is asking for memory nobody has.
        let huge_page = rewrite(&|v| {
            v["document"]["meta"]["width"] = 400_000.into();
            v["document"]["meta"]["height"] = 400_000.into();
        });
        assert!(load_chitra(&huge_page).is_err(), "a page too big to draw");

        // A resource whose two sides multiplied pass what a `u32` holds.
        // The bytes for it live outside the manifest, so the two are
        // made to agree on the way in — and that check is arithmetic
        // that has to hold for any pair the file names.
        let huge_resource = rewrite(&|v| {
            let resources = v["document"]["resources"].as_object_mut().unwrap();
            for (_, r) in resources.iter_mut() {
                r["width"] = 65_536.into();
                r["height"] = 65_536.into();
            }
        });
        // Opened or refused, either is an answer; falling over is not.
        let _ = load_chitra(&huge_resource);

        // And one that says its format is from the future.
        let ahead = rewrite(&|v| v["format_version"] = 9_999.into());
        assert!(
            load_chitra(&ahead).is_err(),
            "a file written by something newer says so"
        );
    }

    /// Layers cannot be nested past what a stack can walk, and a file
    /// saying they are is refused.
    ///
    /// A deep tree is a *legal* tree — no cycle, no layer named twice, and
    /// the check for those walks it with a stack of its own and is fine. But
    /// every walk that recurses is as deep as the tree: the renderer's
    /// compositing, the check for a copy of itself, the exporters. Ten
    /// thousand groups inside one another overflowed the stack and took the
    /// process with it, and the editor reached that before any file did —
    /// the copy check runs after every structural edit, so building the
    /// nesting was enough.
    ///
    /// So there is a stated limit, the way there is one on how large a page
    /// may be, and it is checked in both places: a command that would nest
    /// past it is refused, and so is a file that says it already has. The
    /// depth is measured iteratively, because measuring it must be safe on
    /// a tree that is too deep to walk.
    #[test]
    fn layers_cannot_be_nested_past_what_a_stack_can_walk() {
        let limit = chitrakar_doc::MAX_DEPTH;
        // Up to the limit is allowed, and the page it makes still draws —
        // which is the other half of the claim: the number is a limit, not
        // a wall a little before one.
        let mut doc = Document::new(16, 12, ColorMode::Rgb);
        let mut parent = doc.root();
        for i in 0..limit {
            doc.apply(Command::AddNode {
                parent,
                index: 0,
                node: Box::new(Node::group(&format!("g{i}"))),
            })
            .unwrap_or_else(|e| panic!("nesting {i} deep is allowed: {e}"));
            parent = doc.children_of(parent).unwrap()[0];
        }
        // The innermost one gets something to draw, so the walk really
        // goes all the way down.
        doc.apply(Command::AddNode {
            parent,
            index: 0,
            node: Box::new(Node::vector(
                "shape",
                chitrakar_doc::VectorShape::Rect {
                    width: 8.0,
                    height: 6.0,
                    radius: 0.0,
                },
            )),
        })
        .expect_err("one past the limit is refused");
        assert!(
            chitrakar_render::render(&doc).is_ok(),
            "a page nested to the limit still draws"
        );
        let bytes = save_chitra(&doc).unwrap();
        assert!(
            load_chitra(&bytes).is_ok(),
            "and the file it saves to opens again"
        );

        // A file saying it is deeper than that is refused rather than
        // opened and drawn. Written by hand, since nothing here will make
        // one: a chain of groups, each holding the next.
        let deep = {
            let mut zip = ZipArchive::new(Cursor::new(bytes.clone())).unwrap();
            let mut manifest = String::new();
            zip.by_name(MANIFEST_PATH)
                .unwrap()
                .read_to_string(&mut manifest)
                .unwrap();
            let mut value: serde_json::Value = serde_json::from_str(&manifest).unwrap();
            let n = limit as u64 + 40;
            let mut nodes = serde_json::Map::new();
            let mut children = serde_json::Map::new();
            let plain = serde_json::to_value(Node::group("g")).unwrap();
            for id in 0..=n {
                nodes.insert(id.to_string(), plain.clone());
                children.insert(
                    id.to_string(),
                    if id < n {
                        serde_json::json!([id + 1])
                    } else {
                        serde_json::json!([])
                    },
                );
            }
            value["document"]["nodes"] = serde_json::Value::Object(nodes);
            value["document"]["children"] = serde_json::Value::Object(children);
            value["document"]["root"] = serde_json::json!(0);
            value["document"]["next_id"] = serde_json::json!(n + 1);
            let mut out = Vec::new();
            {
                let mut w = ZipWriter::new(Cursor::new(&mut out));
                w.start_file(MANIFEST_PATH, SimpleFileOptions::default())
                    .unwrap();
                w.write_all(value.to_string().as_bytes()).unwrap();
                w.finish().unwrap();
            }
            out
        };
        let said = load_chitra(&deep)
            .expect_err("a file nested past the limit is refused")
            .to_string();
        assert!(said.contains("nested more than"), "and says why: {said}");
    }

    /// A file whose page or group names no list of what it holds opens,
    /// and a layer can be added to it: the first one added stopped the
    /// engine. One whose page is a shape is refused for what it is: it
    /// opened blank, its layers gone, and nothing could be drawn on it.
    #[test]
    fn a_files_holders_without_lists_open_and_take_layers() {
        let mut doc = Document::new(16, 16, ColorMode::Rgb);
        let root = doc.root();
        doc.apply(Command::AddNode {
            parent: root,
            index: 0,
            node: Box::new(Node::group("g")),
        })
        .unwrap();
        let bytes = save_chitra(&doc).unwrap();
        let rewrite = |edit: &dyn Fn(&mut serde_json::Value)| {
            let mut zip = ZipArchive::new(Cursor::new(bytes.clone())).unwrap();
            let mut manifest = String::new();
            zip.by_name(MANIFEST_PATH)
                .unwrap()
                .read_to_string(&mut manifest)
                .unwrap();
            let mut value: serde_json::Value = serde_json::from_str(&manifest).unwrap();
            edit(&mut value);
            let mut out = Vec::new();
            {
                let mut w = ZipWriter::new(Cursor::new(&mut out));
                w.start_file(MANIFEST_PATH, SimpleFileOptions::default())
                    .unwrap();
                w.write_all(value.to_string().as_bytes()).unwrap();
                w.finish().unwrap();
            }
            out
        };
        let listless = rewrite(&|v| {
            let children = v["document"]["children"].as_object_mut().unwrap();
            let group = children
                .iter()
                .find(|(k, _)| k.as_str() != "0")
                .map(|(k, _)| k.clone())
                .unwrap();
            children.remove(&group);
        });
        let mut opened = load_chitra(&listless).expect("opens");
        let group = opened.children_of(opened.root()).unwrap()[0];
        opened
            .apply(Command::AddNode {
                parent: group,
                index: 0,
                node: Box::new(Node::group("inside")),
            })
            .expect("and a layer goes into the group");
        let page_a_shape = rewrite(&|v| {
            let root = v["document"]["root"].to_string();
            let shape = serde_json::to_value(Node::vector(
                "s",
                chitrakar_doc::VectorShape::Rect {
                    width: 1.0,
                    height: 1.0,
                    radius: 0.0,
                },
            ))
            .unwrap();
            v["document"]["nodes"][root.as_str()] = shape;
        });
        assert!(
            load_chitra(&page_a_shape).is_err(),
            "a page that is a shape"
        );
    }

    /// A file whose id counter is behind the ids in it opens, and the next
    /// layer added does not overwrite one that is already there.
    ///
    /// The counter is bookkeeping: nothing looks at it and it is only ever
    /// handed out. But it is written into the file with everything else,
    /// and a file saying a smaller number than the ids it holds is a file
    /// where the next `AddNode` takes an id that is already somebody's —
    /// the node under it is replaced, and the tree is left with two places
    /// claiming the same layer. Before this, adding one layer to such a
    /// document silently ate another: the layer named "layer 0" came back
    /// as the new one.
    ///
    /// Put right rather than refused, and the difference is the point:
    /// where a file's account of its artwork contradicts the artwork — a
    /// resource whose size does not match its bytes — there is nothing to
    /// do but refuse it, which the audit above checks. A counter is not
    /// the artwork, and throwing somebody's work away over a number nobody
    /// sees would be the wrong trade.
    #[test]
    fn a_colour_kept_by_name_comes_back_by_name_and_says_what_the_palette_says() {
        let f = chitrakar_doc::fixture::everything();
        let bytes = save_chitra(&f.doc).unwrap();
        let back = load_chitra(&bytes).unwrap();
        let fill_of = |doc: &Document, id: chitrakar_doc::NodeId| match &doc.node(id).unwrap().kind
        {
            chitrakar_doc::NodeKind::Vector { fill, .. } => {
                fill.clone().expect("the shape is filled")
            }
            other => panic!("expected a shape, got {other:?}"),
        };
        let saved = fill_of(&back, f.under);
        assert_eq!(
            saved.swatch_name(),
            Some("ink"),
            "the reference survives the round trip, not just the colour"
        );
        assert_eq!(saved, fill_of(&f.doc, f.under), "and means the same");

        // A file can disagree with itself: a layer saying "ink" is yellow
        // while the palette says "ink" is blue. Nobody typed that, but a
        // file written by something that changed the palette without
        // walking the page would say it, and a hand-edited one certainly
        // can. The palette is where the name is defined, so that is what
        // opens.
        let mut zip = ZipArchive::new(Cursor::new(bytes)).unwrap();
        let mut manifest = String::new();
        zip.by_name(MANIFEST_PATH)
            .unwrap()
            .read_to_string(&mut manifest)
            .unwrap();
        let mut value: serde_json::Value = serde_json::from_str(&manifest).unwrap();
        let yellow = serde_json::json!({ "Srgb": { "r": 1.0, "g": 1.0, "b": 0.0, "a": 1.0 } });
        let nodes = value["document"]["nodes"]
            .as_object_mut()
            .expect("the manifest lists its layers");
        let mut lied = 0;
        for (_, node) in nodes.iter_mut() {
            let Some(named) = node.pointer_mut("/kind/Vector/fill/Named") else {
                continue;
            };
            named["means"] = yellow.clone();
            lied += 1;
        }
        assert_eq!(lied, 1, "one layer in the fixture reaches for the palette");
        let rest: Vec<(String, Vec<u8>)> = zip
            .file_names()
            .filter(|n| *n != MANIFEST_PATH)
            .map(String::from)
            .collect::<Vec<_>>()
            .into_iter()
            .map(|n| {
                let mut b = Vec::new();
                zip.by_name(&n).unwrap().read_to_end(&mut b).unwrap();
                (n, b)
            })
            .collect();
        let mut out = Vec::new();
        {
            let mut w = ZipWriter::new(Cursor::new(&mut out));
            w.start_file(MANIFEST_PATH, SimpleFileOptions::default())
                .unwrap();
            w.write_all(value.to_string().as_bytes()).unwrap();
            for (name, body) in &rest {
                w.start_file(name, SimpleFileOptions::default()).unwrap();
                w.write_all(body).unwrap();
            }
            w.finish().unwrap();
        }
        let settled = load_chitra(&out).expect("a file that disagrees with itself still opens");
        assert_eq!(
            fill_of(&settled, f.under),
            saved,
            "and opens saying what its palette says"
        );
    }

    #[test]
    fn a_colour_naming_a_colour_naming_a_colour_cannot_go_on_for_ever() {
        // What a name means could itself be a name: a chain a hand-written
        // file can make as long as it likes, and one nothing in the editor
        // makes. `AuthoredColor::flat` walks such a chain without
        // recursing, and so does everything that reads a colour through
        // it — but reading the file into memory in the first place is a
        // recursion of its own, and what holds that line is the JSON
        // parser's nesting limit rather than anything here. Pinned,
        // because it is the reason a named colour is allowed to hold
        // another one at all.
        let mut doc = Document::new(16, 12, ColorMode::Rgb);
        let root = doc.root();
        let mut node = Node::vector(
            "shape",
            chitrakar_doc::VectorShape::Rect {
                width: 8.0,
                height: 8.0,
                radius: 0.0,
            },
        );
        let red = chitrakar_color::AuthoredColor::Srgb {
            r: 1.0,
            g: 0.0,
            b: 0.0,
            a: 1.0,
        };
        if let chitrakar_doc::NodeKind::Vector { fill, .. } = &mut node.kind {
            *fill = Some(red.clone());
        }
        doc.apply(Command::AddNode {
            parent: root,
            index: 0,
            node: Box::new(node),
        })
        .unwrap();
        let id = doc.children_of(root).unwrap()[0];
        let bytes = save_chitra(&doc).unwrap();
        let mut zip = ZipArchive::new(Cursor::new(bytes)).unwrap();
        let mut manifest = String::new();
        zip.by_name(MANIFEST_PATH)
            .unwrap()
            .read_to_string(&mut manifest)
            .unwrap();
        let base: serde_json::Value = serde_json::from_str(&manifest).unwrap();

        // Written as text rather than built as a `serde_json::Value`: a
        // tree that deep cannot be built, printed or dropped without the
        // same recursion this is about, so the test would fall over
        // before the code under it was asked anything.
        let chained = |deep: usize| -> Vec<u8> {
            let mut value = base.clone();
            value["document"]["nodes"][id.0.to_string()]["kind"]["Vector"]["fill"] =
                serde_json::Value::String("the chain goes here".into());
            let mut colour = String::from(r#"{"Srgb":{"r":1.0,"g":0.0,"b":0.0,"a":1.0}}"#);
            for _ in 0..deep {
                colour = format!(r#"{{"Named":{{"name":"x","means":{colour}}}}}"#);
            }
            let text = value
                .to_string()
                .replace(r#""the chain goes here""#, &colour);
            let mut out = Vec::new();
            {
                let mut w = ZipWriter::new(Cursor::new(&mut out));
                w.start_file(MANIFEST_PATH, SimpleFileOptions::default())
                    .unwrap();
                w.write_all(text.as_bytes()).unwrap();
                w.finish().unwrap();
            }
            out
        };

        // A short chain is a colour like any other, and draws as the one
        // at its end.
        let shallow = load_chitra(&chained(8)).expect("a short chain opens");
        let drawn = chitrakar_render::render(&shallow).unwrap().get(4, 4);
        assert_eq!(
            drawn.to_srgb8(),
            [255, 0, 0, 255],
            "and draws as the colour it ends in"
        );

        // A long one is refused, with a reason, rather than taking the
        // process down on the way in.
        let err = load_chitra(&chained(5_000)).expect_err("a chain past the limit is refused");
        let said = err.to_string();
        assert!(
            said.contains("recursion") || said.contains("manifest"),
            "and says why: {said}"
        );
    }

    #[test]
    fn a_file_whose_id_counter_is_behind_does_not_eat_a_layer() {
        let mut doc = Document::new(20, 16, ColorMode::Rgb);
        let root = doc.root();
        for i in 0..3 {
            doc.apply(Command::AddNode {
                parent: root,
                index: i,
                node: Box::new(Node::group(&format!("layer {i}"))),
            })
            .unwrap();
        }
        let good = save_chitra(&doc).unwrap();
        let mut zip = ZipArchive::new(Cursor::new(good.clone())).unwrap();
        let mut manifest = String::new();
        zip.by_name(MANIFEST_PATH)
            .unwrap()
            .read_to_string(&mut manifest)
            .unwrap();
        let mut value: serde_json::Value = serde_json::from_str(&manifest).unwrap();
        assert_eq!(
            value["document"]["next_id"], 4,
            "the honest file counts past the ids it holds"
        );

        // Every number a file could say, including honest ones: none of
        // them may cost a layer.
        for behind in [0u64, 1, 2, 3, 4, 9] {
            value["document"]["next_id"] = behind.into();
            let mut out = Vec::new();
            {
                let mut w = ZipWriter::new(Cursor::new(&mut out));
                w.start_file(MANIFEST_PATH, SimpleFileOptions::default())
                    .unwrap();
                w.write_all(value.to_string().as_bytes()).unwrap();
                w.finish().unwrap();
            }
            let mut back = load_chitra(&out)
                .unwrap_or_else(|e| panic!("a file counting from {behind} opens: {e}"));
            let names = |d: &Document| -> Vec<String> {
                let mut out: Vec<String> = d.nodes().map(|(_, n)| n.name.clone()).collect();
                out.sort();
                out
            };
            let was = names(&back);
            let root = back.root();
            back.apply(Command::AddNode {
                parent: root,
                index: 0,
                node: Box::new(Node::group("new")),
            })
            .unwrap_or_else(|e| panic!("counting from {behind}: a layer can still be added: {e}"));
            let now = names(&back);
            assert_eq!(
                now.len(),
                was.len() + 1,
                "counting from {behind}: adding a layer added one ({was:?} -> {now:?})"
            );
            for name in &was {
                assert!(
                    now.contains(name),
                    "counting from {behind}: {name} is still there ({now:?})"
                );
            }
            // And the tree agrees with itself: every child a group names
            // is a node, and no id is claimed twice.
            let mut seen = std::collections::BTreeSet::new();
            for (id, _) in back.nodes() {
                assert!(seen.insert(*id), "counting from {behind}: {id:?} twice");
            }
            for (id, _) in back.nodes() {
                if let Ok(kids) = back.children_of(*id) {
                    for kid in kids {
                        assert!(
                            back.node(*kid).is_ok(),
                            "counting from {behind}: {id:?} names {kid:?}, which is not there"
                        );
                    }
                }
            }
        }
    }

    /// A file that says its layers are not a tree is refused, rather than
    /// opened and then drawn until the stack runs out.
    ///
    /// A file names the layers there are and names what each group holds as
    /// two separate lists, and nothing about the format stops one of them
    /// naming a layer that is not in the other, naming the same layer
    /// twice, or naming one of its own ancestors. Every command in this
    /// editor keeps the layers a tree, so nothing that has been *applied*
    /// can be in that state — which is exactly why nothing looked.
    ///
    /// A group holding its own ancestor is a walk that never ends. Such a
    /// file opened, and drawing it overflowed the stack and took the
    /// process with it: a crash from being handed a file, which is the
    /// worst way for "a file that says anything is refused rather than
    /// believed" to be untrue.
    ///
    /// Refused where the id counter beside it is repaired, and the
    /// difference is the same one: a counter is bookkeeping and there is a
    /// right answer to put in it, where a cycle is not something anybody
    /// meant and has no reading that keeps their work.
    /// A file zipped again by other tools still opens: a manifest begun
    /// with a byte-order mark, and entries named with backslashes, whose
    /// pictures were all said to be missing. A resolution that is none is
    /// put back to 72, and layers numbered past what the page can count
    /// are refused rather than opened and lost.
    #[test]
    fn a_file_zipped_again_elsewhere_opens() {
        let mut doc = Document::new(4, 4, ColorMode::Rgb);
        let red = doc.add_resource(2, 2, [255, 0, 0, 255].repeat(4));
        showing(&mut doc, &red, None);
        let good = save_chitra(&doc).unwrap();
        let rezip = |manifest: &dyn Fn(String) -> String, name: &dyn Fn(&str) -> String| {
            let mut zip = ZipArchive::new(Cursor::new(good.clone())).unwrap();
            let names: Vec<String> = zip.file_names().map(String::from).collect();
            let mut out = Vec::new();
            {
                let mut w = ZipWriter::new(Cursor::new(&mut out));
                for n in names {
                    let mut body = Vec::new();
                    zip.by_name(&n).unwrap().read_to_end(&mut body).unwrap();
                    if n == MANIFEST_PATH {
                        body = manifest(String::from_utf8(body).unwrap()).into_bytes();
                    }
                    w.start_file(name(&n), SimpleFileOptions::default())
                        .unwrap();
                    w.write_all(&body).unwrap();
                }
                w.finish().unwrap();
            }
            out
        };
        let marked = rezip(&|m| format!("\u{feff}{m}"), &|n| n.to_string());
        assert!(load_chitra(&marked).is_ok(), "a byte-order mark");
        let slashed = rezip(&|m| m, &|n| n.replace('/', "\\"));
        let opened = load_chitra(&slashed).expect("backslashes");
        assert!(
            opened.resource(&red).is_some_and(|r| !r.rgba8.is_empty()),
            "with its pictures"
        );
        let nowhere = rezip(
            &|m| {
                let mut v: serde_json::Value = serde_json::from_str(&m).unwrap();
                v["document"]["meta"]["dpi"] = serde_json::json!(-300.0);
                v.to_string()
            },
            &|n| n.to_string(),
        );
        assert_eq!(load_chitra(&nowhere).unwrap().meta.dpi, 72.0);
        let counted = rezip(
            &|m| {
                let mut v: serde_json::Value = serde_json::from_str(&m).unwrap();
                v["document"]["next_id"] = serde_json::json!(u64::MAX);
                v.to_string()
            },
            &|n| n.to_string(),
        );
        let mut reopened = load_chitra(&counted).expect("a counter far past is put back");
        let root = reopened.root();
        reopened
            .apply(Command::AddNode {
                parent: root,
                index: 0,
                node: Box::new(Node::group("next")),
            })
            .unwrap();
        assert!(reopened.highest_id().unwrap() < 1 << 53);

        // A counter just under the last number: one more layer is given
        // it, the next is refused in words, and what is saved opens.
        let edge = rezip(
            &|m| {
                let mut v: serde_json::Value = serde_json::from_str(&m).unwrap();
                v["document"]["next_id"] = serde_json::json!(chitrakar_doc::LAST_SAFE_ID - 1);
                v.to_string()
            },
            &|n| n.to_string(),
        );
        let mut near = load_chitra(&edge).expect("a counter under the last number opens");
        let root = near.root();
        let add = |doc: &mut Document| {
            doc.apply(Command::AddNode {
                parent: root,
                index: 0,
                node: Box::new(Node::group("one more")),
            })
        };
        add(&mut near).expect("the last number is given");
        assert!(matches!(
            add(&mut near),
            Err(chitrakar_doc::DocError::OutOfNumbers)
        ));
        let saved = save_chitra(&near).unwrap();
        load_chitra(&saved).expect("what it saves, it opens");

        // A number past single precision is refused in words, not opened
        // as infinity to be saved as a file that will not open.
        let past = rezip(
            &|m| {
                let mut v: serde_json::Value = serde_json::from_str(&m).unwrap();
                v["document"]["meta"]["dpi"] = serde_json::json!(1e308);
                v.to_string()
            },
            &|n| n.to_string(),
        );
        assert!(matches!(
            load_chitra(&past),
            Err(ContainerError::PastSinglePrecision)
        ));
    }

    #[test]
    fn a_file_whose_layers_are_not_a_tree_is_refused() {
        let mut doc = Document::new(20, 16, ColorMode::Rgb);
        let root = doc.root();
        doc.apply(Command::AddNode {
            parent: root,
            index: 0,
            node: Box::new(Node::group("outer")),
        })
        .unwrap();
        let outer = doc.children_of(root).unwrap()[0];
        doc.apply(Command::AddNode {
            parent: outer,
            index: 0,
            node: Box::new(Node::group("inner")),
        })
        .unwrap();
        doc.apply(Command::AddNode {
            parent: root,
            index: 1,
            node: Box::new(Node::vector(
                "shape",
                chitrakar_doc::VectorShape::Rect {
                    width: 6.0,
                    height: 4.0,
                    radius: 0.0,
                },
            )),
        })
        .unwrap();
        let shape = doc.children_of(root).unwrap()[1];
        let good = save_chitra(&doc).unwrap();
        assert!(load_chitra(&good).is_ok(), "the honest one opens");
        let (outer, inner, shape) = (outer.0, doc.children_of(outer).unwrap()[0].0, shape.0);

        let rewrite = |patch: &dyn Fn(&mut serde_json::Value)| -> Vec<u8> {
            let mut zip = ZipArchive::new(Cursor::new(good.clone())).unwrap();
            let mut manifest = String::new();
            zip.by_name(MANIFEST_PATH)
                .unwrap()
                .read_to_string(&mut manifest)
                .unwrap();
            let mut value: serde_json::Value = serde_json::from_str(&manifest).unwrap();
            patch(&mut value);
            let others: Vec<String> = zip
                .file_names()
                .filter(|n| *n != MANIFEST_PATH)
                .map(String::from)
                .collect();
            let mut out = Vec::new();
            {
                let mut w = ZipWriter::new(Cursor::new(&mut out));
                w.start_file(MANIFEST_PATH, SimpleFileOptions::default())
                    .unwrap();
                w.write_all(value.to_string().as_bytes()).unwrap();
                for name in others {
                    let mut body = Vec::new();
                    zip.by_name(&name).unwrap().read_to_end(&mut body).unwrap();
                    w.start_file(&name, SimpleFileOptions::default()).unwrap();
                    w.write_all(&body).unwrap();
                }
                w.finish().unwrap();
            }
            out
        };

        for (what, patch) in [
            (
                "a group holding one of its own ancestors",
                Box::new(move |v: &mut serde_json::Value| {
                    v["document"]["children"][inner.to_string()] = serde_json::json!([outer]);
                }) as Box<dyn Fn(&mut serde_json::Value)>,
            ),
            (
                "a group holding itself",
                Box::new(move |v: &mut serde_json::Value| {
                    v["document"]["children"][outer.to_string()] = serde_json::json!([outer]);
                }),
            ),
            (
                "the same layer named twice",
                Box::new(move |v: &mut serde_json::Value| {
                    v["document"]["children"]["0"] = serde_json::json!([outer, outer]);
                }),
            ),
            (
                "two groups both holding one layer",
                Box::new(move |v: &mut serde_json::Value| {
                    v["document"]["children"][outer.to_string()] =
                        serde_json::json!([inner, shape]);
                }),
            ),
            (
                "a child that is not in the file",
                Box::new(|v: &mut serde_json::Value| {
                    v["document"]["children"]["0"] = serde_json::json!([9999]);
                }),
            ),
            (
                "a root that is not in the file",
                Box::new(|v: &mut serde_json::Value| {
                    v["document"]["root"] = serde_json::json!(4242);
                }),
            ),
            (
                "a copy of itself",
                Box::new(move |v: &mut serde_json::Value| {
                    v["document"]["nodes"][shape.to_string()]["kind"] =
                        serde_json::json!({ "Instance": { "of": shape, "replaces": [] } });
                }),
            ),
        ] {
            let bytes = rewrite(&*patch);
            let refused = load_chitra(&bytes);
            assert!(refused.is_err(), "{what} is refused rather than opened");
            let said = refused.unwrap_err().to_string();
            assert!(
                said.contains("do not make sense together"),
                "{what} is refused for the right reason: {said}"
            );
        }
    }

    /// Every field a `.chitra` was ever given, taken back out again.
    ///
    /// The one rule this format has is that an old file keeps opening:
    /// a new node kind or a new field is additive, written with
    /// `#[serde(default)]` so that a manifest from before it existed
    /// reads as whatever that default is. Nothing checked it. A field
    /// added without the attribute makes every file anybody has ever
    /// saved unopenable, and the way that is found out is somebody's
    /// work refusing to open.
    ///
    /// So: save the document of everything, then take each key of the
    /// manifest out on its own and see whether the file still opens. The
    /// ones it cannot do without are named here — they are the fields
    /// the format has had since the beginning, and by the rule above
    /// that list is finished. A field added without a default joins it,
    /// and this test says which one.
    ///
    /// An enum's tag is not one of these questions: it is a single-key
    /// object whose one key says which variant, so removing it is not
    /// "a file from before this field" but a file that says nothing at
    /// all. Those are skipped, and the hostile-file test above is where
    /// nonsense belongs.
    #[test]
    fn a_file_written_before_a_field_existed_still_opens() {
        /// The three objects whose keys are data rather than field names:
        /// a node id, a node id, a content address. Taking a key out of
        /// one of them is not "a file from before this field existed", it
        /// is a file with a layer missing.
        const KEYED_BY_DATA: &[&str] = &["nodes", "children", "resources", "originals"];

        /// Every (object path, key) pair worth removing. `named` is
        /// whether the object we are in is one whose keys are field
        /// names, which is the only kind a removal means anything in.
        fn keys(v: &serde_json::Value, at: String, named: bool, out: &mut Vec<(String, String)>) {
            match v {
                serde_json::Value::Object(map) => {
                    for (k, child) in map {
                        // A single-key object whose key is a variant's
                        // name is an enum's tag: its one key says which
                        // variant, so removing it is not a question about
                        // additive fields either. One whose key is a
                        // field's is a struct with one field — an invert's
                        // amount, a pixelate's size — and was passed over
                        // with the tags, so a one-field filter or
                        // adjustment could lose its field without this
                        // audit asking. Variants are named in capitals and
                        // fields in small letters, which tells them apart.
                        let tag = map.len() == 1 && k.starts_with(char::is_uppercase);
                        if named && !tag {
                            out.push((at.clone(), k.clone()));
                        }
                        keys(
                            child,
                            format!("{at}/{k}"),
                            !KEYED_BY_DATA.contains(&k.as_str()),
                            out,
                        );
                    }
                }
                serde_json::Value::Array(items) => {
                    for (i, child) in items.iter().enumerate() {
                        keys(child, format!("{at}/{i}"), named, out);
                    }
                }
                _ => {}
            }
        }
        fn at_path<'a>(
            v: &'a mut serde_json::Value,
            path: &str,
        ) -> Option<&'a mut serde_json::Value> {
            let mut cur = v;
            for step in path.split('/').filter(|s| !s.is_empty()) {
                cur = match cur {
                    serde_json::Value::Object(m) => m.get_mut(step)?,
                    serde_json::Value::Array(a) => a.get_mut(step.parse::<usize>().ok()?)?,
                    _ => return None,
                };
            }
            Some(cur)
        }

        // Where the format has always had a field, and which. Each entry
        // is a place in the manifest with its numbers taken out and the
        // field that place cannot do without — the fields that were there
        // from the beginning, which by the rule above is a finished list.
        // It is asserted in both directions: a field added without a
        // default joins it and the test names the place, and an entry that
        // has stopped being needed has to leave.
        const ALWAYS: &[&str] = &[
            // A layer comp is a name and the layers it keeps, and a layer
            // kept cannot be missing which it is or how it was shown —
            // the same twelve a layer's own placement wants. A file from
            // before comps has none, and `comps` itself defaults.
            "/document/comps/*/layers/*/transform:a",
            "/document/comps/*/layers/*/transform:b",
            "/document/comps/*/layers/*/transform:c",
            "/document/comps/*/layers/*/transform:d",
            "/document/comps/*/layers/*/transform:e",
            "/document/comps/*/layers/*/transform:f",
            "/document/comps/*/layers/*:id",
            "/document/comps/*/layers/*:opacity",
            "/document/comps/*/layers/*:transform",
            "/document/comps/*/layers/*:visible",
            "/document/comps/*:layers",
            "/document/comps/*:name",
            "/document/meta:color_mode",
            "/document/meta:dpi",
            "/document/meta:height",
            "/document/meta:width",
            // A gradient map is a ramp of colours, and a stop cannot be
            // missing where it sits or what colour it is. The same twelve
            // a vector's own gradient wants, in the one adjustment that
            // is stated by a list rather than by numbers.
            "/document/nodes/*/kind/Adjustment/Curves:points",
            // A levels adjustment: all five numbers are required, as the
            // curves' points are — an adjustment written before it existed
            // never held one, so nothing old is refused.
            "/document/nodes/*/kind/Adjustment/Levels:gamma",
            "/document/nodes/*/kind/Adjustment/Levels:in_black",
            "/document/nodes/*/kind/Adjustment/Levels:in_white",
            "/document/nodes/*/kind/Adjustment/Levels:out_black",
            "/document/nodes/*/kind/Adjustment/Levels:out_white",
            "/document/nodes/*/kind/Adjustment/GradientMap/stops/*:color",
            "/document/nodes/*/kind/Adjustment/GradientMap/stops/*:offset",
            "/document/nodes/*/kind/Adjustment/GradientMap/stops/*/color/Named:means",
            "/document/nodes/*/kind/Adjustment/GradientMap/stops/*/color/Named:name",
            "/document/nodes/*/kind/Adjustment/GradientMap/stops/*/color/Named/means/Srgb:a",
            "/document/nodes/*/kind/Adjustment/GradientMap/stops/*/color/Named/means/Srgb:b",
            "/document/nodes/*/kind/Adjustment/GradientMap/stops/*/color/Named/means/Srgb:g",
            "/document/nodes/*/kind/Adjustment/GradientMap/stops/*/color/Named/means/Srgb:r",
            "/document/nodes/*/kind/Adjustment/GradientMap/stops/*/color/Srgb:a",
            "/document/nodes/*/kind/Adjustment/GradientMap/stops/*/color/Srgb:b",
            "/document/nodes/*/kind/Adjustment/GradientMap/stops/*/color/Srgb:g",
            "/document/nodes/*/kind/Adjustment/GradientMap/stops/*/color/Srgb:r",
            // A bevel is all its numbers and both its colours: an effect
            // written before it existed was never one, so nothing old is
            // refused for wanting them.
            "/document/nodes/*/effects/*/Bevel/highlight/Srgb:a",
            "/document/nodes/*/effects/*/Bevel/highlight/Srgb:b",
            "/document/nodes/*/effects/*/Bevel/highlight/Srgb:g",
            "/document/nodes/*/effects/*/Bevel/highlight/Srgb:r",
            "/document/nodes/*/effects/*/Bevel/shadow/Srgb:a",
            "/document/nodes/*/effects/*/Bevel/shadow/Srgb:b",
            "/document/nodes/*/effects/*/Bevel/shadow/Srgb:g",
            "/document/nodes/*/effects/*/Bevel/shadow/Srgb:r",
            "/document/nodes/*/effects/*/Bevel:altitude",
            "/document/nodes/*/effects/*/Bevel:depth",
            "/document/nodes/*/effects/*/Bevel:highlight",
            "/document/nodes/*/effects/*/Bevel:lx",
            "/document/nodes/*/effects/*/Bevel:ly",
            "/document/nodes/*/effects/*/Bevel:opacity",
            "/document/nodes/*/effects/*/Bevel:shadow",
            "/document/nodes/*/effects/*/Bevel:size",
            "/document/nodes/*/effects/*/ColorOverlay/color/Named/means/Srgb:a",
            "/document/nodes/*/effects/*/ColorOverlay/color/Named/means/Srgb:b",
            "/document/nodes/*/effects/*/ColorOverlay/color/Named/means/Srgb:g",
            "/document/nodes/*/effects/*/ColorOverlay/color/Named/means/Srgb:r",
            "/document/nodes/*/effects/*/ColorOverlay/color/Named:means",
            "/document/nodes/*/effects/*/ColorOverlay/color/Named:name",
            "/document/nodes/*/effects/*/ColorOverlay:color",
            "/document/nodes/*/effects/*/ColorOverlay:opacity",
            "/document/nodes/*/effects/*/DropShadow/color/Srgb:a",
            "/document/nodes/*/effects/*/DropShadow/color/Srgb:b",
            "/document/nodes/*/effects/*/DropShadow/color/Srgb:g",
            "/document/nodes/*/effects/*/DropShadow/color/Srgb:r",
            "/document/nodes/*/effects/*/DropShadow:blur",
            "/document/nodes/*/effects/*/DropShadow:color",
            "/document/nodes/*/effects/*/DropShadow:dx",
            "/document/nodes/*/effects/*/DropShadow:dy",
            "/document/nodes/*/effects/*/DropShadow:opacity",
            "/document/nodes/*/effects/*/InnerShadow/color/Srgb:a",
            "/document/nodes/*/effects/*/InnerShadow/color/Srgb:b",
            "/document/nodes/*/effects/*/InnerShadow/color/Srgb:g",
            "/document/nodes/*/effects/*/InnerShadow/color/Srgb:r",
            "/document/nodes/*/effects/*/InnerShadow:blur",
            "/document/nodes/*/effects/*/InnerShadow:color",
            "/document/nodes/*/effects/*/InnerShadow:dx",
            "/document/nodes/*/effects/*/InnerShadow:dy",
            "/document/nodes/*/effects/*/InnerShadow:opacity",
            "/document/nodes/*/effects/*/Outline/color/Srgb:a",
            "/document/nodes/*/effects/*/Outline/color/Srgb:b",
            "/document/nodes/*/effects/*/Outline/color/Srgb:g",
            "/document/nodes/*/effects/*/Outline/color/Srgb:r",
            "/document/nodes/*/effects/*/Outline:color",
            "/document/nodes/*/effects/*/Outline:opacity",
            "/document/nodes/*/effects/*/Outline:width",
            "/document/nodes/*/kind/Artboard/background/Named/means/Srgb:a",
            "/document/nodes/*/kind/Artboard/background/Named/means/Srgb:b",
            "/document/nodes/*/kind/Artboard/background/Named/means/Srgb:g",
            "/document/nodes/*/kind/Artboard/background/Named/means/Srgb:r",
            "/document/nodes/*/kind/Artboard/background/Named:means",
            "/document/nodes/*/kind/Artboard/background/Named:name",
            "/document/nodes/*/kind/Artboard/background/Srgb:a",
            "/document/nodes/*/kind/Artboard/background/Srgb:b",
            "/document/nodes/*/kind/Artboard/background/Srgb:g",
            "/document/nodes/*/kind/Artboard/background/Srgb:r",
            "/document/nodes/*/kind/Artboard:height",
            "/document/nodes/*/kind/Artboard:width",
            "/document/nodes/*/kind/Clone/strokes/*/color/Srgb:a",
            "/document/nodes/*/kind/Clone/strokes/*/color/Srgb:b",
            "/document/nodes/*/kind/Clone/strokes/*/color/Srgb:g",
            "/document/nodes/*/kind/Clone/strokes/*/color/Srgb:r",
            "/document/nodes/*/kind/Clone/strokes/*:color",
            "/document/nodes/*/kind/Clone/strokes/*:points",
            "/document/nodes/*/kind/Clone/strokes/*:radii",
            // Grain is a function of position and of these four numbers
            // and of nothing else, so a file missing any one of them is
            // a file that grains differently — which is not a default
            // anyone could pick, and why none of them has one.
            "/document/nodes/*/kind/Filter/Noise:amount",
            "/document/nodes/*/kind/Filter/Noise:grain",
            "/document/nodes/*/kind/Filter/Noise:mono",
            "/document/nodes/*/kind/Filter/Noise:seed",
            "/document/nodes/*/kind/Instance:of",
            // A stroke laid down inside a region carries the region,
            // and a region is a mask: as required inside a stroke as it
            // is on a layer.
            "/document/nodes/*/kind/Paint/strokes/*/clip/kind/Vector/shape/Rect:height",
            "/document/nodes/*/kind/Paint/strokes/*/clip/kind/Vector/shape/Rect:width",
            "/document/nodes/*/kind/Paint/strokes/*/clip/kind/Vector/transform:a",
            "/document/nodes/*/kind/Paint/strokes/*/clip/kind/Vector/transform:b",
            "/document/nodes/*/kind/Paint/strokes/*/clip/kind/Vector/transform:c",
            "/document/nodes/*/kind/Paint/strokes/*/clip/kind/Vector/transform:d",
            "/document/nodes/*/kind/Paint/strokes/*/clip/kind/Vector/transform:e",
            "/document/nodes/*/kind/Paint/strokes/*/clip/kind/Vector/transform:f",
            "/document/nodes/*/kind/Paint/strokes/*/clip/kind/Vector:shape",
            "/document/nodes/*/kind/Paint/strokes/*/clip/kind/Vector:transform",
            "/document/nodes/*/kind/Paint/strokes/*/clip:invert",
            "/document/nodes/*/kind/Paint/strokes/*/clip:kind",
            "/document/nodes/*/kind/Paint/strokes/*/color/Cmyk:a",
            "/document/nodes/*/kind/Paint/strokes/*/color/Cmyk:c",
            "/document/nodes/*/kind/Paint/strokes/*/color/Cmyk:k",
            "/document/nodes/*/kind/Paint/strokes/*/color/Cmyk:m",
            "/document/nodes/*/kind/Paint/strokes/*/color/Cmyk:y",
            "/document/nodes/*/kind/Paint/strokes/*/color/Srgb:a",
            "/document/nodes/*/kind/Paint/strokes/*/color/Srgb:b",
            "/document/nodes/*/kind/Paint/strokes/*/color/Srgb:g",
            "/document/nodes/*/kind/Paint/strokes/*/color/Srgb:r",
            "/document/nodes/*/kind/Paint/strokes/*:color",
            "/document/nodes/*/kind/Paint/strokes/*:points",
            "/document/nodes/*/kind/Paint/strokes/*:radii",
            // A path is its points and whether it closes; the rest of what
            // one can hold — its smoothing, its handles, its subpaths —
            // is additive and reads as absent.
            // A radial gradient's own three, and the stops every gradient
            // needs — required the same way a linear one's are.
            "/document/nodes/*/kind/Vector/gradient/Radial/stops/*/color/Srgb:a",
            "/document/nodes/*/kind/Vector/gradient/Radial/stops/*/color/Srgb:b",
            "/document/nodes/*/kind/Vector/gradient/Radial/stops/*/color/Srgb:g",
            "/document/nodes/*/kind/Vector/gradient/Radial/stops/*/color/Srgb:r",
            "/document/nodes/*/kind/Vector/gradient/Radial/stops/*:color",
            "/document/nodes/*/kind/Vector/gradient/Radial/stops/*:offset",
            "/document/nodes/*/kind/Vector/gradient/Radial:center",
            "/document/nodes/*/kind/Vector/gradient/Radial:radius",
            "/document/nodes/*/kind/Vector/gradient/Radial:stops",
            // A conic gradient cannot be missing its centre or its stops,
            // as a radial one cannot; its angle is additive and is not
            // here.
            "/document/nodes/*/kind/Vector/gradient/Conic/stops/*/color/Srgb:a",
            "/document/nodes/*/kind/Vector/gradient/Conic/stops/*/color/Srgb:b",
            "/document/nodes/*/kind/Vector/gradient/Conic/stops/*/color/Srgb:g",
            "/document/nodes/*/kind/Vector/gradient/Conic/stops/*/color/Srgb:r",
            "/document/nodes/*/kind/Vector/gradient/Conic/stops/*:color",
            "/document/nodes/*/kind/Vector/gradient/Conic/stops/*:offset",
            "/document/nodes/*/kind/Vector/gradient/Conic:center",
            "/document/nodes/*/kind/Vector/gradient/Conic:stops",
            // An ellipse drawn as a layer, not only as a mask.
            "/document/nodes/*/kind/Vector/shape/Ellipse:rx",
            "/document/nodes/*/kind/Vector/shape/Ellipse:ry",
            "/document/nodes/*/kind/Vector/shape/Path:closed",
            "/document/nodes/*/kind/Vector/shape/Path:points",
            // A polygon cannot be missing its size or its count, as a
            // rectangle cannot its width; its depth and its corner radius
            // are additive and are not here.
            "/document/nodes/*/kind/Vector/shape/Polygon:points",
            "/document/nodes/*/kind/Vector/shape/Polygon:rx",
            "/document/nodes/*/kind/Vector/shape/Polygon:ry",
            "/document/nodes/*/kind/Raster/develop:original",
            "/document/nodes/*/kind/Raster/develop:settings",
            "/document/nodes/*/kind/Raster:height",
            "/document/nodes/*/kind/Raster:resource_id",
            // A twirl cannot be missing how far it turns, and a mask that
            // is an ellipse cannot be missing its size, as one that is a
            // rectangle cannot.
            "/document/nodes/*/kind/Filter/Twirl:degrees",
            "/document/nodes/*/mask/kind/Vector/shape/Ellipse:rx",
            "/document/nodes/*/mask/kind/Vector/shape/Ellipse:ry",
            // A colour lookup cannot be missing its table or its grid.
            "/document/nodes/*/kind/Adjustment/ColorLookup:size",
            "/document/nodes/*/kind/Adjustment/ColorLookup:table",
            "/document/nodes/*/kind/Raster:width",
            // A guide text is set along: the two fields a path cannot be
            // missing, the same two its own path wants.
            "/document/nodes/*/kind/Text/along/Path:closed",
            "/document/nodes/*/kind/Text/along/Path:points",
            "/document/nodes/*/kind/Text/fill/Srgb:a",
            "/document/nodes/*/kind/Text/fill/Srgb:b",
            "/document/nodes/*/kind/Text/fill/Srgb:g",
            "/document/nodes/*/kind/Text/fill/Srgb:r",
            "/document/nodes/*/kind/Text/runs/*/fill/Srgb:a",
            "/document/nodes/*/kind/Text/runs/*/fill/Srgb:b",
            "/document/nodes/*/kind/Text/runs/*/fill/Srgb:g",
            "/document/nodes/*/kind/Text/runs/*/fill/Srgb:r",
            "/document/nodes/*/kind/Text/runs/*:end",
            "/document/nodes/*/kind/Text/runs/*:start",
            "/document/nodes/*/kind/Text:fill",
            "/document/nodes/*/kind/Text:size",
            "/document/nodes/*/kind/Text:text",
            "/document/nodes/*/kind/Vector/fill/Named/means/Srgb:a",
            "/document/nodes/*/kind/Vector/fill/Named/means/Srgb:b",
            "/document/nodes/*/kind/Vector/fill/Named/means/Srgb:g",
            "/document/nodes/*/kind/Vector/fill/Named/means/Srgb:r",
            "/document/nodes/*/kind/Vector/fill/Named:means",
            "/document/nodes/*/kind/Vector/fill/Named:name",
            "/document/nodes/*/kind/Vector/fill/Srgb:a",
            "/document/nodes/*/kind/Vector/fill/Srgb:b",
            "/document/nodes/*/kind/Vector/fill/Srgb:g",
            "/document/nodes/*/kind/Vector/fill/Srgb:r",
            "/document/nodes/*/kind/Vector/gradient/Linear/stops/*/color/Srgb:a",
            "/document/nodes/*/kind/Vector/gradient/Linear/stops/*/color/Srgb:b",
            "/document/nodes/*/kind/Vector/gradient/Linear/stops/*/color/Srgb:g",
            "/document/nodes/*/kind/Vector/gradient/Linear/stops/*/color/Srgb:r",
            "/document/nodes/*/kind/Vector/gradient/Linear/stops/*:color",
            "/document/nodes/*/kind/Vector/gradient/Linear/stops/*:offset",
            "/document/nodes/*/kind/Vector/gradient/Linear:from",
            "/document/nodes/*/kind/Vector/gradient/Linear:stops",
            "/document/nodes/*/kind/Vector/gradient/Linear:to",
            "/document/nodes/*/kind/Vector/shape/Rect:height",
            "/document/nodes/*/kind/Vector/shape/Rect:width",
            "/document/nodes/*/kind/Vector/stroke/color/Srgb:a",
            "/document/nodes/*/kind/Vector/stroke/color/Srgb:b",
            "/document/nodes/*/kind/Vector/stroke/color/Srgb:g",
            "/document/nodes/*/kind/Vector/stroke/color/Srgb:r",
            "/document/nodes/*/kind/Vector/stroke:color",
            "/document/nodes/*/kind/Vector/stroke:width",
            "/document/nodes/*/kind/Vector:shape",
            // A mask brushed on by hand holds strokes, and a stroke's
            // points, radii and colour are the stroke: the same three
            // that are required of a paint layer's own.
            "/document/nodes/*/mask/kind/Painted/strokes/*/color/Srgb:a",
            "/document/nodes/*/mask/kind/Painted/strokes/*/color/Srgb:b",
            "/document/nodes/*/mask/kind/Painted/strokes/*/color/Srgb:g",
            "/document/nodes/*/mask/kind/Painted/strokes/*/color/Srgb:r",
            "/document/nodes/*/mask/kind/Painted/strokes/*:color",
            "/document/nodes/*/mask/kind/Painted/strokes/*:points",
            "/document/nodes/*/mask/kind/Painted/strokes/*:radii",
            "/document/nodes/*/mask/kind/Raster/transform:a",
            "/document/nodes/*/mask/kind/Raster/transform:b",
            "/document/nodes/*/mask/kind/Raster/transform:c",
            "/document/nodes/*/mask/kind/Raster/transform:d",
            "/document/nodes/*/mask/kind/Raster/transform:e",
            "/document/nodes/*/mask/kind/Raster/transform:f",
            "/document/nodes/*/mask/kind/Raster:height",
            "/document/nodes/*/mask/kind/Raster:resource_id",
            "/document/nodes/*/mask/kind/Raster:transform",
            "/document/nodes/*/mask/kind/Raster:width",
            "/document/nodes/*/mask/kind/Vector/shape/Rect:height",
            "/document/nodes/*/mask/kind/Vector/shape/Rect:width",
            "/document/nodes/*/mask/kind/Vector/transform:a",
            "/document/nodes/*/mask/kind/Vector/transform:b",
            "/document/nodes/*/mask/kind/Vector/transform:c",
            "/document/nodes/*/mask/kind/Vector/transform:d",
            "/document/nodes/*/mask/kind/Vector/transform:e",
            "/document/nodes/*/mask/kind/Vector/transform:f",
            "/document/nodes/*/mask/kind/Vector:shape",
            "/document/nodes/*/mask/kind/Vector:transform",
            "/document/nodes/*/mask:invert",
            "/document/nodes/*/mask:kind",
            "/document/nodes/*/pinned:x",
            "/document/nodes/*/pinned:y",
            "/document/nodes/*/transform:a",
            "/document/nodes/*/transform:b",
            "/document/nodes/*/transform:c",
            "/document/nodes/*/transform:d",
            "/document/nodes/*/transform:e",
            "/document/nodes/*/transform:f",
            "/document/nodes/*:blend",
            "/document/nodes/*:kind",
            "/document/nodes/*:name",
            "/document/nodes/*:opacity",
            "/document/nodes/*:transform",
            "/document/nodes/*:visible",
            "/document/originals/*:name",
            "/document/regions/*/mask/kind/Vector/shape/Rect:height",
            "/document/regions/*/mask/kind/Vector/shape/Rect:width",
            "/document/regions/*/mask/kind/Vector/transform:a",
            "/document/regions/*/mask/kind/Vector/transform:b",
            "/document/regions/*/mask/kind/Vector/transform:c",
            "/document/regions/*/mask/kind/Vector/transform:d",
            "/document/regions/*/mask/kind/Vector/transform:e",
            "/document/regions/*/mask/kind/Vector/transform:f",
            "/document/regions/*/mask/kind/Vector:shape",
            "/document/regions/*/mask/kind/Vector:transform",
            "/document/regions/*/mask:invert",
            "/document/regions/*/mask:kind",
            "/document/regions/*:mask",
            "/document/regions/*:name",
            "/document/resources/*:height",
            "/document/resources/*:width",
            "/document/selection/kind/Vector/shape/Ellipse:rx",
            "/document/selection/kind/Vector/shape/Ellipse:ry",
            "/document/selection/kind/Vector/transform:a",
            "/document/selection/kind/Vector/transform:b",
            "/document/selection/kind/Vector/transform:c",
            "/document/selection/kind/Vector/transform:d",
            "/document/selection/kind/Vector/transform:e",
            "/document/selection/kind/Vector/transform:f",
            "/document/selection/kind/Vector:shape",
            "/document/selection/kind/Vector:transform",
            "/document/selection:invert",
            "/document/selection:kind",
            "/document/styles/*/look/fill/Srgb:a",
            "/document/styles/*/look/fill/Srgb:b",
            "/document/styles/*/look/fill/Srgb:g",
            "/document/styles/*/look/fill/Srgb:r",
            "/document/styles/*/look:blend",
            "/document/styles/*/look:opacity",
            "/document/styles/*:look",
            "/document/styles/*:name",
            "/document/swatches/*/color/Srgb:a",
            "/document/swatches/*/color/Srgb:b",
            "/document/swatches/*/color/Srgb:g",
            "/document/swatches/*/color/Srgb:r",
            "/document/swatches/*:color",
            "/document/swatches/*:name",
            "/document:children",
            "/document:meta",
            "/document:next_id",
            "/document:nodes",
            "/document:root",
            ":document",
            ":format_version",
            // Every filter and adjustment the fixture holds now, each as
            // required as a blur's sigma: a filter with no strength is not
            // a filter. And the fields of a struct with only one — an
            // exposure's stops, a stroke list — which this audit passed
            // over with the enum tags until it told the two apart.
            "/document/nodes/*/effects/*/Blur:sigma",
            "/document/nodes/*/kind/Adjustment/BlackAndWhite:blue",
            "/document/nodes/*/kind/Adjustment/BlackAndWhite:green",
            "/document/nodes/*/kind/Adjustment/BlackAndWhite:red",
            "/document/nodes/*/kind/Adjustment/BrightnessContrast:brightness",
            "/document/nodes/*/kind/Adjustment/BrightnessContrast:contrast",
            "/document/nodes/*/kind/Adjustment/ChannelMixer:blue",
            "/document/nodes/*/kind/Adjustment/ChannelMixer:green",
            "/document/nodes/*/kind/Adjustment/ChannelMixer:red",
            "/document/nodes/*/kind/Adjustment/Exposure:stops",
            "/document/nodes/*/kind/Adjustment/GradientMap:stops",
            "/document/nodes/*/kind/Adjustment/HueSaturation:hue_degrees",
            "/document/nodes/*/kind/Adjustment/HueSaturation:lightness",
            "/document/nodes/*/kind/Adjustment/HueSaturation:saturation",
            "/document/nodes/*/kind/Adjustment/Invert:amount",
            "/document/nodes/*/kind/Adjustment/PhotoFilter/color/Srgb:a",
            "/document/nodes/*/kind/Adjustment/PhotoFilter/color/Srgb:b",
            "/document/nodes/*/kind/Adjustment/PhotoFilter/color/Srgb:g",
            "/document/nodes/*/kind/Adjustment/PhotoFilter/color/Srgb:r",
            "/document/nodes/*/kind/Adjustment/PhotoFilter:color",
            "/document/nodes/*/kind/Adjustment/PhotoFilter:density",
            "/document/nodes/*/kind/Adjustment/Posterize:levels",
            "/document/nodes/*/kind/Adjustment/ShadowsHighlights:highlights",
            "/document/nodes/*/kind/Adjustment/ShadowsHighlights:shadows",
            "/document/nodes/*/kind/Adjustment/Threshold:level",
            "/document/nodes/*/kind/Adjustment/Vibrance:amount",
            "/document/nodes/*/kind/Adjustment/WhiteBalance:temperature",
            "/document/nodes/*/kind/Adjustment/WhiteBalance:tint",
            "/document/nodes/*/kind/Clone:strokes",
            "/document/nodes/*/kind/Filter/Emboss:amount",
            "/document/nodes/*/kind/Filter/Emboss:degrees",
            "/document/nodes/*/kind/Filter/Emboss:height",
            "/document/nodes/*/kind/Filter/FindEdges:amount",
            "/document/nodes/*/kind/Filter/GaussianBlur:sigma",
            "/document/nodes/*/kind/Filter/Halftone:degrees",
            "/document/nodes/*/kind/Filter/Halftone:size",
            "/document/nodes/*/kind/Filter/HighPass:sigma",
            "/document/nodes/*/kind/Filter/LensCorrection:amount",
            "/document/nodes/*/kind/Filter/Median:radius",
            "/document/nodes/*/kind/Filter/MotionBlur:degrees",
            "/document/nodes/*/kind/Filter/MotionBlur:distance",
            "/document/nodes/*/kind/Filter/OilPaint:radius",
            "/document/nodes/*/kind/Filter/Pinch:amount",
            "/document/nodes/*/kind/Filter/Pixelate:size",
            "/document/nodes/*/kind/Filter/RadialBlur:amount",
            "/document/nodes/*/kind/Filter/Ripple:amplitude",
            "/document/nodes/*/kind/Filter/Ripple:wavelength",
            "/document/nodes/*/kind/Filter/Sharpen:amount",
            "/document/nodes/*/kind/Filter/Sharpen:sigma",
            "/document/nodes/*/kind/Filter/SurfaceBlur:radius",
            "/document/nodes/*/kind/Filter/SurfaceBlur:threshold",
            "/document/nodes/*/kind/Filter/Vignette:amount",
            "/document/nodes/*/kind/Filter/Vignette:radius",
            "/document/nodes/*/kind/Filter/Vignette:softness",
            "/document/nodes/*/kind/Paint:strokes",
            "/document/nodes/*/mask/kind/Painted:strokes",
        ];

        let f = chitrakar_doc::fixture::everything();
        let good = save_chitra(&f.doc).unwrap();
        assert!(load_chitra(&good).is_ok(), "the file itself opens");
        let mut zip = ZipArchive::new(Cursor::new(good.clone())).unwrap();
        let mut manifest = String::new();
        zip.by_name(MANIFEST_PATH)
            .unwrap()
            .read_to_string(&mut manifest)
            .unwrap();
        let base: serde_json::Value = serde_json::from_str(&manifest).unwrap();
        // Everything but the manifest carried over untouched, resources
        // included: a file missing a field is still a file with its
        // pictures in it.
        let rest: Vec<(String, Vec<u8>)> = zip
            .file_names()
            .filter(|n| *n != MANIFEST_PATH)
            .map(String::from)
            .collect::<Vec<_>>()
            .into_iter()
            .map(|n| {
                let mut b = Vec::new();
                zip.by_name(&n).unwrap().read_to_end(&mut b).unwrap();
                (n, b)
            })
            .collect();
        let repack = |value: &serde_json::Value| -> Vec<u8> {
            let mut out = Vec::new();
            {
                let mut w = ZipWriter::new(Cursor::new(&mut out));
                w.start_file(MANIFEST_PATH, SimpleFileOptions::default())
                    .unwrap();
                w.write_all(value.to_string().as_bytes()).unwrap();
                for (name, body) in &rest {
                    w.start_file(name, SimpleFileOptions::default()).unwrap();
                    w.write_all(body).unwrap();
                }
                w.finish().unwrap();
            }
            out
        };

        let mut all = Vec::new();
        keys(&base, String::new(), true, &mut all);
        assert!(
            all.len() > 200,
            "the manifest of everything has fields to take out: {}",
            all.len()
        );
        /// A path with its numbers taken out, so an entry stands for
        /// "an effect of a node" rather than for node seven's second
        /// effect: node ids and array indices are both numbers and both
        /// are data. Naming the place as well as the field is what makes
        /// the failure say where to go — two structs can each have a
        /// `blur`, and only one of them need be at fault.
        fn shapely(path: &str) -> String {
            let mut out: Vec<&str> = Vec::new();
            let mut after_data = false;
            for seg in path.split('/') {
                // A segment is data when it is an array index, or when it
                // is the key of one of the objects keyed by data — a node
                // id, a content address. A content address is not a number
                // and would otherwise be baked into the list, which would
                // then have to be rewritten every time a fixture's pixels
                // changed.
                let data =
                    after_data || (!seg.is_empty() && seg.chars().all(|c| c.is_ascii_digit()));
                after_data = KEYED_BY_DATA.contains(&seg);
                out.push(if data { "*" } else { seg });
            }
            out.join("/")
        }
        let mut cannot: std::collections::BTreeSet<String> = Default::default();
        for (path, key) in &all {
            let mut value = base.clone();
            let Some(serde_json::Value::Object(m)) = at_path(&mut value, path) else {
                continue;
            };
            m.remove(key);
            if load_chitra(&repack(&value)).is_err() {
                cannot.insert(format!("{}:{key}", shapely(path)));
            }
        }
        let added: Vec<&String> = cannot
            .iter()
            .filter(|k| !ALWAYS.contains(&k.as_str()))
            .collect();
        assert!(
            added.is_empty(),
            "a file written before these existed will not open — they want #[serde(default)]: {added:?}"
        );
        // And the other way round, so the list cannot quietly keep names
        // that stopped being needed.
        let gone: Vec<&&str> = ALWAYS.iter().filter(|k| !cannot.contains(**k)).collect();
        assert!(
            gone.is_empty(),
            "these are no longer needed and can leave the list: {gone:?}"
        );

        // The whole claim in one file: every additive field taken out at
        // once, which is as near as this can come to a manifest written
        // before any of them existed. It opens, and it draws.
        let mut old = base.clone();
        for (path, key) in &all {
            if ALWAYS.contains(&format!("{}:{key}", shapely(path)).as_str()) {
                continue;
            }
            if let Some(serde_json::Value::Object(m)) = at_path(&mut old, path) {
                m.remove(key);
            }
        }
        let doc = load_chitra(&repack(&old)).expect("a manifest of only the oldest fields opens");
        assert!(
            doc.nodes().count() > 5,
            "with its layers still in it: {}",
            doc.nodes().count()
        );
        assert!(
            chitrakar_render::render(&doc).is_ok(),
            "and the page it describes draws"
        );
    }

    /// Every command there is, and then the file.
    ///
    /// A `.chitra` is the only thing between a session and the next one,
    /// so a field that does not survive it is work quietly lost — and it
    /// is lost silently, since nothing complains about a number that
    /// came back as its default. Written per feature, the check is one
    /// somebody has to remember to write; written over the shared
    /// fixture's every command, it is one a new `Command` runs into by
    /// itself. It found the softness of a picked region, which went out
    /// and came back as a hard edge before the field was added to the
    /// manifest's own test.
    ///
    /// A document, saved and loaded, is the same document: that is the
    /// whole claim, and it holds for the state each command leaves
    /// behind, not only for the one a test happened to build.
    #[test]
    fn every_command_survives_the_file() {
        let f = chitrakar_doc::fixture::everything();
        let mut checked = 0usize;
        for command in chitrakar_doc::fixture::every_command(&f) {
            let what = format!("{command:?}");
            let what = what
                .split_once(" {")
                .map_or(what.clone(), |(k, _)| k.into());
            let mut doc = f.doc.clone();
            if doc.apply(command).is_err() {
                continue;
            }
            let bytes = save_chitra(&doc).unwrap_or_else(|e| panic!("saving after {what}: {e}"));
            let back = load_chitra(&bytes).unwrap_or_else(|e| panic!("loading after {what}: {e}"));
            let (want, got) = (spelled_out(&doc), spelled_out(&back));
            assert!(
                want == got,
                "after {what} the file gave back a different document: {}",
                first_difference(&want, &got)
            );
            // And the page it describes, which the account above cannot
            // see: a resource is spelled out as *how many* bytes it has,
            // not as which, so pixels that came back changed — a picture
            // written in a colour type that loses something, an alpha
            // premultiplied on the way out and not on the way back —
            // would pass every line of it. The page is where that shows.
            let (there, here) = (
                chitrakar_render::render(&doc).unwrap(),
                chitrakar_render::render(&back).unwrap(),
            );
            assert_eq!(
                (there.width, there.height),
                (here.width, here.height),
                "after {what} the page came back a different size"
            );
            let mut worst = (0.0f32, 0usize);
            for (i, (p, q)) in there.pixels.iter().zip(&here.pixels).enumerate() {
                let d = (p.r - q.r)
                    .abs()
                    .max((p.g - q.g).abs())
                    .max((p.b - q.b).abs())
                    .max((p.a - q.a).abs());
                if d > worst.0 {
                    worst = (d, i);
                }
            }
            assert!(
                worst.0 < 1e-6,
                "after {what} the page came back different, by {} at pixel {}",
                worst.0,
                worst.1
            );
            checked += 1;
        }
        assert!(
            checked > 25,
            "only {checked} commands made it as far as the file"
        );
    }

    #[test]
    fn chitra_roundtrip_preserves_document() {
        let mut doc = Document::new(320, 240, ColorMode::Cmyk);
        let root = doc.root();
        doc.apply(Command::AddNode {
            parent: root,
            index: 0,
            node: Box::new(Node::vector(
                "shape",
                VectorShape::Ellipse { rx: 20.0, ry: 10.0 },
            )),
        })
        .unwrap();

        let bytes = save_chitra(&doc).unwrap();
        assert_eq!(&bytes[0..2], b"PK", "must be a zip container");

        let restored = load_chitra(&bytes).unwrap();
        assert_eq!(restored.node_count(), 2);
        assert_eq!(restored.meta.color_mode, ColorMode::Cmyk);
        assert_eq!(restored.meta.width, 320);
    }

    /// Everything the document model can hold, saved and opened again,
    /// and the two rendered side by side.
    ///
    /// Each kind of layer, mask, adjustment and effect has its own test
    /// somewhere; what this one is for is the gap between them — a kind
    /// added to the model and not to the file, which no per-kind test
    /// would notice because each of those builds its document in memory.
    /// A file that is damaged, truncated, or simply not one of ours must
    /// be refused rather than bring the editor down with it: a save cut
    /// short by a full disk is exactly the file someone will try to open.
    /// A file whose picture is the wrong size opens without the picture.
    ///
    /// A `.chitra` says a resource's size in its manifest and carries its
    /// pixels in a PNG beside it, and nothing in the format makes the two
    /// agree — another writer, a hand-edited zip, a merge gone wrong. The
    /// two are held against each other once, in
    /// `Document::restore_resource_bytes`, and bytes that do not fit the
    /// size the manifest declared are dropped: the manifest is the source
    /// of truth, and a layer with no pixels behind it draws nothing.
    ///
    /// That one line is load-bearing and had nothing asking about it end
    /// to end. Let the bytes through regardless and the resource becomes
    /// a four-by-two picture holding a hundred and sixty bytes — and the
    /// SVG export **panics inside the image encoder**, which is a crash
    /// while writing somebody's file. Refusing the whole document over
    /// one bad picture would be worse than losing the picture, so losing
    /// it is the decision; this is the test that says so.
    ///
    /// The damaged-file sweep below cannot reach this: every entry there
    /// is re-zipped with its own CRC intact, so damage to a PNG's *bytes*
    /// is refused one layer down. A picture that is a valid PNG of the
    /// wrong size passes every check the container has.
    #[test]
    fn a_picture_of_the_wrong_size_is_left_out_rather_than_believed() {
        let mut doc = Document::new(32, 32, ColorMode::Rgb);
        let root = doc.root();
        let id = doc.add_resource(
            4,
            2,
            (0..8u32)
                .flat_map(|i| [255u8, (i * 30) as u8, 0, 255])
                .collect(),
        );
        doc.apply(Command::AddNode {
            parent: root,
            index: 0,
            node: Box::new(Node::raster(
                "pic",
                chitrakar_doc::RasterRef {
                    resource_id: id.clone(),
                    width: 4,
                    height: 2,
                    corners: None,
                    develop: None,
                },
            )),
        })
        .unwrap();
        let good = save_chitra(&doc).unwrap();

        // Every entry carried over, its CRC written afresh, with the one
        // picture swapped for a valid PNG of another size.
        let swap = |png: Option<Vec<u8>>| -> Vec<u8> {
            let mut zip = ZipArchive::new(Cursor::new(good.clone())).unwrap();
            let names: Vec<String> = zip.file_names().map(String::from).collect();
            let mut out = Vec::new();
            {
                let mut w = ZipWriter::new(Cursor::new(&mut out));
                for name in names {
                    let mut body = Vec::new();
                    zip.by_name(&name).unwrap().read_to_end(&mut body).unwrap();
                    if name.starts_with("resources/") {
                        match &png {
                            // Left out of the file altogether.
                            None => continue,
                            Some(other) => body = other.clone(),
                        }
                    }
                    w.start_file(&name, SimpleFileOptions::default()).unwrap();
                    w.write_all(&body).unwrap();
                }
                w.finish().unwrap();
            }
            out
        };

        // Non-vacuity first: as saved, the picture is there and draws.
        let whole = load_chitra(&good).expect("the file as written opens");
        let there = whole.resource(&id).expect("the picture is in the file");
        assert_eq!(
            (there.width, there.height, there.rgba8.len()),
            (4, 2, 32),
            "the picture arrives whole when nothing is wrong with it"
        );
        let ink = |doc: &Document| {
            chitrakar_render::render(doc)
                .unwrap()
                .pixels
                .iter()
                .filter(|p| p.a > 0.01)
                .count()
        };
        assert!(ink(&whole) > 4, "and it puts ink on the page");
        assert!(
            crate::export_svg(&whole).unwrap().contains("<image"),
            "and travels into an SVG as a picture"
        );

        // Now the same file with a picture of another size in it, and
        // with no picture at all: both open, both without it.
        let other = crate::encode_png(8, 5, &[128u8; 8 * 5 * 4]).unwrap();
        for (what, bytes) in [
            ("a picture of the wrong size", swap(Some(other))),
            ("no picture at all", swap(None)),
        ] {
            let back = load_chitra(&bytes)
                .unwrap_or_else(|e| panic!("{what}: the document still opens, {e}"));
            let res = back.resource(&id).expect("the manifest still declares it");
            assert_eq!(
                (res.width, res.height, res.rgba8.len()),
                (4, 2, 0),
                "{what}: the size is the manifest's and the bytes are \
                 nobody's — anything else is the file's account of a \
                 picture being taken on trust"
            );
            assert_eq!(
                ink(&back),
                0,
                "{what}: a layer with no pixels behind it draws nothing"
            );
            let svg = crate::export_svg(&back).unwrap();
            assert!(
                !svg.contains("<image"),
                "{what}: and goes into an SVG as nothing rather than as an \
                 empty picture"
            );
        }
    }

    /// A file can say an extreme number anywhere, not only in a size.
    ///
    /// The sizes of the page and of every picture are checked on the way in
    /// (`a_file_that_says_anything_is_refused_rather_than_believed`); what
    /// a layer says about itself was believed, and drawn. So these were
    /// tried across the fixture's pages, numbers set to extremes a hundred
    /// at a time, each opened, drawn, and written as SVG and as PDF — and
    /// sixteen in four hundred and eighty took the program down: a text
    /// block a billion pixels tall or set a billion apart asked for a
    /// raster no machine has; a clone layer in a group scaled past any
    /// screen, or lifting from a billion pixels away, asked for a page
    /// under it that size; a dashed stroke a negative width wide walked
    /// a ring so long a step along it did not move. Each is what is
    /// below, on every layer that has the field, and each has to come
    /// out drawn or refused.
    #[test]
    fn a_layer_that_says_an_extreme_number_is_drawn_or_refused() {
        let fields: &[(&[&str], &[f64])] = &[
            (&["kind", "Text", "size"], &[1e30]),
            (&["kind", "Text", "letter_spacing"], &[4294967296.0]),
            (&["kind", "Text", "width"], &[1e30]),
            (&["kind", "Text", "line_height"], &[1e30]),
            (&["kind", "Vector", "stroke", "width"], &[-1e30]),
            (&["kind", "Clone", "strokes", "0", "source", "0"], &[-1e30]),
            (&["transform", "a"], &[1e-30]),
            (&["transform", "d"], &[-1e30]),
        ];
        let mut tried = 0usize;
        for seed in 0..8u64 {
            let good = save_chitra(&chitrakar_doc::fixture::page(seed)).unwrap();
            let mut zip = ZipArchive::new(Cursor::new(good.clone())).unwrap();
            let mut manifest = String::new();
            zip.by_name(MANIFEST_PATH)
                .unwrap()
                .read_to_string(&mut manifest)
                .unwrap();
            let value: serde_json::Value = serde_json::from_str(&manifest).unwrap();
            let others: Vec<(String, Vec<u8>)> = zip
                .file_names()
                .filter(|n| *n != MANIFEST_PATH)
                .map(String::from)
                .collect::<Vec<_>>()
                .into_iter()
                .map(|n| {
                    let mut body = Vec::new();
                    zip.by_name(&n).unwrap().read_to_end(&mut body).unwrap();
                    (n, body)
                })
                .collect();
            let ids: Vec<String> = value["document"]["nodes"]
                .as_object()
                .unwrap()
                .keys()
                .cloned()
                .collect();
            for id in &ids {
                for (path, extremes) in fields {
                    for x in *extremes {
                        let mut v = value.clone();
                        let mut at = Some(&mut v["document"]["nodes"][id]);
                        for step in *path {
                            at = at.and_then(|here| match here {
                                serde_json::Value::Array(a) => {
                                    step.parse::<usize>().ok().and_then(|i| a.get_mut(i))
                                }
                                serde_json::Value::Object(o) => o.get_mut(*step),
                                _ => None,
                            });
                        }
                        match at {
                            Some(n) if n.is_number() => *n = serde_json::json!(x),
                            _ => continue,
                        }
                        let mut out = Vec::new();
                        {
                            let mut w = ZipWriter::new(Cursor::new(&mut out));
                            w.start_file(MANIFEST_PATH, SimpleFileOptions::default())
                                .unwrap();
                            w.write_all(v.to_string().as_bytes()).unwrap();
                            for (n, body) in &others {
                                w.start_file(n, SimpleFileOptions::default()).unwrap();
                                w.write_all(body).unwrap();
                            }
                            w.finish().unwrap();
                        }
                        tried += 1;
                        // Drawn or refused; what is under test is that
                        // the program is still here afterwards.
                        if let Ok(doc) = load_chitra(&out) {
                            let _ = chitrakar_render::render(&doc);
                            let _ = crate::export_svg(&doc);
                            let _ = crate::pdf::export_pdf_document(&doc);
                        }
                    }
                }
            }
        }
        assert!(
            tried > 30,
            "enough of the fields were found to try ({tried})"
        );
    }

    #[test]
    fn a_damaged_file_is_refused_not_survived() {
        assert!(load_chitra(b"").is_err(), "nothing at all");
        assert!(load_chitra(b"not a zip, just words").is_err(), "not a zip");
        let mut doc = Document::new(64, 48, ColorMode::Rgb);
        let root = doc.root();
        doc.apply(Command::AddNode {
            parent: root,
            index: 0,
            node: Box::new(Node::vector(
                "r",
                VectorShape::Rect {
                    width: 10.0,
                    height: 10.0,
                    radius: 0.0,
                },
            )),
        })
        .unwrap();
        let good = save_chitra(&doc).unwrap();
        // Cut short at every tenth of its length.
        for cut in 1..10 {
            let at = good.len() * cut / 10;
            let _ = load_chitra(&good[..at]);
        }
        // A byte flipped anywhere in the first kilobyte.
        for i in (0..good.len().min(1024)).step_by(7) {
            let mut bent = good.clone();
            bent[i] ^= 0xff;
            let _ = load_chitra(&bent);
        }
        // And the whole of it still opens.
        assert_eq!(load_chitra(&good).unwrap().meta.width, 64);

        // The same treatment on a file worth damaging, which is the half
        // of this that earns its keep. A document of one shape is a few
        // hundred bytes of manifest, so flipping bytes in the first
        // kilobyte mostly lands in the zip's own headers and never
        // reaches the page. The fixture's file is four kilobytes of
        // masks, strokes, gradients, text, copies, regions, a palette
        // and a ramp of colours, damaged right across rather than at its
        // head: 421 damaged files against about 155, over a document
        // that actually exercises the parser.
        //
        // The comparison below — refused, or identical, never quietly
        // something else — is worth being honest about. It cannot be
        // made to fail. The zip's own CRC refuses damaged entry data one
        // layer down, so the only flips that open are ones landing
        // somewhere inert, and those cannot change the page: 24 of the
        // 421 open and all 24 are the file that was saved. Every
        // sabotage tried to make it fire was caught by the older
        // assertions above it instead.
        //
        // It stays anyway, and narrowly: the guarantee lives in the zip
        // layer, and recovery logic added *above* that layer — a "repair
        // a corrupt file" feature, a lenient reader, a blank page handed
        // back rather than an error — would move the property out from
        // under the CRC without touching it. That is the regression this
        // watches for. It is insurance, not a live guard, and the
        // difference is worth writing down rather than discovering
        // later.
        let f = chitrakar_doc::fixture::everything().doc;
        let whole = save_chitra(&f).unwrap();
        let truth = serde_json::to_string(&f).unwrap();
        let (mut refused, mut opened) = (0usize, 0usize);
        let mut check = |bytes: &[u8], what: String| match load_chitra(bytes) {
            Err(_) => refused += 1,
            Ok(back) => {
                opened += 1;
                assert_eq!(
                    serde_json::to_string(&back).unwrap(),
                    truth,
                    "{what} opened as a different page. A file either \
                     refuses or is the one that was saved; there is no \
                     third answer a reader can be given without being \
                     told."
                );
            }
        };
        for cut in 1..20 {
            let at = whole.len() * cut / 20;
            check(&whole[..at], format!("cut short at {at} bytes"));
        }
        let step = (whole.len() / 400).max(1);
        for i in (0..whole.len()).step_by(step) {
            let mut bent = whole.clone();
            bent[i] ^= 0xff;
            check(&bent, format!("byte {i} flipped"));
        }
        // Two ways to pass while asking nothing: refusing everything, so
        // that the comparison never runs, and accepting everything, so
        // that damage is not being made.
        assert!(
            refused > 100,
            "only {refused} of the damaged files were refused, which is \
             too few to be damaging anything"
        );
        assert!(
            opened > 5,
            "only {opened} damaged files opened, so the comparison that \
             matters barely ran"
        );
    }

    /// A page that opens is one the engine could draw. A file claiming an
    /// enormous one is refused here, where it can be said, rather than
    /// asking for memory nobody has on the first render.
    #[test]
    fn a_page_too_big_to_draw_is_refused_on_the_way_in() {
        for (w, h) in [(100_000u32, 100_000u32), (40_000, 10), (20_000, 20_000)] {
            let doc = Document::new(w, h, ColorMode::Rgb);
            let saved = save_chitra(&doc).unwrap();
            assert!(
                matches!(load_chitra(&saved), Err(ContainerError::BadCanvas { .. })),
                "{w}x{h} should have been refused"
            );
        }
        // And a page anyone would actually work on still opens.
        for (w, h) in [(1u32, 1u32), (2480, 3508), (9000, 9000)] {
            let saved = save_chitra(&Document::new(w, h, ColorMode::Rgb)).unwrap();
            assert_eq!(load_chitra(&saved).unwrap().meta.height, h, "{w}x{h}");
        }
    }

    /// The palette is document state like the guides are: it saves with
    /// the file and comes back, and setting it is its own inverse.
    #[test]
    fn the_palette_saves_with_the_document() {
        let mut doc = Document::new(40, 40, ColorMode::Rgb);
        let swatches = vec![
            chitrakar_doc::Swatch {
                name: "ink".into(),
                color: chitrakar_color::AuthoredColor::Srgb {
                    r: 0.1,
                    g: 0.1,
                    b: 0.12,
                    a: 1.0,
                },
            },
            chitrakar_doc::Swatch {
                name: "paper".into(),
                color: chitrakar_color::AuthoredColor::Srgb {
                    r: 0.98,
                    g: 0.97,
                    b: 0.92,
                    a: 1.0,
                },
            },
        ];
        doc.apply(Command::SetSwatches {
            swatches: swatches.clone(),
        })
        .unwrap();
        let back = load_chitra(&save_chitra(&doc).unwrap()).unwrap();
        assert_eq!(back.swatches(), swatches.as_slice());
        // A document written before there was a palette still reads.
        let bare = Document::new(8, 8, ColorMode::Rgb);
        assert!(load_chitra(&save_chitra(&bare).unwrap())
            .unwrap()
            .swatches()
            .is_empty());
    }

    /// A page turned round and back saves to the bytes it started with.
    ///
    /// The whole point of writing a document in an order is that the same
    /// work is the same file: nothing can compare two saves otherwise,
    /// and a version control system reports a change where there is none.
    /// Turning the page had been quietly making one. Multiplying a
    /// transform by a quarter turn gives negative zeros where there were
    /// zeros, so a page turned right and then left came back to
    /// transforms *equal* to the ones it started with and written
    /// differently — every layer of it, in a file nothing had really
    /// changed. `Transform::compose` adds zero to each component now,
    /// which is a no-op on every value a transform can hold except that
    /// one.
    ///
    /// A mirror does the same thing for the same reason, so it is asked
    /// here too, and so is a straighten of nothing.
    #[test]
    fn a_page_turned_round_and_back_saves_to_the_same_bytes() {
        let f = chitrakar_doc::fixture::everything();
        let first = save_chitra(&f.doc).unwrap();
        for (what, there_and_back) in [
            (
                "turned a quarter right and a quarter left",
                vec![
                    Command::TurnCanvas { quarters: 1 },
                    Command::TurnCanvas { quarters: 3 },
                ],
            ),
            (
                "turned all the way round",
                vec![
                    Command::TurnCanvas { quarters: 2 },
                    Command::TurnCanvas { quarters: 2 },
                ],
            ),
            (
                "mirrored twice",
                vec![
                    Command::MirrorCanvas { across_x: true },
                    Command::MirrorCanvas { across_x: true },
                ],
            ),
            (
                "mirrored twice the other way",
                vec![
                    Command::MirrorCanvas { across_x: false },
                    Command::MirrorCanvas { across_x: false },
                ],
            ),
        ] {
            let mut doc = f.doc.clone();
            for cmd in there_and_back {
                doc.apply(cmd).unwrap();
            }
            assert_eq!(
                save_chitra(&doc).unwrap(),
                first,
                "a page {what} is the same work, so it is the same file"
            );
        }
    }

    /// The same document saves to the same bytes.
    ///
    /// A `.chitra` is a manifest and one file per resource, and both used
    /// to come out in whatever order a hash map handed them over — which
    /// is a fresh order every run, so a document saved twice was two
    /// different files holding the same work. Nothing read one wrongly;
    /// nothing could compare two either, and a version control system
    /// saw a change where there was none.
    ///
    /// A hash map's order is stable *within* one run, so this cannot
    /// catch the symptom by saving twice here. It asks the thing that
    /// makes the symptom impossible instead: that what goes on the page
    /// is in order.
    #[test]
    fn a_saved_document_is_written_in_an_order() {
        let mut doc = Document::new(60, 40, ColorMode::Rgb);
        let root = doc.root();
        // Enough nodes that a hash map would have something to shuffle,
        // and ids well past ten so that "in order" and "in the order the
        // strings sort" are different answers.
        for i in 0..14 {
            doc.apply(Command::AddNode {
                parent: root,
                index: i,
                node: Box::new(Node::group(&format!("layer {i}"))),
            })
            .unwrap();
        }
        for i in 0..4u8 {
            let px: Vec<u8> = (0..16).map(|n| n as u8 ^ i).collect();
            doc.add_resource(2, 2, px);
        }

        let text = serde_json::to_string(&doc).unwrap();
        // The keys of an object, in the order they were written.
        let order = |key: &str| -> Vec<String> {
            let at = text
                .find(&format!("\"{key}\":{{"))
                .expect("the object is there");
            let body = &text[at + key.len() + 4..];
            let mut depth = 0i32;
            let mut keys = Vec::new();
            let mut chars = body.char_indices();
            while let Some((i, c)) = chars.next() {
                match c {
                    '{' => depth += 1,
                    '}' if depth == 0 => break,
                    '}' => depth -= 1,
                    '"' if depth == 0 => {
                        let rest = &body[i + 1..];
                        let end = rest.find('"').expect("a closing quote");
                        keys.push(rest[..end].to_string());
                        for _ in 0..end + 1 {
                            chars.next();
                        }
                    }
                    _ => {}
                }
            }
            keys
        };

        let nodes = order("nodes");
        assert_eq!(nodes.len(), 15, "the root and fourteen layers: {nodes:?}");
        let mut want: Vec<u64> = nodes.iter().map(|k| k.parse().unwrap()).collect();
        let written = want.clone();
        want.sort();
        assert_eq!(written, want, "the nodes are written in order of their ids");
        assert!(
            written.contains(&12)
                && written.iter().position(|&n| n == 2) < written.iter().position(|&n| n == 12),
            "in order of the number rather than of the text: {written:?}"
        );

        let kids = order("children");
        let mut sorted: Vec<u64> = kids.iter().map(|k| k.parse().unwrap()).collect();
        let as_written = sorted.clone();
        sorted.sort();
        assert_eq!(as_written, sorted, "and so are their children");

        // The resources, and with them the files the container writes.
        let names: Vec<&String> = doc.resources().map(|(id, _)| id).collect();
        let mut want = names.clone();
        want.sort();
        assert_eq!(names, want, "the resources are handed out in order");
    }

    /// Two layers on one set of bytes travel as one set of bytes.
    ///
    /// A resource is content-addressed and referred to by name, so a
    /// photograph placed twice is one PNG in the file and two layers
    /// naming it. Until the shared fixture held a second picture on the
    /// first one's bytes, every resource in it was referred to exactly
    /// once — so a saver writing a PNG per *reference*, or a loader
    /// handing the second layer a copy of its own, would have passed
    /// everything here.
    #[test]
    fn two_layers_on_one_set_of_bytes_travel_as_one() {
        let doc = chitrakar_doc::fixture::everything().doc;
        // What the document refers to, reference by reference.
        let mut refs: Vec<String> = Vec::new();
        for (_, node) in doc.nodes() {
            node.each_resource(&mut |id| refs.push(id.to_string()));
        }
        let mut distinct = refs.clone();
        distinct.sort();
        distinct.dedup();
        assert!(
            refs.len() > distinct.len(),
            "the fixture has to name one resource twice for this to ask \
             anything ({} references, {} of them distinct)",
            refs.len(),
            distinct.len()
        );

        let bytes = save_chitra(&doc).unwrap();
        let zip = ZipArchive::new(Cursor::new(bytes.clone())).unwrap();
        let mut written: Vec<String> = zip
            .file_names()
            .filter(|n| n.starts_with("resources/"))
            .map(String::from)
            .collect();
        written.sort();
        // By name and not by count: a saver writing a file per reference
        // under a name of its own can come out with the right number of
        // files and the wrong files, which is how this test first passed
        // the sabotage written to break it.
        let want: Vec<String> = distinct
            .iter()
            .map(|id| format!("resources/{id}.png"))
            .collect();
        assert_eq!(
            written, want,
            "one file per resource, named for it, not one per reference"
        );

        // And the sharing survives: both layers name the same resource on
        // the way back, rather than one of them naming a copy.
        let back = load_chitra(&bytes).unwrap();
        let mut theirs: Vec<String> = Vec::new();
        for (_, node) in back.nodes() {
            node.each_resource(&mut |id| theirs.push(id.to_string()));
        }
        theirs.sort();
        let mut want = refs.clone();
        want.sort();
        assert_eq!(theirs, want, "every layer names the resource it named");
        assert_eq!(
            back.resources().count(),
            distinct.len(),
            "and the document that comes back holds one of each"
        );
    }

    #[test]
    fn a_document_of_everything_survives_the_round_trip() {
        let mut doc = Document::new(120, 120, ColorMode::Rgb);
        let root = doc.root();
        let red = chitrakar_color::AuthoredColor::Srgb {
            r: 0.9,
            g: 0.2,
            b: 0.1,
            a: 1.0,
        };
        let blue = chitrakar_color::AuthoredColor::Srgb {
            r: 0.1,
            g: 0.3,
            b: 0.9,
            a: 1.0,
        };
        let mut at = 0;
        let mut add = |doc: &mut Document, node: Box<Node>| {
            doc.apply(Command::AddNode {
                parent: root,
                index: at,
                node,
            })
            .unwrap();
            at += 1;
            doc.children_of(root).unwrap()[at - 1]
        };

        // A shape with a gradient and a stroke.
        let mut shape = Node::vector(
            "shape",
            VectorShape::Rect {
                width: 40.0,
                height: 30.0,
                radius: 5.0,
            },
        );
        if let chitrakar_doc::NodeKind::Vector {
            fill,
            stroke,
            gradient,
            ..
        } = &mut shape.kind
        {
            *fill = Some(red.clone());
            *stroke = Some(chitrakar_doc::Stroke {
                color: blue.clone(),
                width: 3.0,
                widths: Vec::new(),
                dash: Vec::new(),
                dash_offset: 0.0,
                cap: chitrakar_doc::StrokeCap::Square,
                join: chitrakar_doc::StrokeJoin::Bevel,
                align: None,
                start_marker: Default::default(),
                end_marker: Default::default(),
                miter: None,
                gradient: None,
            });
            *gradient = Some(chitrakar_doc::Gradient::Linear {
                from: [0.0, 0.0],
                to: [1.0, 1.0],
                stops: vec![
                    chitrakar_doc::GradientStop {
                        offset: 0.0,
                        color: red.clone(),
                    },
                    chitrakar_doc::GradientStop {
                        offset: 1.0,
                        color: blue.clone(),
                    },
                ],
                spread: Default::default(),
            });
        }
        let shape_id = add(&mut doc, Box::new(shape));
        doc.apply(Command::SetEffects {
            id: shape_id,
            effects: vec![chitrakar_doc::Effect::DropShadow {
                dx: 3.0,
                dy: 3.0,
                blur: 2.0,
                color: blue.clone(),
                opacity: 0.7,
                spread: 0.0,
            }],
        })
        .unwrap();

        // A painted layer, with a painted mask over it.
        let paint_id = add(&mut doc, Box::new(Node::paint("brush")));
        doc.apply(Command::AddStroke {
            id: paint_id,
            index: 0,
            stroke: Box::new(chitrakar_doc::PaintStroke {
                points: vec![[10.0, 90.0], [60.0, 100.0], [110.0, 90.0]],
                radii: vec![9.0, 5.0, 7.0],
                color: blue.clone(),
                softness: 0.4,
                opacity: 1.0,
                erase: false,
                source: [0.0, 0.0],
                heal: false,
                clip: None,
            }),
            on_mask: false,
        })
        .unwrap();
        doc.apply(Command::SetMask {
            id: paint_id,
            mask: Some(Box::new(chitrakar_doc::Mask {
                kind: chitrakar_doc::MaskKind::Painted {
                    strokes: vec![chitrakar_doc::PaintStroke {
                        points: vec![[60.0, 95.0]],
                        radii: vec![8.0],
                        color: red.clone(),
                        softness: 0.0,
                        opacity: 1.0,
                        erase: true,
                        source: [0.0, 0.0],
                        heal: false,
                        clip: None,
                    }],
                },
                invert: false,
                feather: 0.0,
            })),
        })
        .unwrap();

        // Text, and the two newest adjustments over everything.
        add(
            &mut doc,
            Box::new(Node::text(
                "words",
                chitrakar_doc::TextSpec::new("Chitrakar", 14.0, red.clone()),
            )),
        );
        add(
            &mut doc,
            Box::new(Node::adjustment(
                "balance",
                chitrakar_doc::Adjustment::WhiteBalance {
                    temperature: 0.3,
                    tint: -0.2,
                    whole: false,
                },
            )),
        );
        add(
            &mut doc,
            Box::new(Node::adjustment(
                "vibrance",
                chitrakar_doc::Adjustment::Vibrance { amount: 0.5 },
            )),
        );
        // A gradient map carries a ramp of its own, which is the only
        // adjustment whose settings have any shape to lose.
        add(
            &mut doc,
            Box::new(Node::adjustment(
                "duotone",
                chitrakar_doc::Adjustment::GradientMap {
                    stops: vec![
                        chitrakar_doc::GradientStop {
                            offset: 0.0,
                            color: blue.clone(),
                        },
                        chitrakar_doc::GradientStop {
                            offset: 0.6,
                            color: red.clone(),
                        },
                    ],
                },
            )),
        );

        // A frame with something pinned inside it, a live copy of the
        // shape, a layer confined to the one below it, and a curve with
        // a channel of its own — everything the newest node kinds and
        // fields carry, so a file written today still reads as itself.
        let frame = add(
            &mut doc,
            Box::new(Node::artboard("frame", 40.0, 40.0, Some(blue.clone()))),
        );
        doc.apply(Command::SetTransform {
            id: frame,
            transform: chitrakar_doc::Transform::translation(70.0, 10.0),
        })
        .unwrap();
        doc.apply(Command::AddNode {
            parent: frame,
            index: 0,
            node: Box::new(Node::vector(
                "in the frame",
                VectorShape::Rect {
                    width: 15.0,
                    height: 15.0,
                    radius: 0.0,
                },
            )),
        })
        .unwrap();
        let inside = doc.children_of(frame).unwrap()[0];
        doc.apply(Command::SetKind {
            id: inside,
            kind: Box::new(chitrakar_doc::NodeKind::Vector {
                shape: VectorShape::Rect {
                    width: 15.0,
                    height: 15.0,
                    radius: 0.0,
                },
                fill: Some(red.clone()),
                stroke: None,
                gradient: None,
            }),
        })
        .unwrap();
        doc.apply(Command::SetPinning {
            id: inside,
            pinned: chitrakar_doc::Pinning {
                x: chitrakar_doc::Pin::End,
                y: chitrakar_doc::Pin::Middle,
            },
        })
        .unwrap();

        let copy = add(&mut doc, Box::new(Node::instance("copy", shape_id)));
        doc.apply(Command::SetTransform {
            id: copy,
            transform: chitrakar_doc::Transform::translation(5.0, 70.0),
        })
        .unwrap();
        doc.apply(Command::SetOpacity {
            id: copy,
            opacity: 0.6,
        })
        .unwrap();

        let over = add(
            &mut doc,
            Box::new(Node::vector(
                "clipped to the copy",
                VectorShape::Ellipse { rx: 30.0, ry: 30.0 },
            )),
        );
        doc.apply(Command::SetKind {
            id: over,
            kind: Box::new(chitrakar_doc::NodeKind::Vector {
                shape: VectorShape::Ellipse { rx: 30.0, ry: 30.0 },
                fill: Some(blue.clone()),
                stroke: None,
                gradient: None,
            }),
        })
        .unwrap();
        doc.apply(Command::SetClipped {
            id: over,
            clipped: true,
        })
        .unwrap();

        add(
            &mut doc,
            Box::new(Node::adjustment(
                "graded",
                chitrakar_doc::Adjustment::Curves {
                    points: vec![[0.0, 0.0], [0.5, 0.6], [1.0, 1.0]],
                    red: vec![[0.0, 0.1], [1.0, 0.9]],
                    green: Vec::new(),
                    blue: Vec::new(),
                },
            )),
        );

        // A region picked out of the page, and a stroke confined to one.
        // Both are document state that nothing else carries, and a file
        // that loses either loses work: the region silently, the stroke
        // by letting paint out of where it was held.
        doc.apply(Command::SetSelection {
            selection: Some(Box::new(chitrakar_doc::Mask {
                kind: chitrakar_doc::MaskKind::Vector {
                    shape: chitrakar_doc::VectorShape::Ellipse { rx: 22.0, ry: 14.0 },
                    transform: chitrakar_doc::Transform::translation(50.0, 40.0),
                },
                invert: true,
                feather: 2.5,
            })),
        })
        .unwrap();
        let held = add(&mut doc, Box::new(Node::paint("held")));
        doc.apply(Command::AddStroke {
            id: held,
            index: 0,
            stroke: Box::new(chitrakar_doc::PaintStroke {
                points: vec![[10.0, 20.0], [100.0, 30.0]],
                radii: vec![6.0],
                color: red.clone(),
                softness: 0.0,
                opacity: 1.0,
                erase: false,
                source: [0.0, 0.0],
                heal: false,
                clip: Some(std::sync::Arc::new(chitrakar_doc::Mask {
                    kind: chitrakar_doc::MaskKind::Vector {
                        shape: chitrakar_doc::VectorShape::Rect {
                            width: 40.0,
                            height: 60.0,
                            radius: 0.0,
                        },
                        transform: chitrakar_doc::Transform::default(),
                    },
                    invert: false,
                    feather: 0.0,
                })),
            }),
            on_mask: false,
        })
        .unwrap();

        let before = chitrakar_render::render(&doc).unwrap();
        let back = load_chitra(&save_chitra(&doc).unwrap()).unwrap();
        assert!(
            matches!(
                back.selection().map(|m| (&m.kind, m.invert)),
                Some((chitrakar_doc::MaskKind::Vector { .. }, true))
            ),
            "what was picked out came back, inside out as it went"
        );
        assert_eq!(
            back.selection().map(|m| m.feather),
            Some(2.5),
            "with its edge as soft as it was: a softness is a number \
             rather than a shape, and the easiest thing in a region to \
             drop on the way through a file"
        );
        assert!(
            matches!(
                &back.node(held).unwrap().kind,
                chitrakar_doc::NodeKind::Paint { strokes }
                    if strokes[0].clip.is_some()
            ),
            "and the stroke is still held to the region it was painted in"
        );
        // The same pixels can come from a document that lost what it was
        // made of, so check the shape of it too.
        assert!(
            matches!(
                back.node(frame).unwrap().kind,
                chitrakar_doc::NodeKind::Artboard {
                    width: 40.0,
                    height: 40.0,
                    background: Some(_),
                    ..
                }
            ),
            "the frame came back a frame"
        );
        assert_eq!(back.children_of(frame).unwrap().len(), 1, "holding its own");
        assert_eq!(
            back.node(inside).unwrap().pinned,
            chitrakar_doc::Pinning {
                x: chitrakar_doc::Pin::End,
                y: chitrakar_doc::Pin::Middle,
            },
            "and what is pinned in it is still pinned"
        );
        assert!(
            matches!(
                back.node(copy).unwrap().kind,
                chitrakar_doc::NodeKind::Instance { of, .. } if of == shape_id
            ),
            "the copy still follows what it followed"
        );
        assert!(back.node(over).unwrap().clipped, "and the clip survived");
        let chitrakar_doc::NodeKind::Vector {
            stroke: Some(line), ..
        } = &back.node(shape_id).unwrap().kind
        else {
            panic!("a stroked shape")
        };
        assert_eq!(
            (line.cap, line.join),
            (
                chitrakar_doc::StrokeCap::Square,
                chitrakar_doc::StrokeJoin::Bevel
            ),
            "and the line still ends and turns the way it was drawn"
        );
        let after = chitrakar_render::render(&back).unwrap();
        assert_eq!((before.width, before.height), (after.width, after.height));
        let mut worst = 0.0f32;
        for (p, q) in before.pixels.iter().zip(&after.pixels) {
            for (u, v) in [(p.r, q.r), (p.g, q.g), (p.b, q.b), (p.a, q.a)] {
                worst = worst.max((u - v).abs());
            }
        }
        assert!(worst < 1e-6, "the page came back different by {worst}");
        // And it is a page with something on it, not two blank ones.
        let ink = before.pixels.iter().filter(|p| p.a > 0.01).count();
        assert!(ink > 1000, "there was something to compare ({ink} pixels)");
    }

    /// A painting is strokes, not pixels, so it saves as what it is and
    /// comes back still editable.
    #[test]
    fn a_painting_saves_as_its_strokes() {
        let mut doc = Document::new(64, 64, ColorMode::Rgb);
        let root = doc.root();
        doc.apply(Command::AddNode {
            parent: root,
            index: 0,
            node: Box::new(Node::paint("brush")),
        })
        .unwrap();
        let id = doc.children_of(root).unwrap()[0];
        doc.apply(Command::AddStroke {
            id,
            index: 0,
            on_mask: false,
            stroke: Box::new(chitrakar_doc::PaintStroke {
                points: vec![[4.0, 4.0], [20.0, 30.0]],
                radii: vec![3.0, 6.0],
                color: chitrakar_color::AuthoredColor::Srgb {
                    r: 0.2,
                    g: 0.4,
                    b: 0.9,
                    a: 1.0,
                },
                softness: 0.5,
                opacity: 1.0,
                erase: false,
                source: [0.0, 0.0],
                heal: false,
                clip: None,
            }),
        })
        .unwrap();

        let restored = load_chitra(&save_chitra(&doc).unwrap()).unwrap();
        let node = restored
            .node(restored.children_of(restored.root()).unwrap()[0])
            .unwrap();
        let chitrakar_doc::NodeKind::Paint { strokes } = &node.kind else {
            panic!("not a paint layer: {:?}", node.kind);
        };
        assert_eq!(strokes.len(), 1);
        assert_eq!(strokes[0].points, vec![[4.0, 4.0], [20.0, 30.0]]);
        assert_eq!(strokes[0].radii, vec![3.0, 6.0]);
        assert_eq!(strokes[0].softness, 0.5);
    }

    #[test]
    fn resources_roundtrip_through_container() {
        let mut doc = Document::new(64, 64, ColorMode::Rgb);
        let rgba8 = vec![
            10, 20, 30, 255, /**/ 40, 50, 60, 255, //
            70, 80, 90, 200, /**/ 0, 0, 0, 0,
        ];
        let id = doc.add_resource(2, 2, rgba8.clone());
        showing(&mut doc, &id, None);

        let bytes = save_chitra(&doc).unwrap();
        let restored = load_chitra(&bytes).unwrap();
        let res = restored.resource(&id).unwrap();
        assert_eq!((res.width, res.height), (2, 2));
        assert_eq!(*res.rgba8, rgba8, "pixel bytes survive the PNG roundtrip");
    }

    /// Needs a real CMYK press profile; see CHITRAKAR_TEST_CMYK_ICC in
    /// chitrakar-color's cms tests.
    #[test]
    fn cmyk_profile_roundtrips_through_container() {
        let Ok(path) = std::env::var("CHITRAKAR_TEST_CMYK_ICC") else {
            eprintln!("skipped: set CHITRAKAR_TEST_CMYK_ICC to run");
            return;
        };
        let icc = std::fs::read(path).unwrap();
        let mut doc = Document::new(8, 8, ColorMode::Cmyk);
        doc.set_cmyk_profile(icc.clone()).unwrap();

        let bytes = save_chitra(&doc).unwrap();
        let restored = load_chitra(&bytes).unwrap();
        assert_eq!(restored.cmyk_profile_bytes(), Some(icc.as_slice()));
        assert!(restored.cmyk_cms().is_some(), "transform rebuilt on load");
    }

    #[test]
    fn fonts_travel_inside_the_container() {
        let mut doc = Document::new(8, 8, ColorMode::Rgb);
        let root = doc.root();
        doc.apply(Command::AddNode {
            parent: root,
            index: 0,
            node: Box::new(Node::text(
                "t",
                chitrakar_doc::TextSpec::new(
                    "hi",
                    12.0,
                    chitrakar_color::AuthoredColor::Srgb {
                        r: 0.0,
                        g: 0.0,
                        b: 0.0,
                        a: 1.0,
                    },
                ),
            )),
        })
        .unwrap();
        let face = b"not really a font, but the container does not care".to_vec();
        let bytes = save_chitra_with_fonts(&doc, &[("A Face / with odd name", &face)]).unwrap();

        let opened = load_chitra_with_fonts(&bytes).unwrap();
        assert_eq!(opened.doc.node_count(), 2);
        assert_eq!(opened.fonts.len(), 1);
        assert_eq!(opened.fonts[0].0, "A Face / with odd name");
        assert_eq!(opened.fonts[0].1, face, "the file comes back byte for byte");
        assert!(
            load_chitra(&bytes).is_ok(),
            "the plain loader reads the same file"
        );

        let plain = save_chitra(&doc).unwrap();
        assert!(load_chitra_with_fonts(&plain).unwrap().fonts.is_empty());
        assert!(
            !String::from_utf8_lossy(&plain).contains("\"fonts\""),
            "a document without fonts writes no fonts field"
        );
    }

    /// A face listed again and again is read once, and an entry that
    /// unpacks to far more than it was packed from — noughts, not a face
    /// — is not read at all, and is said.
    #[test]
    fn a_face_listed_many_times_is_read_once_and_a_bomb_not_at_all() {
        // Text set in the noughts, which is what makes them worth saying.
        let mut doc = Document::new(8, 8, ColorMode::Rgb);
        let mut spec = chitrakar_doc::TextSpec::new(
            "a",
            12.0,
            chitrakar_color::AuthoredColor::Srgb {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 1.0,
            },
        );
        spec.font = "Noughts".into();
        let root = doc.root();
        doc.apply(Command::AddNode {
            parent: root,
            index: 0,
            node: Box::new(Node::text("t", spec)),
        })
        .unwrap();
        let face = b"not really a font".to_vec();
        let bytes = save_chitra_with_fonts(&doc, &[("Face", &face)]).unwrap();
        let mut zip = ZipArchive::new(Cursor::new(&bytes)).unwrap();
        let mut manifest = String::new();
        zip.by_name(MANIFEST_PATH)
            .unwrap()
            .read_to_string(&mut manifest)
            .unwrap();
        let mut value: serde_json::Value = serde_json::from_str(&manifest).unwrap();
        let listed = value["fonts"][0].clone();
        let mut fonts = vec![listed; 500];
        fonts.push(serde_json::json!({"name": "Noughts", "file": "fonts/bomb.ttf"}));
        value["fonts"] = fonts.into();
        let mut out = Vec::new();
        {
            let mut w = ZipWriter::new(Cursor::new(&mut out));
            w.start_file(MANIFEST_PATH, SimpleFileOptions::default())
                .unwrap();
            w.write_all(value.to_string().as_bytes()).unwrap();
            w.start_file("fonts/0.ttf", SimpleFileOptions::default())
                .unwrap();
            w.write_all(&face).unwrap();
            w.start_file("fonts/bomb.ttf", SimpleFileOptions::default())
                .unwrap();
            w.write_all(&vec![0u8; 32 << 20]).unwrap();
            w.finish().unwrap();
        }
        let opened = load_chitra_with_fonts(&out).unwrap();
        assert_eq!(opened.fonts.len(), 1, "one face, read once");
        assert_eq!(opened.fonts[0].1, face);
        assert!(
            opened.lost.iter().any(|l| l.contains("Noughts")),
            "the noughts are said: {:?}",
            opened.lost
        );
    }

    /// A page nobody wrote goes into a file and comes back the same
    /// picture.
    ///
    /// The shared fixture asks this of a document with one of everything
    /// in it, which is the question worth asking first. It cannot ask it
    /// of the *combinations* nobody thought of — a blend under a mask
    /// inside a faded group, a copy of a layer that is held to the one
    /// under it — because every one of those had to be thought of to be
    /// put there. These pages are drawn from a seed instead, so a
    /// hundred of them cost nothing to ask and a failure names the seed
    /// that found it.
    ///
    /// Held to the picture and not to the document: two documents that
    /// serialize the same draw the same, so comparing the JSON would be
    /// comparing the round trip with itself.
    #[test]
    fn a_page_nobody_wrote_goes_into_a_file_and_comes_back() {
        let mut drawn = 0usize;
        for seed in 0..120u64 {
            let doc = chitrakar_doc::fixture::page(seed);
            let bytes =
                save_chitra(&doc).unwrap_or_else(|e| panic!("seed {seed} would not save: {e}"));
            let back = load_chitra(&bytes)
                .unwrap_or_else(|e| panic!("seed {seed} would not open again: {e}"));
            let (was, now) = (
                chitrakar_render::render(&doc).unwrap(),
                chitrakar_render::render(&back).unwrap(),
            );
            let mut off = None;
            for (i, (a, b)) in was.pixels.iter().zip(&now.pixels).enumerate() {
                if (a.r - b.r).abs() > 1e-6
                    || (a.g - b.g).abs() > 1e-6
                    || (a.b - b.b).abs() > 1e-6
                    || (a.a - b.a).abs() > 1e-6
                {
                    off = Some((i % 48, i / 48, *a, *b));
                    break;
                }
            }
            assert!(
                off.is_none(),
                "seed {seed} came back a different picture at {:?}",
                off.unwrap()
            );
            // And it drew something: a page of nothing would pass this
            // without the file having carried anything.
            if was.pixels.iter().any(|p| p.a > 0.001) {
                drawn += 1;
            }
        }
        assert!(drawn > 100, "only {drawn} of the pages drew anything");
    }

    /// A file written when a stand-in was a *position* among the
    /// original's layers opens as the page it was, with each stand-in
    /// pointing at the layer it stood for.
    ///
    /// Both are lists of numbers in the JSON, so nothing in the bytes
    /// says which a file meant — the format version does, and a file that
    /// meant positions is carried over on the way in. Without that, every
    /// stand-in in every older file would point at whichever layer
    /// happened to have that id, which is a different picture and not an
    /// error anything could catch.
    #[test]
    fn a_file_that_said_where_a_stand_in_sat_opens_as_the_page_it_was() {
        let f = chitrakar_doc::fixture::everything();
        let bytes = save_chitra(&f.doc).unwrap();
        let mut zip = ZipArchive::new(Cursor::new(&bytes[..])).unwrap();
        let mut manifest = String::new();
        zip.by_name(MANIFEST_PATH)
            .unwrap()
            .read_to_string(&mut manifest)
            .unwrap();
        let mut v: serde_json::Value = serde_json::from_str(&manifest).unwrap();
        // Written back the old way: the version it was, and each
        // stand-in as where its layer sits among the original's.
        v["format_version"] = STAND_INS_BY_POSITION_THROUGH.into();
        let children = v["document"]["children"].clone();
        let mut written = 0;
        for (_, node) in v["document"]["nodes"].as_object_mut().unwrap() {
            let Some(inst) = node["kind"].get_mut("Instance") else {
                continue;
            };
            let of = inst["of"].as_u64().unwrap();
            let theirs: Vec<u64> = children[of.to_string()]
                .as_array()
                .map(|a| a.iter().map(|v| v.as_u64().unwrap()).collect())
                .unwrap_or_default();
            let was: Vec<u64> = inst["replaces"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_u64().unwrap())
                .collect();
            if was.is_empty() {
                continue;
            }
            let positions: Vec<serde_json::Value> = was
                .iter()
                .map(|id| {
                    serde_json::json!(theirs
                        .iter()
                        .position(|t| t == id)
                        .expect("a layer of the original"))
                })
                .collect();
            assert_ne!(
                positions,
                was.iter()
                    .map(|id| serde_json::json!(id))
                    .collect::<Vec<_>>(),
                "the two ways of saying it have to differ for this to test anything"
            );
            inst["replaces"] = positions.into();
            written += 1;
        }
        assert_eq!(written, 1, "the fixture holds one copy that differs");

        let others: Vec<String> = zip
            .file_names()
            .filter(|n| *n != MANIFEST_PATH)
            .map(String::from)
            .collect();
        let mut old = Vec::new();
        {
            let mut w = ZipWriter::new(Cursor::new(&mut old));
            w.start_file(MANIFEST_PATH, SimpleFileOptions::default())
                .unwrap();
            w.write_all(v.to_string().as_bytes()).unwrap();
            for name in others {
                let mut body = Vec::new();
                zip.by_name(&name).unwrap().read_to_end(&mut body).unwrap();
                w.start_file(&name, SimpleFileOptions::default()).unwrap();
                w.write_all(&body).unwrap();
            }
            w.finish().unwrap();
        }
        let back = load_chitra(&old).unwrap();
        assert_eq!(
            back.node(f.differs).unwrap().kind,
            f.doc.node(f.differs).unwrap().kind,
            "the stand-in points at the layer again"
        );
        // And the picture, which is the thing: an account of the
        // document agreeing proves less than the page coming out the
        // same.
        let (was, now) = (
            chitrakar_render::render(&f.doc).unwrap(),
            chitrakar_render::render(&back).unwrap(),
        );
        assert!(
            was.pixels
                .iter()
                .zip(&now.pixels)
                .all(|(a, b)| (a.r - b.r).abs() < 1e-6
                    && (a.g - b.g).abs() < 1e-6
                    && (a.b - b.b).abs() < 1e-6
                    && (a.a - b.a).abs() < 1e-6),
            "the page it was"
        );
    }

    #[test]
    fn newer_major_version_is_refused() {
        let doc = Document::new(8, 8, ColorMode::Rgb);
        let bytes = save_chitra(&doc).unwrap();
        let tampered = String::from_utf8({
            let mut zip = ZipArchive::new(Cursor::new(&bytes[..])).unwrap();
            let mut s = Vec::new();
            zip.by_name(MANIFEST_PATH)
                .unwrap()
                .read_to_end(&mut s)
                .unwrap();
            s
        })
        .unwrap()
        .replace(
            &format!("\"format_version\":{FORMAT_VERSION}"),
            "\"format_version\":99",
        );
        let zipped = |manifest: &str| {
            let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
            zip.start_file(MANIFEST_PATH, SimpleFileOptions::default())
                .unwrap();
            zip.write_all(manifest.as_bytes()).unwrap();
            zip.finish().unwrap().into_inner()
        };
        assert!(matches!(
            load_chitra(&zipped(&tampered)),
            Err(ContainerError::UnsupportedVersion { found: 99, .. })
        ));
        // And one carrying something this version cannot read at all —
        // a field of a type it does not expect — is still a newer
        // version's, not a damaged file.
        let stranger = tampered.replacen("\"width\":8", "\"width\": {\"a new\": \"shape\"}", 1);
        assert_ne!(stranger, tampered, "the manifest says its width");
        assert!(matches!(
            load_chitra(&zipped(&stranger)),
            Err(ContainerError::UnsupportedVersion { found: 99, .. })
        ));
    }
}
