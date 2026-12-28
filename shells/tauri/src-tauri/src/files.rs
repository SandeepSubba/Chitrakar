//! Files by path: what a desktop application does with them and a
//! browser tab cannot.
//!
//! In a browser a document is saved by being downloaded, which writes a
//! new copy every time and never knows where the last one went. Here a
//! document remembers the file it came from, Save writes back over it,
//! and the panels are the system's own. Everything that is not a panel
//! is plain functions over paths, so it is tested without a window.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

/// One line of a panel's "files of type" list.
#[derive(Debug, Clone, serde::Deserialize)]
pub struct Filter {
    pub name: String,
    pub extensions: Vec<String>,
}

/// When a file was last written and how long it is, as words to compare.
pub fn stamp_of(path: &Path) -> Option<String> {
    let said = fs::metadata(path).ok()?;
    let when = said
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?;
    Some(format!("{}-{}", when.as_nanos(), said.len()))
}

/// Extensions as they are and in capitals, which Linux's own panel tells
/// apart: a camera writes `IMG_0001.JPG`, and Open did not list it.
pub fn either_case(extensions: &[String]) -> Vec<String> {
    let mut out = extensions.to_vec();
    for ext in extensions {
        let up = ext.to_uppercase();
        if !out.contains(&up) {
            out.push(up);
        }
    }
    out
}

/// Write a file so that it is either the old one or the new one, never
/// half of each. Saving over a document is the one write in the app that
/// destroys something if it stops halfway — a full disk, a pulled cable,
/// a crash — so the bytes go to a file beside it first and take its
/// place only once they are all down.
pub fn write_whole(path: &Path, bytes: &[u8]) -> io::Result<()> {
    // A link is written through to what it names: renamed over, the
    // link became a file of its own and the document it named kept the
    // old contents.
    let path = match fs::symlink_metadata(path) {
        Ok(m) if m.file_type().is_symlink() => match fs::canonicalize(path) {
            Ok(p) => p,
            // A link to nothing yet: written where it points, which then
            // is something.
            Err(_) => {
                let to = fs::read_link(path)?;
                path.parent().map_or(to.clone(), |dir| dir.join(&to))
            }
        },
        _ => path.to_path_buf(),
    };
    let path = path.as_path();
    let was = fs::metadata(path).ok();
    if let Some(m) = &was {
        // A file made read-only is not saved over without a word: it was
        // replaced, and came out writable.
        if m.permissions().readonly() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "the file is read-only; use Save as to keep it under another name",
            ));
        }
        // A file with other names (a hard link) is written where it lies,
        // or its other names keep the old contents.
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if m.is_file() && m.nlink() > 1 {
                // Written whole beside it first, so a disk with no room
                // says so before the document is touched (truncated and
                // then refused, a hard-linked document was lost); then let
                // go of, and the room it took is the room the document
                // needs.
                let stamp = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.subsec_nanos())
                    .unwrap_or(0);
                let trial =
                    path.with_file_name(format!(".chitrakar-{}-{stamp}.part", std::process::id()));
                let tried = (|| {
                    let mut f = fs::File::create(&trial)?;
                    f.write_all(bytes)?;
                    f.sync_all()
                })();
                let _ = fs::remove_file(&trial);
                tried?;
                let mut file = fs::OpenOptions::new()
                    .write(true)
                    .truncate(true)
                    .open(path)?;
                file.write_all(bytes)?;
                return file.sync_all();
            }
        }
    }
    // Named short and hidden beside it, whatever the document is called:
    // named after it, a long name (96 Japanese characters is 247 bytes)
    // went past the 255 a name may be, and no save could be made.
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    let part = path.with_file_name(format!(".chitrakar-{}-{stamp}.part", std::process::id()));
    if path.file_name().is_none() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "no file name"));
    }
    let written = (|| {
        let mut file = fs::File::create(&part)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        // It takes the old one's permissions, and its group: a private
        // file came out readable by everyone, and a shared one out of
        // its group's reach.
        if let Some(m) = &was {
            fs::set_permissions(&part, m.permissions())?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                let _ = std::os::unix::fs::chown(&part, Some(m.uid()), Some(m.gid()));
            }
        }
        Ok(())
    })();
    let placed = written.and_then(|()| fs::rename(&part, path));
    if placed.is_err() {
        // Whatever went wrong, the half-written copy is not something
        // anybody should find later.
        let _ = fs::remove_file(&part);
    }
    placed
}

/// A path as the webview spells it. Paths cross in a header so the bytes
/// beside them can cross as bytes, and a header is ASCII, so the app
/// sends it through `encodeURIComponent` and this takes it back.
pub fn path_from_header(encoded: &str) -> Result<PathBuf, String> {
    let raw = encoded.as_bytes();
    let mut out = Vec::with_capacity(raw.len());
    let mut i = 0;
    while i < raw.len() {
        if raw[i] == b'%' {
            let hex = raw
                .get(i + 1..i + 3)
                .and_then(|h| std::str::from_utf8(h).ok())
                .and_then(|h| u8::from_str_radix(h, 16).ok())
                .ok_or_else(|| format!("the path is not encoded properly: {encoded}"))?;
            out.push(hex);
            i += 3;
        } else {
            out.push(raw[i]);
            i += 1;
        }
    }
    let path = String::from_utf8(out).map_err(|_| "the path is not UTF-8".to_string())?;
    if path.is_empty() {
        return Err("no path was given".into());
    }
    Ok(PathBuf::from(path))
}

/// A chosen path as a string the webview can keep. A path that is not
/// Unicode would come back as some other file if it were made into one
/// lossily, so it is refused instead.
pub fn path_to_string(path: PathBuf) -> Result<String, String> {
    path.into_os_string()
        .into_string()
        .map_err(|p| format!("{} cannot be named here", p.to_string_lossy()))
}

/// What the page calls a file a panel chose: its path where it has one,
/// and otherwise the address the system gave for it. Android's picker
/// hands over `content://` addresses — a file in Drive, in Downloads,
/// in another app's keeping — which are not paths and never become
/// one; only the system can open them, so they are kept as they came
/// and opened through it ([`is_address`]).
///
/// On an iPhone or an iPad a `file://` address is kept too. A file
/// picked there is the app's to read only while it holds the grant the
/// picker gave with it, and the fs plugin takes that grant when it opens
/// a `file://` address — read as a bare path, the same file is refused.
pub fn chosen(file: tauri_plugin_fs::FilePath) -> Result<String, String> {
    chosen_on(file, KEEP_FILE_ADDRESSES)
}

/// Whether `file://` addresses are kept as addresses here: on iOS.
pub const KEEP_FILE_ADDRESSES: bool = cfg!(target_os = "ios");

/// [`chosen`], with whether this platform keeps `file://` addresses
/// said outright, so both answers are tested on any machine.
pub fn chosen_on(file: tauri_plugin_fs::FilePath, keep_file: bool) -> Result<String, String> {
    use tauri_plugin_fs::FilePath;
    match file {
        FilePath::Path(p) => path_to_string(p),
        FilePath::Url(u) if u.scheme() == "file" && !keep_file => u
            .to_file_path()
            .map_err(|()| format!("{u} is not a file on this device"))
            .and_then(path_to_string),
        FilePath::Url(u) => Ok(u.to_string()),
    }
}

/// Whether what the page calls a file is an address only the system can
/// open (see [`chosen`]) rather than a path. A Windows drive letter reads
/// as a one-letter scheme and is a path; so is a `file:` address, except
/// on iOS.
pub fn is_address(name: &str) -> bool {
    is_address_on(name, KEEP_FILE_ADDRESSES)
}

/// The bytes a page sent as the body of a command. As bytes, wherever the
/// page can send them so; Android's cannot, and sends a list of numbers:
/// asked for bytes alone, nothing could be saved there.
pub fn sent(body: &tauri::ipc::InvokeBody) -> Result<std::borrow::Cow<'_, [u8]>, String> {
    use std::borrow::Cow;
    match body {
        tauri::ipc::InvokeBody::Raw(bytes) => Ok(Cow::Borrowed(bytes)),
        tauri::ipc::InvokeBody::Json(serde_json::Value::Array(list)) => list
            .iter()
            .map(|v| v.as_u64().and_then(|v| u8::try_from(v).ok()))
            .collect::<Option<Vec<u8>>>()
            .map(Cow::Owned)
            .ok_or_else(|| "what was sent is not bytes".to_string()),
        _ => Err("this must be sent as bytes".to_string()),
    }
}

/// What a file the system asks the app to open is called to the page: its
/// path, or its address where it has none (an Android share) or where the
/// system will only read it by that (iOS). Kept as paths alone, "Open
/// with" on a phone brought up the app and opened nothing.
#[cfg(any(target_os = "macos", target_os = "ios", target_os = "android", test))]
pub fn opened(address: &tauri::Url, keep_file: bool) -> Option<String> {
    if address.scheme() == "file" && !keep_file {
        return address
            .to_file_path()
            .ok()?
            .into_os_string()
            .into_string()
            .ok();
    }
    Some(address.to_string())
}

/// [`is_address`], with the platform's answer about `file:` said outright.
pub fn is_address_on(name: &str, keep_file: bool) -> bool {
    use std::str::FromStr;
    matches!(
        tauri_plugin_fs::FilePath::from_str(name),
        Ok(tauri_plugin_fs::FilePath::Url(u)) if u.scheme() != "file" || keep_file
    )
}

/// The file name a save panel should offer, with the extension the
/// first filter wants if the name has none of its own. Some panels add
/// it and some do not; this way they all start from the same name.
pub fn offered_name(name: &str, filters: &[Filter]) -> String {
    let name = name.trim();
    let name = if name.is_empty() { "untitled" } else { name };
    match filters.first().and_then(|f| f.extensions.first()) {
        Some(ext) if !has_extension(name, ext) => format!("{name}.{ext}"),
        _ => name.to_string(),
    }
}

/// The path a save panel answered with, made to end the way the file
/// is: a panel that lets the extension be typed away would otherwise
/// write a PNG nothing will open as one.
pub fn with_extension(path: PathBuf, filters: &[Filter]) -> PathBuf {
    let Some(ext) = filters.first().and_then(|f| f.extensions.first()) else {
        return path;
    };
    let fits = filters
        .iter()
        .flat_map(|f| &f.extensions)
        .any(|e| path.extension().is_some_and(|x| x.eq_ignore_ascii_case(e)));
    if fits {
        return path;
    }
    let mut named = path.into_os_string();
    named.push(format!(".{ext}"));
    PathBuf::from(named)
}

/// Whether a file would be replaced that the save panel has not asked
/// about: the name it was answered with was given an ending, and there is
/// one of that name.
pub fn needs_asking(answered: &Path, named: &Path) -> bool {
    answered != named && fs::symlink_metadata(named).is_ok()
}

/// Which of these paths something is already at. A save panel asks
/// about replacing a file itself; writing several into a folder has no
/// panel to ask, so the app asks, and this is what it asks about.
pub fn already_there(paths: &[String]) -> Vec<String> {
    paths
        .iter()
        .filter(|p| fs::symlink_metadata(p).is_ok())
        .cloned()
        .collect()
}

/// One of lensfun's database files, by its name, for the page to give
/// the engine.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct LensFile {
    pub name: String,
    pub text: String,
}

/// Where a system keeps lensfun's lens database: its update tool's
/// folders first (newer than what came with the system), then the
/// packaged ones, newest format first. Linux's packages, Homebrew's on
/// either kind of Mac, and a build installed under /usr/local.
pub fn lensfun_folders(home: Option<&Path>) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for version in ["version_2", "version_1"] {
        if let Some(home) = home {
            out.push(home.join(".local/share/lensfun/updates").join(version));
        }
        out.push(Path::new("/var/lib/lensfun-updates").join(version));
        for root in ["/usr/share", "/usr/local/share", "/opt/homebrew/share"] {
            out.push(Path::new(root).join("lensfun").join(version));
        }
    }
    for root in ["/usr/share", "/usr/local/share", "/opt/homebrew/share"] {
        out.push(Path::new(root).join("lensfun"));
    }
    out
}

/// The XML files of the first of `folders` that has any: one database,
/// not two versions of it laid over each other. Nothing past 64 MB.
pub fn lens_files_in(folders: &[PathBuf]) -> Vec<LensFile> {
    for folder in folders {
        let Ok(entries) = fs::read_dir(folder) else {
            continue;
        };
        let mut paths: Vec<PathBuf> = entries
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("xml")))
            .collect();
        paths.sort();
        let mut out = Vec::new();
        let mut total = 0;
        for path in paths {
            let Ok(text) = fs::read_to_string(&path) else {
                continue;
            };
            total += text.len();
            if total > 64 << 20 {
                break;
            }
            let name = path.file_name().map(|n| n.to_string_lossy().into_owned());
            out.push(LensFile {
                name: name.unwrap_or_default(),
                text,
            });
        }
        if !out.is_empty() {
            return out;
        }
    }
    Vec::new()
}

fn has_extension(name: &str, ext: &str) -> bool {
    Path::new(name)
        .extension()
        .is_some_and(|x| x.eq_ignore_ascii_case(ext))
}

#[cfg(test)]
mod tests {

    /// A camera's capitals are listed with the rest, and a file written
    /// again is told from itself.
    #[test]
    fn capitals_are_listed_and_changes_told() {
        let exts = either_case(&["jpg".into(), "DNG".into()]);
        assert_eq!(exts, ["jpg", "DNG", "JPG"]);
        let dir = std::env::temp_dir().join(format!("chitrakar-stamp-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("a.chitra");
        assert_eq!(stamp_of(&file), None);
        fs::write(&file, b"one").unwrap();
        let was = stamp_of(&file);
        assert!(was.is_some() && was == stamp_of(&file));
        fs::write(&file, b"longer").unwrap();
        assert_ne!(was, stamp_of(&file));
        fs::remove_dir_all(&dir).unwrap();
    }

    /// Bytes sent as bytes, and as the list of numbers Android's page sends
    /// them as; and nothing else taken for them.
    #[test]
    fn what_a_page_sends_is_read_either_way() {
        use tauri::ipc::InvokeBody;
        let raw = InvokeBody::Raw(vec![80, 75, 3, 4]);
        assert_eq!(sent(&raw).unwrap().as_ref(), [80, 75, 3, 4]);
        let listed = InvokeBody::Json(serde_json::json!([80, 75, 3, 255]));
        assert_eq!(sent(&listed).unwrap().as_ref(), [80, 75, 3, 255]);
        for not in [
            serde_json::json!([80, 256]),
            serde_json::json!([80, "75"]),
            serde_json::json!({ "path": "x" }),
        ] {
            assert!(sent(&InvokeBody::Json(not)).is_err());
        }
    }

    /// A file asked for by its path is called that, and one that has only an
    /// address, or that the system reads only by one, is called by it.
    #[test]
    fn an_opened_file_is_called_by_what_can_open_it() {
        let shared: tauri::Url = "content://com.android.providers/document/msf%3A12"
            .parse()
            .unwrap();
        assert_eq!(
            opened(&shared, false).unwrap(),
            "content://com.android.providers/document/msf%3A12"
        );
        if cfg!(unix) {
            let path: tauri::Url = "file:///tmp/a%20poster.chitra".parse().unwrap();
            assert_eq!(opened(&path, false).unwrap(), "/tmp/a poster.chitra");
            assert_eq!(
                opened(&path, true).unwrap(),
                "file:///tmp/a%20poster.chitra"
            );
        }
    }

    #[test]
    fn a_content_address_is_kept_as_it_came_and_a_path_is_a_path() {
        use std::str::FromStr;
        use tauri_plugin_fs::FilePath;
        let content = "content://com.android.providers.downloads.documents/document/msf%3A1000";
        let chosen_content = chosen(FilePath::from_str(content).unwrap()).unwrap();
        assert_eq!(chosen_content, content);
        assert!(is_address(&chosen_content));

        let path = chosen(FilePath::Path(PathBuf::from("/tmp/a b.png"))).unwrap();
        assert_eq!(path, "/tmp/a b.png");
        assert!(!is_address(&path));

        // A file: address is a path by another name.
        let file = chosen(FilePath::from_str("file:///tmp/a%20b.png").unwrap()).unwrap();
        assert_eq!(file, "/tmp/a b.png");
        assert!(!is_address(&file));

        // On iOS a file: address is kept, to be opened under its grant.
        let kept = chosen_on(
            FilePath::from_str("file:///var/mobile/a%20b.png").unwrap(),
            true,
        )
        .unwrap();
        assert_eq!(kept, "file:///var/mobile/a%20b.png");
        assert!(is_address_on(&kept, true));
        assert!(!is_address_on(&kept, false));
        assert!(!is_address_on("/var/mobile/a.png", true));

        // A drive letter is not a scheme.
        assert!(!is_address("C:\\Users\\me\\a.chitra"));
        assert!(!is_address("relative/a.png"));
    }

    use super::*;

    #[test]
    fn the_first_folder_with_lens_files_is_the_one_read() {
        let root = std::env::temp_dir().join(format!("chitrakar-lensfun-{}", std::process::id()));
        let (empty, kept, later) = (root.join("empty"), root.join("kept"), root.join("later"));
        for d in [&empty, &kept, &later] {
            fs::create_dir_all(d).unwrap();
        }
        fs::write(empty.join("notes.txt"), "not a database").unwrap();
        fs::write(kept.join("slr-canon.xml"), "<lensdatabase/>").unwrap();
        fs::write(kept.join("mil-canon.XML"), "<lensdatabase/>").unwrap();
        fs::write(later.join("slr-nikon.xml"), "<lensdatabase/>").unwrap();
        let got = lens_files_in(&[root.join("missing"), empty, kept, later]);
        let names: Vec<_> = got.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, ["mil-canon.XML", "slr-canon.xml"]);
        assert_eq!(got[0].text, "<lensdatabase/>");
        assert!(lens_files_in(&[root.join("missing")]).is_empty());
        let folders = lensfun_folders(Some(Path::new("/home/a")));
        assert_eq!(
            folders[0],
            Path::new("/home/a/.local/share/lensfun/updates/version_2")
        );
        assert!(folders.contains(&PathBuf::from("/usr/share/lensfun/version_2")));
        fs::remove_dir_all(root).unwrap();
    }

    fn png() -> Vec<Filter> {
        vec![Filter {
            name: "PNG image".into(),
            extensions: vec!["png".into()],
        }]
    }

    #[test]
    fn a_whole_write_replaces_the_file_and_leaves_nothing_beside_it() {
        let dir = std::env::temp_dir().join(format!("chitrakar-files-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("poster.chitra");
        fs::write(&path, b"what was there").unwrap();
        write_whole(&path, b"what is there now").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"what is there now");
        let left: Vec<_> = fs::read_dir(&dir).unwrap().collect();
        assert_eq!(left.len(), 1, "a part file was left behind: {left:?}");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_save_keeps_what_the_file_was() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("chitrakar-files-keep-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        // Private stays private.
        let private = dir.join("private.chitra");
        fs::write(&private, b"old").unwrap();
        fs::set_permissions(&private, fs::Permissions::from_mode(0o600)).unwrap();
        write_whole(&private, b"new").unwrap();
        assert_eq!(fs::read(&private).unwrap(), b"new");
        assert_eq!(
            fs::metadata(&private).unwrap().permissions().mode() & 0o777,
            0o600
        );
        // Read-only is refused, and left as it was.
        let fixed = dir.join("fixed.chitra");
        fs::write(&fixed, b"old").unwrap();
        fs::set_permissions(&fixed, fs::Permissions::from_mode(0o444)).unwrap();
        assert!(write_whole(&fixed, b"new").is_err());
        assert_eq!(fs::read(&fixed).unwrap(), b"old");
        // A link is written through to what it names.
        let real = dir.join("real.chitra");
        fs::write(&real, b"old").unwrap();
        let link = dir.join("link.chitra");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        write_whole(&link, b"new").unwrap();
        assert!(fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(fs::read(&real).unwrap(), b"new");
        // A hard link's other name sees the new contents too.
        let other = dir.join("other.chitra");
        fs::hard_link(&private, &other).unwrap();
        write_whole(&private, b"newer").unwrap();
        assert_eq!(fs::read(&other).unwrap(), b"newer");
        // And a name as long as a name may be can be saved under.
        let long = dir.join(format!("{}.chitra", "書".repeat(80)));
        write_whole(&long, b"long").unwrap();
        assert_eq!(fs::read(&long).unwrap(), b"long");
        fs::set_permissions(&fixed, fs::Permissions::from_mode(0o644)).unwrap();
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_write_that_cannot_land_leaves_the_old_file_alone() {
        let dir = std::env::temp_dir().join(format!("chitrakar-files-dir-{}", std::process::id()));
        fs::create_dir_all(dir.join("in-the-way")).unwrap();
        // A directory where the file would go: the rename cannot happen,
        // and the directory is still the directory afterwards.
        assert!(write_whole(&dir.join("in-the-way"), b"bytes").is_err());
        assert!(dir.join("in-the-way").is_dir());
        let left: Vec<_> = fs::read_dir(&dir).unwrap().collect();
        assert_eq!(left.len(), 1, "a part file was left behind: {left:?}");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn what_is_already_there_is_named_and_nothing_else() {
        let dir =
            std::env::temp_dir().join(format!("chitrakar-files-there-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let at = |name: &str| dir.join(name).to_string_lossy().into_owned();
        fs::write(at("poster@1x.png"), b"png").unwrap();
        fs::create_dir_all(at("poster@3x.png")).unwrap();
        let asked = [
            at("poster@1x.png"),
            at("poster@2x.png"),
            at("poster@3x.png"),
        ];
        // A folder in the way is in the way as much as a file is.
        assert_eq!(
            already_there(&asked),
            vec![at("poster@1x.png"), at("poster@3x.png")]
        );
        assert!(already_there(&[]).is_empty());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_name_given_its_ending_is_asked_about_when_it_is_taken() {
        let dir = std::env::temp_dir().join(format!("chitrakar-asking-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let (bare, full) = (dir.join("poster"), dir.join("poster.chitra"));
        assert!(!needs_asking(&bare, &full), "nothing there");
        fs::write(&full, b"work").unwrap();
        assert!(needs_asking(&bare, &full));
        // Answered by its whole name, the panel has asked.
        assert!(!needs_asking(&full, &full));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_path_survives_the_header() {
        // What `encodeURIComponent` makes of a path with spaces, accents
        // and a character outside the first plane in it.
        let encoded = "%2Fhome%2Fan%C3%A9%2FPosters%20%F0%9F%8E%A8%2Fsummer%20(2).chitra";
        assert_eq!(
            path_from_header(encoded).unwrap(),
            PathBuf::from("/home/ané/Posters 🎨/summer (2).chitra")
        );
        assert_eq!(
            path_from_header("C%3A%5CUsers%5Cme%5Ca.chitra").unwrap(),
            PathBuf::from("C:\\Users\\me\\a.chitra")
        );
        assert!(path_from_header("").is_err());
        assert!(path_from_header("%2").is_err());
        assert!(path_from_header("%zz").is_err());
        // Bytes that are not UTF-8 are not quietly some other name.
        assert!(path_from_header("%FF").is_err());
    }

    #[test]
    fn a_save_panel_offers_the_name_with_its_extension() {
        assert_eq!(offered_name("poster", &png()), "poster.png");
        assert_eq!(offered_name("poster.PNG", &png()), "poster.PNG");
        assert_eq!(offered_name("  ", &png()), "untitled.png");
        assert_eq!(offered_name("poster", &[]), "poster");
        // A dot in a name is not an extension of the right kind.
        assert_eq!(offered_name("v1.2", &png()), "v1.2.png");
    }

    #[test]
    fn a_name_typed_without_its_extension_gets_it_back() {
        assert_eq!(
            with_extension(PathBuf::from("/a/poster"), &png()),
            PathBuf::from("/a/poster.png")
        );
        assert_eq!(
            with_extension(PathBuf::from("/a/poster.Png"), &png()),
            PathBuf::from("/a/poster.Png")
        );
        let either = vec![Filter {
            name: "JPEG image".into(),
            extensions: vec!["jpg".into(), "jpeg".into()],
        }];
        assert_eq!(
            with_extension(PathBuf::from("/a/p.jpeg"), &either),
            PathBuf::from("/a/p.jpeg")
        );
        assert_eq!(
            with_extension(PathBuf::from("/a/p.png"), &either),
            PathBuf::from("/a/p.png.jpg")
        );
    }
}
