#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod dialogs;
mod native;
mod state;
mod textio;

use std::{
    borrow::Cow,
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

use base64::Engine as _;
use dialogs::SaveChoice;
use pulldown_cmark::{html, CodeBlockKind, CowStr, Event as MdEvent, Options, Parser, Tag, TagEnd};
use serde::Serialize;
use serde_json::{json, Value};
use state::{AppState, WindowGeom};
use tao::{
    dpi::{LogicalPosition, LogicalSize},
    event::{Event, WindowEvent},
    event_loop::{ControlFlow, EventLoopBuilder, EventLoopProxy},
    window::{Fullscreen, Window, WindowBuilder},
};
use textio::{DiskCheck, DiskState, Eol, Format};
use wry::{
    http::{header::CONTENT_TYPE, Request, Response, StatusCode},
    DragDropEvent, WebView, WebViewBuilder,
};

pub const APP_NAME: &str = "Gloomywriter";
const INDEX_HTML: &str = include_str!("ui/index.html");
const PREVIEW_CSS: &str = include_str!("ui/preview.css");
/// CodeMirror 6 bundle, built from ui-src/ (`npm install && npm run build`).
const EDITOR_JS: &str = include_str!("ui/editor.js");
/// How often the open file is checked for changes made by other programs.
const DISK_CHECK_INTERVAL: Duration = Duration::from_secs(2);

#[cfg(windows)]
const ORIGIN: &str = "http://app.localhost";
#[cfg(not(windows))]
const ORIGIN: &str = "app://localhost";

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Markdown,
    Html,
}

impl Mode {
    fn as_str(self) -> &'static str {
        match self {
            Mode::Markdown => "markdown",
            Mode::Html => "html",
        }
    }
    fn from_str(s: &str) -> Self {
        if s == "html" { Mode::Html } else { Mode::Markdown }
    }
    fn from_path(p: &Path) -> Self {
        match ext_lower(p).as_deref() {
            Some("html" | "htm" | "xhtml") => Mode::Html,
            _ => Mode::Markdown,
        }
    }
}

enum UserEvent {
    /// A message from the UI (or an internal one in the same JSON format).
    Ipc(String),
    /// Periodic timer: check the open file for outside changes.
    Tick,
}

struct Doc {
    /// Latest text known to Rust. The UI sends it along with every command that needs it
    /// (save, export, close, ...), not on every keystroke. The Markdown preview is rendered
    /// from a separate `md` field (embedded base64 data replaced by short markers), which
    /// is not stored here.
    text: String,
    path: Option<PathBuf>,
    dirty: bool,
    mode: Mode,
    /// Encoding, BOM and line endings to write back.
    format: Format,
    /// What is on disk as of our last read / write.
    disk: Option<DiskState>,
}

impl Doc {
    fn empty(mode: Mode) -> Self {
        Doc { text: String::new(), path: None, dirty: false, mode, format: Format::default(), disk: None }
    }
    fn name(&self) -> String {
        self.path
            .as_ref()
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "Untitled".into())
    }
    fn stem(&self) -> String {
        self.path
            .as_ref()
            .and_then(|p| p.file_stem())
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "Untitled".into())
    }
    fn dir(&self) -> Option<PathBuf> {
        self.path.as_ref().and_then(|p| p.parent()).map(Path::to_path_buf)
    }
}

struct App {
    window: Window,
    webview: WebView,
    proxy: EventLoopProxy<UserEvent>,
    doc: Doc,
    doc_dir: Arc<Mutex<Option<PathBuf>>>,
    state: AppState,
    startup: Option<PathBuf>,
    ui_ready: bool,
    last_title: String,
    /// A modal dialog is open (don't start another disk check meanwhile).
    busy: bool,
    missing_notified: bool,
}

fn main() -> wry::Result<()> {
    // Window class / Wayland app id, so the desktop entry (StartupWMClass) matches.
    // (Not tao's app_id: that makes GTK forward a second instance to the first and exit.)
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    gtk::glib::set_prgname(Some("gloomywriter"));

    let event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build();
    state::migrate_old_dirs();
    let state = AppState::load();

    let mut wb = WindowBuilder::new()
        .with_title(APP_NAME)
        .with_inner_size(LogicalSize::new(1200.0, 780.0))
        .with_min_inner_size(LogicalSize::new(520.0, 320.0));
    if let Some(g) = state.window {
        wb = wb.with_inner_size(LogicalSize::new(g.width.max(520.0), g.height.max(320.0)));
        if let (Some(x), Some(y)) = (g.x, g.y) {
            wb = wb.with_position(LogicalPosition::new(x, y));
        }
        wb = wb.with_maximized(g.maximized);
    }
    let window = wb.build(&event_loop).expect("failed to create window");

    let doc_dir: Arc<Mutex<Option<PathBuf>>> = Arc::new(Mutex::new(None));
    let proto_dir = doc_dir.clone();
    let index: &'static str = Box::leak(
        INDEX_HTML
            .replace("/*__PREVIEW_CSS__*/", PREVIEW_CSS)
            .replacen("/*__EDITOR_JS__*/", EDITOR_JS, 1)
            .into_boxed_str(),
    );

    let ipc_proxy = event_loop.create_proxy();
    let drop_proxy = event_loop.create_proxy();

    let builder = WebViewBuilder::new()
        .with_custom_protocol("app".into(), move |_id, req| serve(&req, index, &proto_dir))
        .with_url(format!("{ORIGIN}/"))
        .with_ipc_handler(move |req: Request<String>| {
            // Only accept messages coming from our own UI page.
            if req.uri().to_string().starts_with(ORIGIN) {
                let _ = ipc_proxy.send_event(UserEvent::Ipc(req.into_body()));
            }
        })
        .with_drag_drop_handler({
            // While image files are dragged over the window the caret follows the pointer,
            // showing where they will be inserted.
            let dragging_images = std::cell::Cell::new(false);
            move |e| {
                let send = |msg: Value| {
                    let _ = drop_proxy.send_event(UserEvent::Ipc(msg.to_string()));
                };
                match e {
                    DragDropEvent::Enter { paths, position: (x, y) } => {
                        dragging_images.set(paths.iter().any(|p| is_image(p)));
                        if dragging_images.get() {
                            send(json!({ "t": "dragOverRaw", "x": x, "y": y }));
                        }
                    }
                    DragDropEvent::Over { position: (x, y) } if dragging_images.get() => {
                        send(json!({ "t": "dragOverRaw", "x": x, "y": y }));
                    }
                    DragDropEvent::Drop { paths, position: (x, y) } => {
                        dragging_images.set(false);
                        // Images are inserted where they are dropped; any other file is opened.
                        let images: Vec<_> = paths.iter().filter(|p| is_image(p)).map(|p| p.to_string_lossy()).collect();
                        if !images.is_empty() {
                            send(json!({ "t": "droppedImagesRaw", "paths": images, "x": x, "y": y }));
                        } else if let Some(p) = paths.first() {
                            send(json!({ "t": "droppedRaw", "path": p.to_string_lossy() }));
                        }
                    }
                    DragDropEvent::Leave => dragging_images.set(false),
                    _ => {}
                }
                true // never let the webview navigate to a dropped file
            }
        })
        .with_navigation_handler(|url| url.starts_with(ORIGIN) || url.starts_with("about:"));

    #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "ios", target_os = "android")))]
    linux_tuning::before_build();

    #[cfg(any(target_os = "windows", target_os = "macos", target_os = "ios", target_os = "android"))]
    let webview = builder.build(&window)?;
    #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "ios", target_os = "android")))]
    let webview = {
        use tao::platform::unix::WindowExtUnix;
        use wry::WebViewBuilderExtUnix;
        let wv = builder.build_gtk(window.default_vbox().expect("no gtk vbox"))?;
        linux_tuning::after_build(&wv);
        wv
    };

    // Periodic check for changes made to the open file by other programs.
    let tick_proxy = event_loop.create_proxy();
    std::thread::spawn(move || loop {
        std::thread::sleep(DISK_CHECK_INTERVAL);
        if tick_proxy.send_event(UserEvent::Tick).is_err() {
            break;
        }
    });

    let mut app = App {
        window,
        webview,
        proxy: event_loop.create_proxy(),
        doc: Doc::empty(Mode::Markdown),
        doc_dir,
        state,
        startup: std::env::args_os().nth(1).map(PathBuf::from),
        ui_ready: false,
        last_title: String::new(),
        busy: false,
        missing_notified: false,
    };
    app.update_title();

    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait;
        let exit = match event {
            Event::WindowEvent { event: WindowEvent::CloseRequested, .. } => {
                // Ask the UI for the latest text first; it answers with {"t":"close"}.
                !app.ui_ready || app.webview.evaluate_script("App.requestClose()").is_err()
            }
            Event::WindowEvent { event: WindowEvent::Focused(true), .. } | Event::UserEvent(UserEvent::Tick) => {
                app.check_disk();
                false
            }
            Event::UserEvent(UserEvent::Ipc(msg)) => app.handle(&msg),
            _ => false,
        };
        if exit {
            app.on_exit();
            *control_flow = ControlFlow::Exit;
        }
    });
}

impl App {
    /// Returns true when the application should exit.
    fn handle(&mut self, msg: &str) -> bool {
        let Ok(mut v) = serde_json::from_str::<Value>(msg) else { return false };
        // Commands that need the document carry its current text: move it out of the
        // message instead of copying it (it can be many MB with embedded images).
        if let Some(Value::String(t)) = v.get_mut("text").map(Value::take) {
            self.doc.text = t;
        }
        let s = |k: &str| v[k].as_str().unwrap_or("").to_owned();
        // Text to render for the Markdown preview, if the message asks for a render.
        let md = v["md"].as_str();
        match v["t"].as_str().unwrap_or("") {
            "ready" => {
                self.ui_ready = true;
                self.js("prefs", json!({ "restore": self.state.restore_last }));
                self.send_recent();
                self.startup_document();
            }
            "dirty" => {
                self.doc.dirty = true;
                self.update_title();
            }
            "edit" => {
                self.doc.dirty = true;
                self.update_title();
                if let Some(md) = md {
                    self.send_preview(md);
                }
            }
            "render" => {
                if let Some(md) = md {
                    self.send_preview(md);
                }
            }
            // Periodic copy of unsaved work for crash recovery.
            "snapshot" => {
                if self.doc.dirty {
                    state::write_recovery(self.doc.path.as_deref(), self.doc.mode.as_str(), &self.doc.text);
                }
            }
            "mode" => {
                self.doc.mode = Mode::from_str(&s("mode"));
                self.send_status();
                if let Some(md) = md {
                    self.send_preview(md);
                }
            }
            "setFormat" => {
                if let Some(f) = v["encoding"].as_str().and_then(|l| self.doc.format.with_encoding_label(l)) {
                    self.doc.format = f;
                }
                if let Some(e) = v["eol"].as_str().and_then(Eol::from_label) {
                    self.doc.format.eol = e;
                }
                self.doc.dirty = true;
                self.send_status();
                self.update_title();
            }
            "new" => {
                if self.confirm_discard() {
                    self.doc = Doc::empty(self.doc.mode);
                    self.set_doc_dir();
                    self.send_load(false);
                }
            }
            "open" => {
                if self.confirm_discard() {
                    let picked = dialogs::pick_file(
                        &self.window,
                        "Open",
                        &[
                            ("Markdown / HTML", &["md", "markdown", "mdown", "txt", "html", "htm"]),
                            ("Markdown", &["md", "markdown", "mdown"]),
                            ("HTML", &["html", "htm"]),
                            ("All files", &["*"]),
                        ],
                    );
                    if let Some(p) = picked {
                        self.open_path(p);
                    }
                }
            }
            // From the drop handler: let the UI attach the current text, then open.
            "droppedRaw" => self.js("dropped", s("path")),
            // From the drop handler: image files dropped at (x, y) in the window. The UI
            // attaches the current text (an untitled document may have to be saved first).
            "dragOverRaw" => self.js("dragOver", json!({ "x": v["x"], "y": v["y"] })),
            "droppedImagesRaw" => self.js("droppedImages", json!({ "paths": v["paths"], "x": v["x"], "y": v["y"] })),
            "dropImages" => {
                let paths: Vec<PathBuf> = v["paths"]
                    .as_array()
                    .map(|a| a.iter().filter_map(|p| p.as_str()).map(PathBuf::from).collect())
                    .unwrap_or_default();
                let links: Vec<String> = paths.iter().filter_map(|p| self.link_dropped_image(p)).collect();
                if !links.is_empty() {
                    self.js("insertImages", json!({ "paths": links, "x": v["x"], "y": v["y"] }));
                }
            }
            "openPath" => {
                let p = PathBuf::from(s("path"));
                if self.confirm_discard() {
                    self.open_path(p);
                }
            }
            "save" => {
                // Autosave sends {"quiet": true}: no toast, never shows dialogs.
                self.save_doc(false, v["quiet"].as_bool().unwrap_or(false));
            }
            "saveAs" => {
                self.save(true);
            }
            "exportHtml" => self.export_html(),
            "exportPdf" => self.export_pdf(),
            "pdfDone" => {
                if v["ok"].as_bool().unwrap_or(false) {
                    self.toast(&format!("Exported {}", s("path")));
                } else {
                    self.error(&format!("Could not export PDF:\n\n{}", s("error")));
                }
            }
            "pasteImage" => match base64::engine::general_purpose::STANDARD.decode(s("data")) {
                Ok(bytes) => self.paste_image(&bytes, &s("ext")),
                Err(_) => self.toast("Could not read the pasted image"),
            },
            "pasteImageNative" => match native::clipboard_image_png() {
                Some(png) => self.paste_image(&png, "png"),
                None => self.toast("The clipboard contains no image"),
            },
            "setRestore" => {
                self.state.restore_last = v["on"].as_bool().unwrap_or(true);
                self.state.save();
            }
            "clearRecent" => {
                self.state.recent.clear();
                self.state.save();
                self.send_recent();
            }
            "openUrl" => open_external(&s("url")),
            "fullscreen" => {
                let fs = self.window.fullscreen().is_some();
                self.window.set_fullscreen((!fs).then_some(Fullscreen::Borderless(None)));
            }
            "close" => return self.confirm_discard(),
            _ => {}
        }
        false
    }

    // ------------------------------------------------------------ UI plumbing

    /// Call `App.<func>(<arg as JSON>)` in the UI. The script is built in one buffer, so a
    /// large argument (document text, rendered HTML) is serialized once and not copied again.
    fn js(&self, func: &str, arg: impl Serialize) {
        let mut buf = Vec::with_capacity(64);
        buf.extend_from_slice(b"App.");
        buf.extend_from_slice(func.as_bytes());
        buf.push(b'(');
        if serde_json::to_writer(&mut buf, &arg).is_err() {
            return;
        }
        buf.push(b')');
        // serde_json only writes valid UTF-8.
        if let Ok(script) = String::from_utf8(buf) {
            let _ = self.webview.evaluate_script(&script);
        }
    }

    /// Sends the document to the editor. The UI asks for a preview render itself once the
    /// text is loaded (with embedded data folded), so none is sent from here.
    fn send_load(&mut self, keep_view: bool) {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Load<'a> {
            text: &'a str,
            mode: &'static str,
            name: String,
            dirty: bool,
            keep_view: bool,
        }
        self.js(
            "load",
            Load {
                text: &self.doc.text,
                mode: self.doc.mode.as_str(),
                name: self.doc.name(),
                dirty: self.doc.dirty,
                keep_view,
            },
        );
        self.send_status();
        self.update_title();
    }

    fn send_status(&self) {
        self.js(
            "status",
            json!({
                "name": self.doc.name(),
                "dirty": self.doc.dirty,
                "mode": self.doc.mode.as_str(),
                "path": self.doc.path.as_ref().map(|p| p.to_string_lossy()),
                "encoding": self.doc.format.label(),
                "eol": self.doc.format.eol.label(),
            }),
        );
    }

    fn send_recent(&self) {
        let list: Vec<Value> = self
            .state
            .recent
            .iter()
            .map(|p| {
                json!({
                    "path": p.to_string_lossy(),
                    "name": p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
                    "dir": p.parent().map(|d| d.to_string_lossy().into_owned()).unwrap_or_default(),
                    "exists": p.is_file(),
                })
            })
            .collect();
        self.js("recent", Value::Array(list));
    }

    fn send_preview(&self, md: &str) {
        if self.doc.mode == Mode::Markdown {
            self.js("preview", render_markdown(md));
        }
    }

    fn toast(&self, msg: &str) {
        self.js("toast", msg);
    }

    fn error(&self, msg: &str) {
        dialogs::error(&self.window, msg);
    }

    fn choose(&mut self, warning: bool, message: &str, detail: &str, buttons: &[&str], default: usize) -> Option<usize> {
        self.busy = true;
        let r = dialogs::choose(&self.window, warning, message, detail, buttons, default);
        self.busy = false;
        r
    }

    fn update_title(&mut self) {
        let t = format!("{}{} — {APP_NAME}", if self.doc.dirty { "● " } else { "" }, self.doc.name());
        if t != self.last_title {
            self.window.set_title(&t);
            self.last_title = t;
        }
    }

    fn set_doc_dir(&self) {
        *self.doc_dir.lock().unwrap() = self.doc.dir();
    }

    /// Move `p` to the top of the recent list. Saving the same file again (e.g. autosave)
    /// changes nothing, so the state file isn't rewritten and the list isn't re-sent.
    fn remember(&mut self, p: &Path) {
        if self.state.add_recent(p) {
            self.state.save();
            self.send_recent();
        }
    }

    // ------------------------------------------------------------ startup / exit

    /// Command-line file, else unsaved work from a crashed session, else the last file.
    fn startup_document(&mut self) {
        if let Some(p) = self.startup.take() {
            return self.open_path(p);
        }
        for (file, rec) in state::orphaned_recoveries() {
            let name = rec
                .path
                .as_ref()
                .and_then(|p| p.file_name())
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "Untitled".into());
            let choice = self.choose(
                true,
                &format!("Recover unsaved changes to \"{name}\"?"),
                &format!(
                    "{APP_NAME} was closed unexpectedly {} with unsaved changes.",
                    state::age_label(rec.time)
                ),
                &["Recover", "Discard"],
                0,
            );
            let _ = fs::remove_file(&file);
            if choice == Some(0) {
                self.recover(rec);
                return;
            }
        }
        if self.state.restore_last {
            if let Some(last) = self.state.last.clone().filter(|p| p.is_file()) {
                return self.open_path(last);
            }
        }
        self.send_load(false);
    }

    fn recover(&mut self, rec: state::Recovery) {
        // Keep the original file's encoding / line endings and its disk state, so a later
        // outside change is still noticed.
        let (format, disk) = match rec.path.as_ref().and_then(|p| fs::read(p).ok().map(|b| (p, b))) {
            Some((p, bytes)) => (textio::decode(&bytes).format, Some(DiskState::of(p, &bytes))),
            None => (Format::default(), None),
        };
        self.doc = Doc {
            text: rec.text,
            path: rec.path,
            dirty: true,
            mode: Mode::from_str(&rec.mode),
            format,
            disk,
        };
        state::write_recovery(self.doc.path.as_deref(), self.doc.mode.as_str(), &self.doc.text);
        self.set_doc_dir();
        self.send_load(false);
        self.toast("Recovered unsaved changes — save to keep them");
    }

    fn on_exit(&mut self) {
        let scale = self.window.scale_factor();
        let maximized = self.window.is_maximized();
        let size: LogicalSize<f64> = self.window.inner_size().to_logical(scale);
        let pos: Option<LogicalPosition<i32>> = self.window.outer_position().ok().map(|p| p.to_logical(scale));
        let prev = self.state.window;
        self.state.window = Some(if maximized {
            // Keep the restored size from before; just remember the maximized state.
            WindowGeom { maximized: true, ..prev.unwrap_or(WindowGeom { width: 1200.0, height: 780.0, x: None, y: None, maximized: true }) }
        } else {
            WindowGeom { width: size.width, height: size.height, x: pos.map(|p| p.x), y: pos.map(|p| p.y), maximized: false }
        });
        if let Some(p) = &self.doc.path {
            self.state.last = Some(p.clone());
        }
        self.state.save();
        // Reaching exit means the user saved or chose to discard.
        state::clear_recovery();
    }

    // ------------------------------------------------------------ open / save

    fn open_path(&mut self, path: PathBuf) {
        match fs::read(&path) {
            Ok(bytes) => {
                let d = textio::decode(&bytes);
                let path = fs::canonicalize(&path).unwrap_or(path);
                state::clear_recovery();
                self.doc = Doc {
                    text: d.text,
                    disk: Some(DiskState::of(&path, &bytes)),
                    mode: Mode::from_path(&path),
                    path: Some(path.clone()),
                    dirty: false,
                    format: d.format,
                };
                self.missing_notified = false;
                self.set_doc_dir();
                self.send_load(false);
                self.remember(&path);
                if d.lossy {
                    self.choose(
                        true,
                        &format!("\"{}\" contains bytes that are not valid {}.", self.doc.name(), d.format.encoding.name()),
                        "They are shown as \u{FFFD} and would be saved that way. \
                         If the text looks wrong, close the file without saving.",
                        &["OK"],
                        0,
                    );
                }
            }
            Err(e) => {
                if e.kind() == std::io::ErrorKind::NotFound {
                    self.state.recent.retain(|p| *p != path);
                    self.state.save();
                    self.send_recent();
                }
                self.error(&format!("Could not open file:\n{}\n\n{e}", path.display()));
            }
        }
    }

    /// Re-read the file after another program changed it.
    fn reload_from_disk(&mut self) {
        let Some(path) = self.doc.path.clone() else { return };
        let Ok(bytes) = fs::read(&path) else { return };
        let d = textio::decode(&bytes);
        self.doc.text = d.text;
        self.doc.format = d.format;
        self.doc.disk = Some(DiskState::of(&path, &bytes));
        self.doc.dirty = false;
        state::clear_recovery();
        self.send_load(true);
    }

    /// Notice outside changes to the open file (on focus and every few seconds).
    fn check_disk(&mut self) {
        if !self.ui_ready || self.busy {
            return;
        }
        let (Some(path), Some(disk)) = (self.doc.path.clone(), self.doc.disk.as_mut()) else { return };
        match textio::check(&path, disk) {
            DiskCheck::Unchanged => self.missing_notified = false,
            DiskCheck::Missing => {
                if !self.missing_notified {
                    self.missing_notified = true;
                    self.toast(&format!("\"{}\" was moved or deleted — save to write it again", self.doc.name()));
                }
            }
            DiskCheck::Changed if !self.doc.dirty => {
                self.reload_from_disk();
                self.toast(&format!("Reloaded \"{}\" — it was changed by another program", self.doc.name()));
            }
            DiskCheck::Changed => {
                let choice = self.choose(
                    true,
                    &format!("\"{}\" was changed by another program.", self.doc.name()),
                    "Reload it and lose your unsaved changes, or keep your version? \
                     Keeping your version replaces the other changes when you save.",
                    &["Keep My Version", "Reload"],
                    0,
                );
                if choice == Some(1) {
                    self.reload_from_disk();
                } else if let Ok(bytes) = fs::read(&path) {
                    // Accept the new disk state as known, so we don't ask again.
                    self.doc.disk = Some(DiskState::of(&path, &bytes));
                }
            }
        }
    }

    /// Returns true if it is OK to discard the current document.
    fn confirm_discard(&mut self) -> bool {
        if !self.doc.dirty {
            return true;
        }
        self.busy = true;
        let choice = dialogs::confirm_save(&self.window, &self.doc.name());
        self.busy = false;
        match choice {
            SaveChoice::Save => self.save(false),
            SaveChoice::Discard => {
                state::clear_recovery();
                true
            }
            SaveChoice::Cancel => false,
        }
    }

    fn save(&mut self, save_as: bool) -> bool {
        self.save_doc(save_as, false)
    }

    /// Returns true when the document was written. `quiet` (autosave): no toast and no
    /// dialogs; anything that needs a decision skips the save instead.
    fn save_doc(&mut self, save_as: bool, quiet: bool) -> bool {
        let same_file = !save_as && self.doc.path.is_some();
        let target = if same_file {
            self.doc.path.clone()
        } else {
            if quiet {
                return false;
            }
            let stem = self.doc.stem();
            let md: dialogs::Filter = ("Markdown", &["md", "markdown"]);
            let html: dialogs::Filter = ("HTML", &["html", "htm"]);
            let all: dialogs::Filter = ("All files", &["*"]);
            let (name, filters) = match self.doc.mode {
                Mode::Markdown => (format!("{stem}.md"), [md, html, all]),
                Mode::Html => (format!("{stem}.html"), [html, md, all]),
            };
            let dir = self.doc.dir();
            self.busy = true;
            let p = dialogs::save_file(&self.window, "Save As", &name, dir.as_deref(), &filters);
            self.busy = false;
            p
        };
        let Some(path) = target else { return false };

        // Never silently overwrite changes made by another program.
        if same_file {
            if let Some(disk) = self.doc.disk.as_mut() {
                if let DiskCheck::Changed = textio::check(&path, disk) {
                    if quiet {
                        self.toast("Autosave skipped: the file was changed by another program");
                        return false;
                    }
                    let choice = self.choose(
                        true,
                        &format!("\"{}\" was changed by another program since it was opened.", self.doc.name()),
                        "Overwrite it with your version?",
                        &["Overwrite", "Cancel"],
                        1,
                    );
                    if choice != Some(0) {
                        return false;
                    }
                }
            }
        }

        // Keep the file's encoding; offer UTF-8 if some characters can't be represented.
        let bytes = match textio::encode(&self.doc.text, &self.doc.format) {
            Ok(b) => b,
            Err(n) => {
                if quiet {
                    self.toast(&format!("Autosave skipped: {n} character(s) can't be saved as {}", self.doc.format.encoding.name()));
                    return false;
                }
                let choice = self.choose(
                    true,
                    &format!("{n} character(s) can't be saved as {}.", self.doc.format.encoding.name()),
                    "Save the file as UTF-8 instead? Otherwise nothing is written.",
                    &["Save as UTF-8", "Cancel"],
                    0,
                );
                if choice != Some(0) {
                    return false;
                }
                self.doc.format = Format { encoding: encoding_rs::UTF_8, bom: false, eol: self.doc.format.eol };
                match textio::encode(&self.doc.text, &self.doc.format) {
                    Ok(b) => b,
                    Err(_) => return false,
                }
            }
        };

        match textio::atomic_write(&path, &bytes) {
            Ok(()) => {
                let path = fs::canonicalize(&path).unwrap_or(path);
                self.doc.disk = Some(DiskState::of(&path, &bytes));
                self.doc.path = Some(path.clone());
                self.doc.dirty = false;
                self.missing_notified = false;
                state::clear_recovery();
                self.set_doc_dir();
                self.send_status();
                self.update_title();
                self.remember(&path);
                if !quiet {
                    self.toast("Saved");
                }
                true
            }
            Err(e) => {
                if quiet {
                    self.toast(&format!("Autosave failed: {e}"));
                } else {
                    self.error(&format!("Could not save file:\n{}\n\n{e}\n\nThe file on disk was not changed.", path.display()));
                }
                false
            }
        }
    }

    // ------------------------------------------------------------ export

    fn ask_export_path(&mut self, title: &str, ext: &str, filter: dialogs::Filter) -> Option<PathBuf> {
        let dir = self.doc.dir();
        self.busy = true;
        let p = dialogs::save_file(
            &self.window,
            title,
            &format!("{}.{ext}", self.doc.stem()),
            dir.as_deref(),
            &[filter, ("All files", &["*"])],
        );
        self.busy = false;
        p
    }

    fn export_html(&mut self) {
        let Some(path) = self.ask_export_path("Export HTML", "html", ("HTML", &["html", "htm"])) else { return };
        let bytes = match self.doc.mode {
            // HTML documents keep their own encoding (their <meta charset> refers to it).
            Mode::Html => textio::encode(&self.doc.text, &self.doc.format).unwrap_or_else(|_| self.doc.text.clone().into_bytes()),
            Mode::Markdown => full_document(&self.doc.stem(), &render_markdown(&self.doc.text)).into_bytes(),
        };
        match textio::atomic_write(&path, &bytes) {
            Ok(()) => self.toast(&format!("Exported {}", path.display())),
            Err(e) => self.error(&format!("Could not export:\n{}\n\n{e}", path.display())),
        }
    }

    fn export_pdf(&mut self) {
        let Some(path) = self.ask_export_path("Export PDF", "pdf", ("PDF", &["pdf"])) else { return };
        let html = match self.doc.mode {
            Mode::Html => self.doc.text.clone(),
            Mode::Markdown => full_document(&self.doc.stem(), &render_markdown(&self.doc.text)),
        };
        let base_dir = self.doc.dir().or_else(|| std::env::current_dir().ok()).unwrap_or_default();
        let base = format!("{}/", native::file_uri(&base_dir).trim_end_matches('/'));
        self.toast("Exporting PDF…");
        let proxy = self.proxy.clone();
        let shown = path.display().to_string();
        native::export_pdf(
            &self.webview,
            &html,
            &base,
            &path,
            Box::new(move |r| {
                let msg = match r {
                    Ok(()) => json!({ "t": "pdfDone", "ok": true, "path": shown }),
                    Err(e) => json!({ "t": "pdfDone", "ok": false, "error": e }),
                };
                let _ = proxy.send_event(UserEvent::Ipc(msg.to_string()));
            }),
        );
    }

    // ------------------------------------------------------------ pasted images

    fn paste_image(&mut self, bytes: &[u8], ext: &str) {
        let ext = match ext.to_ascii_lowercase().as_str() {
            e @ ("png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp") => e.to_owned(),
            _ => "png".to_owned(),
        };
        let stem = self.doc.stem();
        if let Some(path) = self.store_image(bytes, &stem, &ext) {
            self.js("insertImage", json!({ "path": path }));
        }
    }

    /// Relative link for a dropped image file. Images already inside the document's folder
    /// are linked where they are; others are copied into "images/" next to the document.
    fn link_dropped_image(&mut self, src: &Path) -> Option<String> {
        if self.doc.path.is_none() && !self.ensure_saved_for_images() {
            return None;
        }
        let dir = self.doc.dir()?;
        if let (Ok(src_abs), Ok(dir_abs)) = (src.canonicalize(), dir.canonicalize()) {
            if let Ok(rel) = src_abs.strip_prefix(&dir_abs) {
                let parts: Vec<_> = rel.components().map(|c| c.as_os_str().to_string_lossy()).collect();
                return Some(parts.join("/"));
            }
        }
        let bytes = match fs::read(src) {
            Ok(b) => b,
            Err(e) => {
                self.error(&format!("Could not read {}:\n\n{e}", src.display()));
                return None;
            }
        };
        let stem = src.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        let ext = ext_lower(src).unwrap_or_else(|| "png".into());
        self.store_image(&bytes, &stem, &ext)
    }

    /// Untitled documents have no folder for images yet: offer to save first.
    fn ensure_saved_for_images(&mut self) -> bool {
        let choice = self.choose(
            false,
            "Save the document first?",
            "Inserted images are stored in an \"images\" folder next to the document.",
            &["Save…", "Cancel"],
            0,
        );
        choice == Some(0) && self.save(true)
    }

    /// Save image data as "images/<stem>-N.<ext>" next to the document; returns the
    /// relative path to link to.
    fn store_image(&mut self, bytes: &[u8], stem: &str, ext: &str) -> Option<String> {
        if self.doc.path.is_none() && !self.ensure_saved_for_images() {
            return None;
        }
        let dir = self.doc.dir()?;
        let img_dir = dir.join("images");
        if let Err(e) = fs::create_dir_all(&img_dir) {
            self.error(&format!("Could not create {}:\n\n{e}", img_dir.display()));
            return None;
        }
        let stem: String = stem
            .chars()
            .map(|c| if c.is_alphanumeric() || c == '-' || c == '_' { c } else { '-' })
            .collect();
        let stem = if stem.is_empty() { "image".to_owned() } else { stem };
        let name = (1..)
            .map(|n| format!("{stem}-{n}.{ext}"))
            .find(|n| !img_dir.join(n).exists())
            .unwrap();
        match textio::atomic_write(&img_dir.join(&name), bytes) {
            Ok(()) => Some(format!("images/{name}")),
            Err(e) => {
                self.error(&format!("Could not save the image:\n\n{e}"));
                None
            }
        }
    }
}

fn is_image(p: &Path) -> bool {
    matches!(
        ext_lower(p).as_deref(),
        Some("png" | "jpg" | "jpeg" | "gif" | "webp" | "avif" | "svg" | "bmp" | "ico")
    )
}

/// WebKitGTK tuning. The defaults are sized for a full web browser.
#[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "ios", target_os = "android")))]
mod linux_tuning {
    use webkit2gtk::{
        CacheModel, InputMethodContextExt, MemoryPressureSettings, SettingsExt, WebContextExt,
        WebViewExt, WebsiteDataManager,
    };
    use wry::WebViewExtUnix;

    /// Must run before the web process is spawned.
    ///
    /// Without a limit WebKit sizes its caches and garbage collection for the whole machine
    /// and lets old preview documents / JS garbage pile up. The thresholds sit above the
    /// normal working set (~250 MB): a limit at or below it (tried earlier: 256 MB with a
    /// 128 MB strict threshold) kept WebKit purging continuously and made the UI stutter.
    pub fn before_build() {
        let mut mps = MemoryPressureSettings::new();
        mps.set_memory_limit(512); // MB
        // Order matters: WebKit requires conservative < strict at every step, and the
        // default strict threshold is 0.5, so raise strict first.
        mps.set_strict_threshold(0.75); //      > 384 MB: purge aggressively
        mps.set_conservative_threshold(0.5); // > 256 MB: drop caches, collect garbage
        WebsiteDataManager::set_memory_pressure_settings(&mut mps);
    }

    pub fn after_build(webview: &wry::WebView) {
        let wv = webview.webview();
        if let Some(ctx) = wv.context() {
            // Single-document viewer: smallest in-memory caches, no page cache.
            ctx.set_cache_model(CacheModel::DocumentViewer);
        }
        if let Some(s) = WebViewExt::settings(&wv) {
            s.set_enable_page_cache(false);
            s.set_enable_back_forward_navigation_gestures(false);
        }
        // wry turns IME preedit off, so text being composed (Japanese, Chinese, Korean, ...)
        // only appeared after it was committed with Enter. Show it inline as it is typed.
        if let Some(im) = wv.input_method_context() {
            im.set_enable_preedit(true);
        }
    }
}

fn render_markdown(src: &str) -> String {
    let opts = Options::ENABLE_TABLES
        | Options::ENABLE_FOOTNOTES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_HEADING_ATTRIBUTES
        | Options::ENABLE_MATH;
    let mut out = String::with_capacity(src.len() + src.len() / 2);
    // TeX math: `$...$`, `$$...$$` and ```math fenced blocks become MathML.
    let mut in_math_block: Option<String> = None;
    let events = Parser::new_ext(src, opts).filter_map(|ev| match ev {
        MdEvent::InlineMath(tex) => Some(MdEvent::InlineHtml(tex_to_html(&tex, false).into())),
        MdEvent::DisplayMath(tex) => Some(MdEvent::InlineHtml(tex_to_html(&tex, true).into())),
        MdEvent::Start(Tag::CodeBlock(CodeBlockKind::Fenced(ref lang))) if is_math_lang(lang) => {
            in_math_block = Some(String::new());
            None
        }
        MdEvent::Text(ref t) if in_math_block.is_some() => {
            in_math_block.as_mut().unwrap().push_str(t);
            None
        }
        MdEvent::End(TagEnd::CodeBlock) if in_math_block.is_some() => {
            let tex = in_math_block.take().unwrap();
            Some(MdEvent::Html(format!("<p>{}</p>\n", tex_to_html(&tex, true)).into()))
        }
        ev => Some(ev),
    });
    html::push_html(&mut out, apply_image_attrs(events.collect()).into_iter());
    out
}

/// `![alt](src){width=300 height=50%}`: a `{...}` right after an image sets its size.
/// The image is rendered as usual and the size added as an inline style. A brace group
/// that isn't a valid size list is left alone as text.
fn apply_image_attrs(events: Vec<MdEvent>) -> Vec<MdEvent> {
    let mut out = Vec::with_capacity(events.len());
    let mut it = events.into_iter().peekable();
    while let Some(ev) = it.next() {
        if !matches!(ev, MdEvent::Start(Tag::Image { .. })) {
            out.push(ev);
            continue;
        }
        let mut image = vec![ev];
        let mut depth = 1;
        for ev in it.by_ref() {
            match ev {
                MdEvent::Start(_) => depth += 1,
                MdEvent::End(_) => depth -= 1,
                _ => {}
            }
            image.push(ev);
            if depth == 0 {
                break;
            }
        }
        // The parser may split text into several events: join those that follow the image.
        let mut text = String::new();
        while let Some(MdEvent::Text(t)) = it.peek() {
            text.push_str(t);
            it.next();
        }
        let parsed = text.strip_prefix('{').and_then(|r| {
            let (inside, rest) = r.split_once('}')?;
            Some((image_style(inside)?, rest))
        });
        match parsed {
            Some((style, rest)) => {
                let mut tag = String::new();
                html::push_html(&mut tag, image.into_iter());
                let tag = match tag.strip_suffix(" />") {
                    Some(t) => format!("{t} style=\"{style}\" />"),
                    None => tag,
                };
                out.push(MdEvent::InlineHtml(tag.into()));
                if !rest.is_empty() {
                    out.push(MdEvent::Text(rest.to_string().into()));
                }
            }
            None => {
                out.extend(image);
                if !text.is_empty() {
                    out.push(MdEvent::Text(text.into()));
                }
            }
        }
    }
    out
}

/// "width=300 height=50%" -> "width:300px;height:50%". None if anything is not understood.
fn image_style(attrs: &str) -> Option<String> {
    let mut style = String::new();
    let mut any = false;
    for item in attrs.split_whitespace() {
        let (key, val) = item.split_once('=')?;
        let key = match key {
            "width" | "w" => "width",
            "height" | "h" => "height",
            _ => return None,
        };
        let val = val.trim_matches(|c| c == '"' || c == '\'');
        let num_end = val.find(|c: char| !(c.is_ascii_digit() || c == '.')).unwrap_or(val.len());
        let (num, unit) = val.split_at(num_end);
        if num.is_empty() || num.parse::<f64>().is_err() {
            return None;
        }
        let unit = match unit {
            "" => "px",
            "px" | "%" | "em" | "rem" | "vw" | "vh" => unit,
            _ => return None,
        };
        style.push_str(&format!("{key}:{num}{unit};"));
        any = true;
    }
    any.then_some(style)
}

fn is_math_lang(lang: &CowStr) -> bool {
    matches!(lang.split_whitespace().next(), Some("math" | "latex" | "tex" | "katex"))
}

/// One TeX formula as MathML. Errors show the source in red, with the message as tooltip,
/// so a half-typed formula doesn't make the preview jump around.
fn tex_to_html(tex: &str, block: bool) -> String {
    use math_core::{LatexToMathML, MathCoreConfig, MathDisplay};
    use std::sync::LazyLock;
    static CONV: LazyLock<LatexToMathML> = LazyLock::new(|| {
        let cfg = MathCoreConfig { ignore_unknown_commands: true, ..Default::default() };
        LatexToMathML::new(cfg, Vec::new()).expect("no macros")
    });
    let display = if block { MathDisplay::Block } else { MathDisplay::Inline };
    match CONV.convert_with_local_state(tex.trim(), display) {
        Ok(r) => r.mathml,
        Err(e) => format!(
            "<code class=\"math-error\" title=\"{}\">{}</code>",
            escape_html(&e.to_string()),
            escape_html(tex)
        ),
    }
}

fn full_document(title: &str, body: &str) -> String {
    format!(
        "<!DOCTYPE html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n\
         <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n\
         <title>{}</title>\n<style>\n{PREVIEW_CSS}\n</style>\n</head>\n\
         <body class=\"markdown-body\">\n{body}</body>\n</html>\n",
        escape_html(title)
    )
}

fn escape_html(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

fn open_external(url: &str) {
    if !(url.starts_with("https://") || url.starts_with("http://") || url.starts_with("mailto:")) {
        return;
    }
    #[cfg(windows)]
    let cmd = std::process::Command::new("rundll32").args(["url.dll,FileProtocolHandler", url]).spawn();
    #[cfg(target_os = "macos")]
    let cmd = std::process::Command::new("open").arg(url).spawn();
    #[cfg(not(any(windows, target_os = "macos")))]
    let cmd = std::process::Command::new("xdg-open").arg(url).spawn();
    let _ = cmd;
}

/// Custom protocol: `/` serves the UI, `/doc/<rel>` serves files next to the open document
/// (so relative images / stylesheets work in the preview).
fn serve(
    req: &Request<Vec<u8>>,
    index: &'static str,
    doc_dir: &Mutex<Option<PathBuf>>,
) -> Response<Cow<'static, [u8]>> {
    let path = req.uri().path();
    if path == "/" || path == "/index.html" {
        return respond(StatusCode::OK, "text/html; charset=utf-8", Cow::Borrowed(index.as_bytes()));
    }
    if let Some(rel) = path.strip_prefix("/doc/") {
        let dir = doc_dir.lock().unwrap().clone();
        if let Some(dir) = dir {
            let file = dir.join(percent_decode(rel));
            if let Ok(bytes) = fs::read(&file) {
                // Pages served from the document's folder (e.g. an HTML document that
                // embeds itself or a sibling page in an <iframe>) would otherwise share the
                // app's origin and could reach the app window. Run them sandboxed, like
                // the preview itself. (Ignored for images, stylesheets, fonts, ...)
                return Response::builder()
                    .status(StatusCode::OK)
                    .header(CONTENT_TYPE, mime_for(&file))
                    .header("Content-Security-Policy", "sandbox allow-scripts allow-modals allow-forms")
                    .body(Cow::Owned(bytes))
                    .unwrap();
            }
        }
    }
    respond(StatusCode::NOT_FOUND, "text/plain", Cow::Borrowed(b"Not found"))
}

fn respond(status: StatusCode, mime: &str, body: Cow<'static, [u8]>) -> Response<Cow<'static, [u8]>> {
    Response::builder()
        .status(status)
        .header(CONTENT_TYPE, mime)
        .body(body)
        .unwrap()
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() && b[i + 1].is_ascii_hexdigit() && b[i + 2].is_ascii_hexdigit() {
            out.push(u8::from_str_radix(&s[i + 1..i + 3], 16).unwrap());
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn ext_lower(p: &Path) -> Option<String> {
    p.extension().map(|e| e.to_string_lossy().to_ascii_lowercase())
}

fn mime_for(p: &Path) -> &'static str {
    match ext_lower(p).as_deref() {
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("avif") => "image/avif",
        Some("svg") => "image/svg+xml",
        Some("ico") => "image/x-icon",
        Some("bmp") => "image/bmp",
        Some("css") => "text/css",
        Some("js" | "mjs") => "text/javascript",
        Some("json") => "application/json",
        Some("html" | "htm") => "text/html; charset=utf-8",
        Some("md" | "txt") => "text/plain; charset=utf-8",
        Some("woff") => "font/woff",
        Some("woff2") => "font/woff2",
        Some("ttf") => "font/ttf",
        Some("otf") => "font/otf",
        Some("mp4") => "video/mp4",
        Some("webm") => "video/webm",
        Some("mp3") => "audio/mpeg",
        Some("ogg") => "audio/ogg",
        Some("wav") => "audio/wav",
        Some("pdf") => "application/pdf",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode() {
        assert_eq!(percent_decode("a%20b.png"), "a b.png");
        assert_eq!(percent_decode("%E7%94%BB%E5%83%8F.png"), "画像.png");
        assert_eq!(percent_decode("bad%2"), "bad%2");
        assert_eq!(percent_decode("x%"), "x%");
    }

    #[test]
    fn markdown() {
        let h = render_markdown("# Hi\n\n- [x] done\n\n|a|b|\n|-|-|\n|1|2|\n");
        assert!(h.contains("<h1>Hi</h1>"));
        assert!(h.contains("checkbox"));
        assert!(h.contains("<table>"));
    }

    /// The UI sends embedded data as markers like "gwb1a2b3c4dz7z"; they must come out
    /// unchanged, wherever they appear, so the preview can put the data back.
    #[test]
    fn blob_markers_survive_rendering() {
        let m = "gwb1a2b3c4dz7z";
        let h = render_markdown(&format!("![x]({m})\n\n<img src=\"{m}\">\n\n`{m}`\n\n[l]({m})\n"));
        assert_eq!(h.matches(m).count(), 4, "{h}");
    }

    #[test]
    fn math() {
        let h = render_markdown("Inline $x^2$ and\n\n$$\\frac{a}{b}$$\n\n```math\n\\sqrt{2}\n```\n\nCost $5 and $10.\n");
        assert_eq!(h.matches("<math").count(), 3, "{h}");
        assert!(h.contains("display=\"block\""), "{h}");
        assert!(h.contains("Cost $5 and $10."), "{h}");
        let e = render_markdown("$\\frac{a}$");
        assert!(e.contains("math-error"), "{e}");
    }

    #[test]
    fn image_size() {
        let h = render_markdown("![a cat](cat.png \"T\"){width=300} after\n");
        assert!(h.contains("<img src=\"cat.png\" alt=\"a cat\" title=\"T\" style=\"width:300px;\" />"), "{h}");
        assert!(h.contains(" after"), "{h}");
        let h = render_markdown("![x](a.png){width=50% h=\"10em\"}\n");
        assert!(h.contains("style=\"width:50%;height:10em;\""), "{h}");
        // Not a size list: left as text, image untouched.
        let h = render_markdown("![x](a.png){foo}\n");
        assert!(h.contains("<img src=\"a.png\" alt=\"x\" />{foo}"), "{h}");
        let h = render_markdown("![x](a.png){width=3;color:red}\n");
        assert!(!h.contains("style="), "{h}");
    }

    #[test]
    fn modes() {
        assert!(Mode::from_path(Path::new("a.HTML")) == Mode::Html);
        assert!(Mode::from_path(Path::new("a.md")) == Mode::Markdown);
    }
}
