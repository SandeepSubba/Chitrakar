//! Tauri 2 shell. The entry point is a library so the same code drives the
//! desktop binary (main.rs) and the iOS/Android app hosts.
//!
//! For the MVP the engine runs as WASM inside the webview (see docs/PLAN.md
//! §1), so the shell stays thin: window, menus, file dialogs, and native
//! filesystem access. The `engine_version` command exists to prove the
//! shell↔core link end-to-end.

use chitrakar_engine::{ColorMode, Session};

mod files;
mod gpu;
mod onnx;
mod opening;
mod subject;
mod system_fonts;

/// Ask the system for the subject of a photograph.
///
/// Apple platforms ship the model Photos uses to lift a subject off its
/// background, and it knows things no amount of reasoning about colour
/// can reach — that a white shirt in front of a white curtain is still a
/// shirt. Where there is nothing to ask, the answer is an empty reply
/// rather than an error, and the app falls back to the engine's own
/// pick, which is what every other platform does.
///
/// The picture goes over as bytes and the matte comes back as a PNG: a
/// silhouette is a few tens of kilobytes encoded and a couple of
/// megabytes raw, and it has to cross from the shell into the webview,
/// where that is the difference between instant and a visible pause.
///
/// Away from the window's own thread: a model thinks for seconds, and the
/// window stood still for them.
#[tauri::command]
async fn subject_matte(png: tauri::ipc::Request<'_>) -> Result<tauri::ipc::Response, String> {
    let page = files::sent(png.body())?;
    match subject::matte(&page)? {
        // Encoded here rather than in the webview so the bytes never
        // cross as bytes.
        Some((bytes, width, height)) => {
            let rgba: Vec<u8> = bytes.iter().flat_map(|&v| [v, v, v, 255]).collect();
            let png = chitrakar_codecs::encode_png(width, height, &rgba)
                .map_err(|e| format!("the matte could not be encoded: {e}"))?;
            Ok(tauri::ipc::Response::new(png))
        }
        // Nothing here to ask. Not a failure: the caller falls back to
        // the engine's own pick, which is what every other platform
        // does.
        None => Ok(tauri::ipc::Response::new(Vec::new())),
    }
}

/// Ask, in the system's own panel, which file to open. `None` is the
/// panel cancelled. Async so the panel waits on a worker rather than on
/// the thread that draws the window, which is what a blocking panel on
/// the main thread would deadlock.
#[tauri::command]
async fn choose_to_open(
    app: tauri::AppHandle,
    title: String,
    filters: Vec<files::Filter>,
) -> Result<Option<String>, String> {
    use tauri_plugin_dialog::DialogExt;
    let mut panel = app.dialog().file().set_title(title);
    for f in &filters {
        let exts = files::either_case(&f.extensions);
        let exts: Vec<&str> = exts.iter().map(String::as_str).collect();
        panel = panel.add_filter(&f.name, &exts);
    }
    match panel.blocking_pick_file() {
        Some(chosen) => files::chosen(chosen).map(Some),
        None => Ok(None),
    }
}

/// Ask where to write a file, offering `name` in `beside`'s folder when
/// there is one — Save As starts where the document already lives.
#[tauri::command]
async fn choose_to_save(
    app: tauri::AppHandle,
    title: String,
    name: String,
    beside: Option<String>,
    filters: Vec<files::Filter>,
) -> Result<Option<String>, String> {
    use tauri_plugin_dialog::{DialogExt, MessageDialogButtons};
    loop {
        let mut panel = app
            .dialog()
            .file()
            .set_title(title.clone())
            .set_file_name(files::offered_name(&name, &filters));
        if let Some(dir) = beside
            .as_deref()
            .and_then(|b| std::path::Path::new(b).parent())
        {
            if dir.is_dir() {
                panel = panel.set_directory(dir);
            }
        }
        for f in &filters {
            let exts: Vec<&str> = f.extensions.iter().map(String::as_str).collect();
            panel = panel.add_filter(&f.name, &exts);
        }
        let chosen = match panel.blocking_save_file() {
            // An address has the name the person gave it in the system's
            // own panel, and no extension to put right.
            Some(tauri_plugin_dialog::FilePath::Url(u))
                if u.scheme() != "file" || cfg!(target_os = "ios") =>
            {
                return Ok(Some(u.to_string()));
            }
            Some(chosen) => chosen.into_path().map_err(|e| e.to_string())?,
            None => return Ok(None),
        };
        let path = files::with_extension(chosen.clone(), &filters);
        // The panel asked about the name as it was typed. Given the
        // ending it lacked it may be another file's, which nobody has
        // been asked about: "poster" went over poster.chitra unasked.
        if files::needs_asking(&chosen, &path) {
            let called = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let replace = app
                .dialog()
                .message(format!(
                    "\u{201c}{called}\u{201d} is already there. Replace it?"
                ))
                .title(title.clone())
                .buttons(MessageDialogButtons::OkCancelCustom(
                    "Replace".to_string(),
                    "Choose another name".to_string(),
                ))
                .blocking_show();
            if !replace {
                continue;
            }
        }
        return files::path_to_string(path).map(Some);
    }
}

/// Ask for a folder, for an export that is more than one file: a panel
/// per file is not a thing anybody wants to answer twelve times.
#[cfg(desktop)]
#[tauri::command]
async fn choose_folder(app: tauri::AppHandle, title: String) -> Result<Option<String>, String> {
    use tauri_plugin_dialog::DialogExt;
    match app.dialog().file().set_title(title).blocking_pick_folder() {
        Some(chosen) => {
            files::path_to_string(chosen.into_path().map_err(|e| e.to_string())?).map(Some)
        }
        None => Ok(None),
    }
}

/// A phone has no folder to pick, only files a picker hands over one at
/// a time: a many-file export says so, rather than asking a question the
/// system has no panel for.
#[cfg(mobile)]
#[tauri::command]
async fn choose_folder(_app: tauri::AppHandle, _title: String) -> Result<Option<String>, String> {
    Err("this device has no folders to choose: export one file at a time".into())
}

/// A file's bytes, as bytes: a document is megabytes, and a JSON array
/// of numbers is several times that.
#[tauri::command]
async fn read_path(app: tauri::AppHandle, path: String) -> Result<tauri::ipc::Response, String> {
    let bytes = if files::is_address(&path) {
        use std::io::Read;
        use tauri_plugin_fs::FsExt;
        let mut how = tauri_plugin_fs::OpenOptions::new();
        how.read(true);
        let mut bytes = Vec::new();
        app.fs()
            .open(
                path.parse::<tauri_plugin_fs::FilePath>()
                    .map_err(|e| e.to_string())?,
                how,
            )
            .and_then(|mut f| f.read_to_end(&mut bytes))
            .map(|_| bytes)
    } else {
        std::fs::read(&path)
    };
    bytes
        .map(tauri::ipc::Response::new)
        .map_err(|e| format!("{path}: {e}"))
}

/// Write the bytes in the body to the path in the `path` header, whole
/// or not at all.
#[tauri::command]
async fn write_path(app: tauri::AppHandle, request: tauri::ipc::Request<'_>) -> Result<(), String> {
    let bytes = files::sent(request.body())?;
    let header = request
        .headers()
        .get("path")
        .and_then(|h| h.to_str().ok())
        .ok_or("no path was given")?;
    let path = files::path_from_header(header)?;
    // An address is written through the system, which has no file
    // beside it to write first: it is written in place.
    if let Some(address) = path.to_str().filter(|p| files::is_address(p)) {
        use std::io::Write;
        use tauri_plugin_fs::FsExt;
        let mut how = tauri_plugin_fs::OpenOptions::new();
        how.write(true).truncate(true).create(true);
        let file: tauri_plugin_fs::FilePath = address
            .parse()
            .map_err(|e: std::convert::Infallible| e.to_string())?;
        return app
            .fs()
            .open(file, how)
            .and_then(|mut f| f.write_all(&bytes).and_then(|()| f.sync_all()))
            .map_err(|e| format!("{address}: {e}"));
    }
    files::write_whole(&path, &bytes).map_err(|e| format!("{}: {e}", path.display()))
}

/// A path joined onto a folder, for the files of a many-file export.
/// Done here rather than in the webview, which does not know whether
/// the separator is a slash.
#[tauri::command]
fn join_path(folder: String, name: String) -> Result<String, String> {
    let name = std::path::Path::new(&name)
        .file_name()
        .ok_or("no file name was given")?
        .to_os_string();
    files::path_to_string(std::path::Path::new(&folder).join(name))
}

/// What tells a file from itself changed since: when it was last written, and
/// how long it is. None for one that is not there, or has only an address.
#[tauri::command]
async fn stamp_of(path: String) -> Option<String> {
    files::stamp_of(std::path::Path::new(&path))
}

/// Which of these paths something is already at, so an export of
/// several files into a folder can ask before writing over them.
#[tauri::command]
async fn already_there(paths: Vec<String>) -> Vec<String> {
    files::already_there(&paths)
}

/// The files the system has asked the app to open and nobody has opened
/// yet. The page asks once it can open them, and again each time the
/// shell says more have come.
#[tauri::command]
fn opened_files(waiting: tauri::State<'_, opening::Waiting>) -> Vec<String> {
    waiting.take()
}

/// lensfun's lens database where this system keeps one, for raw files
/// that carry no lens corrections of their own (a Canon's). Read on a
/// thread of its own: it is some megabytes.
#[tauri::command]
async fn system_lens_profiles() -> Vec<files::LensFile> {
    let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
    files::lens_files_in(&files::lensfun_folders(home.as_deref()))
}

/// Smoke-test command: create an engine session natively and report on it.
/// Replaced by real native-engine plumbing if/when a platform needs the
/// native render path.
#[tauri::command]
fn engine_version() -> String {
    let session = Session::new(1, 1, ColorMode::Rgb);
    format!(
        "chitrakar-engine ok, empty document has {} node(s)",
        session.document().node_count()
    )
}

/// macOS: the app is started bare and told which files afterwards, and
/// told again for every file opened while it runs.
#[cfg(any(target_os = "macos", target_os = "ios", target_os = "android"))]
fn opened_while_running(app: &tauri::AppHandle, event: tauri::RunEvent) {
    use tauri::{Emitter, Manager};
    let tauri::RunEvent::Opened { urls } = event else {
        return;
    };
    let files: Vec<String> = urls
        .iter()
        .filter_map(|u| files::opened(u, files::KEEP_FILE_ADDRESSES))
        .collect();
    if !files.is_empty() {
        app.state::<opening::Waiting>().add(files);
        // A nudge, not the files: the page takes them from the queue,
        // so a file that came before the page was there to hear about it
        // is opened all the same, and only once.
        let _ = app.emit("chitrakar://opened", ());
    }
}

/// Windows and Linux: a file double-clicked while the app runs started a
/// second copy, which hands its command line over here and goes. The
/// window comes forward, as a Mac app's does, and the files join the
/// queue the page takes from.
#[cfg(any(windows, target_os = "linux"))]
fn second_copy(app: &tauri::AppHandle, args: Vec<String>, cwd: String) {
    use tauri::{Emitter, Manager};
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
    }
    let files = opening::files_in_args(
        args.into_iter().map(std::ffi::OsString::from),
        std::path::Path::new(&cwd),
    );
    if !files.is_empty() {
        app.state::<opening::Waiting>().add(files);
        let _ = app.emit("chitrakar://opened", ());
    }
}

/// Everywhere else the files came on the command line, at the start.
#[cfg(not(any(target_os = "macos", target_os = "ios", target_os = "android")))]
fn opened_while_running(_app: &tauri::AppHandle, _event: tauri::RunEvent) {}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let builder = tauri::Builder::default();
    // First, as the plugin asks: a second copy should go before it has
    // set anything else up.
    #[cfg(any(windows, target_os = "linux"))]
    let builder = builder.plugin(tauri_plugin_single_instance::init(second_copy));
    builder
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_fs::init())
        .invoke_handler(tauri::generate_handler![
            engine_version,
            subject_matte,
            choose_to_open,
            choose_to_save,
            choose_folder,
            read_path,
            write_path,
            join_path,
            already_there,
            stamp_of,
            opened_files,
            system_lens_profiles,
            system_fonts::system_fonts,
            system_fonts::read_system_font,
            gpu::gpu_start,
            gpu::gpu_sync,
            gpu::gpu_picture,
            gpu::gpu_font,
            gpu::gpu_frame
        ])
        .manage(opening::Waiting::default())
        .manage(gpu::Gpu::default())
        .setup(|app| {
            // Windows and Linux: a file double-clicked starts the app with
            // its path on the command line.
            use tauri::Manager;
            let cwd = std::env::current_dir().unwrap_or_default();
            let files = opening::files_in_args(std::env::args_os(), &cwd);
            app.state::<opening::Waiting>().add(files);
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("error while building Chitrakar")
        .run(opened_while_running);
}
