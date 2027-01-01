//! The inks a CMYK picture came with, kept beside what it shows as.
//!
//! The editor draws in RGB, and a separation turned into RGB and back is
//! another separation: a black that was black ink alone comes back as all
//! four, and the press prints a grey tint in colour. So a CMYK picture with
//! the profile it was separated for keeps its inks as a file of the
//! document's own (`Document::originals`, named by `Resource::inks`), and a
//! PDF made for the same press writes them as they came.

use std::io::{Read, Write};

const MARK: &[u8; 8] = b"CHINKS1\0";

/// A picture's inks, four bytes a pixel, no ink 0 and full ink 255, and the
/// press profile they were separated for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Inks {
    pub cmyk: Vec<u8>,
    pub icc: Vec<u8>,
}

/// Which profile: its name among the document's contents.
fn which(icc: &[u8]) -> String {
    chitrakar_doc::content_id(0, 0, icc)
}

impl Inks {
    /// As a document keeps them, for the picture `id` of this size.
    pub fn kept(&self, id: &str, width: u32, height: u32) -> Option<Vec<u8>> {
        if self.cmyk.len() as u64 != u64::from(width) * u64::from(height) * 4 || id.len() != 16 {
            return None;
        }
        let mut out = MARK.to_vec();
        out.extend_from_slice(id.as_bytes());
        out.extend_from_slice(which(&self.icc).as_bytes());
        out.extend_from_slice(&width.to_le_bytes());
        out.extend_from_slice(&height.to_le_bytes());
        let mut packed = flate2::write::ZlibEncoder::new(out, flate2::Compression::fast());
        packed.write_all(&self.cmyk).ok()?;
        packed.finish().ok()
    }
}

/// The inks kept for the picture `id`, where they are its and were
/// separated for the press `icc` is the profile of.
pub fn kept_for(
    bytes: &[u8],
    id: &str,
    (width, height): (u32, u32),
    icc: &[u8],
) -> Option<Vec<u8>> {
    let rest = bytes.strip_prefix(MARK)?;
    let rest = rest.strip_prefix(id.as_bytes())?;
    let rest = rest.strip_prefix(which(icc).as_bytes())?;
    let rest = rest.strip_prefix(&width.to_le_bytes())?;
    let rest = rest.strip_prefix(&height.to_le_bytes())?;
    let most = u64::from(width) * u64::from(height) * 4;
    let mut out = Vec::new();
    flate2::read::ZlibDecoder::new(rest)
        .take(most + 1)
        .read_to_end(&mut out)
        .ok()?;
    (out.len() as u64 == most).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inks_are_kept_for_their_picture_and_their_press() {
        let inks = Inks {
            cmyk: (0..24).collect(),
            icc: b"a press".to_vec(),
        };
        let id = chitrakar_doc::content_id(3, 2, &[7; 24]);
        let kept = inks.kept(&id, 3, 2).unwrap();
        assert_eq!(kept_for(&kept, &id, (3, 2), b"a press").unwrap(), inks.cmyk);
        assert!(kept_for(&kept, &id, (3, 2), b"another").is_none());
        assert!(kept_for(&kept, &id, (2, 3), b"a press").is_none());
        let other = chitrakar_doc::content_id(3, 2, &[8; 24]);
        assert!(kept_for(&kept, &other, (3, 2), b"a press").is_none());
        for cut in 0..kept.len() {
            assert!(kept_for(&kept[..cut], &id, (3, 2), b"a press").is_none());
        }
    }
}
