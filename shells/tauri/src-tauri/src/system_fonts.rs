//! The fonts installed on this computer, for the Text panel to offer.
//!
//! A page has no way to ask in any of the web views the app runs in, and the
//! list held the few faces the editor carries: any other had to be found as a
//! file and added. They are listed by name here and one is read only when it
//! is chosen; what is read is only ever a file of that list.

use fontdb::{Database, Source, Style};
use serde::Serialize;
use std::path::PathBuf;

/// One face of a family.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SystemFont {
    pub family: String,
    pub postscript: String,
    pub weight: u16,
    pub italic: bool,
    /// From 1, the narrowest, by 5, plain, to 9.
    pub stretch: u16,
    pub path: String,
}

/// Every face of `db` that is a file.
fn listed(db: &Database) -> Vec<SystemFont> {
    db.faces()
        .filter_map(|f| {
            let path = match &f.source {
                Source::File(path) | Source::SharedFile(path, _) => path.to_str()?.to_string(),
                Source::Binary(_) => return None,
            };
            let family = f.families.first()?.0.clone();
            // (A Mac's own, not for anybody's use, begin with a dot.)
            if family.starts_with('.') || family.trim().is_empty() {
                return None;
            }
            Some(SystemFont {
                family,
                postscript: f.post_script_name.clone(),
                weight: f.weight.0,
                italic: f.style != Style::Normal,
                stretch: f.stretch.to_number(),
                path,
            })
        })
        .collect()
}

fn installed() -> &'static Vec<SystemFont> {
    static ALL: std::sync::OnceLock<Vec<SystemFont>> = std::sync::OnceLock::new();
    ALL.get_or_init(|| {
        let mut db = Database::new();
        db.load_system_fonts();
        listed(&db)
    })
}

/// The list, read off the system once.
#[tauri::command]
pub async fn system_fonts() -> Vec<SystemFont> {
    installed().clone()
}

/// The file of one of them.
#[tauri::command]
pub async fn read_system_font(path: String) -> Result<tauri::ipc::Response, String> {
    if !installed().iter().any(|f| f.path == path) {
        return Err("that is not one of this computer's fonts".into());
    }
    std::fs::read(PathBuf::from(&path))
        .map(tauri::ipc::Response::new)
        .map_err(|e| format!("{path}: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A folder's fonts are listed by family, with what sets each apart, and
    /// nothing that is not a file of the list is read.
    #[test]
    fn the_fonts_there_are_listed_and_no_other_file_is_read() {
        let folder = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../core/render/assets");
        let mut db = Database::new();
        db.load_fonts_dir(folder);
        let all = listed(&db);
        let sans = all
            .iter()
            .find(|f| f.family == "DejaVu Sans" && f.weight == 400)
            .expect("the bundled face");
        assert!(!sans.italic && sans.stretch == 5 && sans.path.ends_with(".ttf"));
        assert_eq!(sans.postscript, "DejaVuSans");
        let refused = tauri::async_runtime::block_on(read_system_font("/etc/hostname".into()));
        assert!(refused.is_err());
    }
}
