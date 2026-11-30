//! Platform features: PDF export and reading an image from the clipboard.
//! Implemented with GTK / WebKitGTK on Linux; other platforms report "not supported".

use std::path::Path;

pub type Done = Box<dyn Fn(Result<(), String>)>;

/// `file:///…` URI for a local path (percent-encoded).
pub fn file_uri(p: &Path) -> String {
    let s = p.to_string_lossy().replace('\\', "/");
    let mut out = String::from("file://");
    if !s.starts_with('/') {
        out.push('/');
    }
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"/-_.~:".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

#[cfg(not(any(target_os = "windows", target_os = "macos")))]
mod imp {
    use super::*;
    use std::{
        cell::{Cell, RefCell},
        path::PathBuf,
        rc::Rc,
        time::Duration,
    };
    use webkit2gtk::{
        HardwareAccelerationPolicy, LoadEvent, PrintOperation, PrintOperationExt, Settings, SettingsExt, WebView,
        WebViewExt,
    };
    use wry::WebViewExtUnix;

    /// Render `html` in a hidden WebView and print it to `out` as an A4 PDF, without a
    /// print dialog. `done` is called exactly once.
    ///
    /// The WebView is never put into a window: printing only needs the loaded page, and a
    /// widget in a GtkOffscreenWindow makes WebKit request an OpenGL context, which that
    /// backend can't provide (GDK then aborts the process). GPU compositing is also off.
    ///
    /// It uses the main view's WebContext, so no second network process is started (and left
    /// running); its own Settings object keeps the main view's settings untouched.
    pub fn export_pdf(main: &wry::WebView, html: &str, base_uri: &str, out: &Path, done: Done) {
        let view = match main.webview().context() {
            Some(ctx) => WebView::with_context(&ctx),
            None => WebView::new(),
        };
        let settings = Settings::new();
        settings.set_hardware_acceleration_policy(HardwareAccelerationPolicy::Never);
        settings.set_enable_webgl(false);
        view.set_settings(&settings);

        let out: PathBuf = out.to_path_buf();
        let _ = std::fs::remove_file(&out); // so we can tell that a new file was written
        let uri = file_uri(&out);
        let done: Rc<Done> = Rc::new(done);
        let reported = Rc::new(Cell::new(false));
        let started = Rc::new(Cell::new(false));

        // Never wait forever (e.g. a page that keeps loading).
        let timeout: Rc<RefCell<Option<gtk::glib::SourceId>>> = Rc::default();

        // Holding the view in this closure keeps it alive until printing is over.
        let finish = {
            let view = RefCell::new(Some(view.clone()));
            let done = done.clone();
            let reported = reported.clone();
            let timeout = timeout.clone();
            Rc::new(move |r: Result<(), String>| {
                if reported.replace(true) {
                    return;
                }
                if let Some(id) = timeout.borrow_mut().take() {
                    id.remove();
                }
                done(r);
                // Release the view (and its web process) right away.
                if let Some(v) = view.borrow_mut().take() {
                    v.stop_loading();
                    v.try_close();
                }
            })
        };
        {
            let f = finish.clone();
            let t = timeout.clone();
            *timeout.borrow_mut() = Some(gtk::glib::timeout_add_local_once(Duration::from_secs(60), move || {
                t.borrow_mut().take(); // the source is finished; don't remove it again
                f(Err("Timed out while rendering the document.".into()))
            }));
        }

        view.connect_load_changed(move |v, ev| {
            if ev != LoadEvent::Finished || started.replace(true) {
                return;
            }
            let op = PrintOperation::new(v);
            let settings = gtk::PrintSettings::new();
            // GTK's PDF "printer"; its name is translated, so look it up in GTK's catalog.
            settings.set_printer(&gtk::glib::dgettext(Some("gtk30"), "Print to File"));
            settings.set(gtk::PRINT_SETTINGS_OUTPUT_FILE_FORMAT, Some("pdf"));
            settings.set(gtk::PRINT_SETTINGS_OUTPUT_URI, Some(&uri));
            op.set_print_settings(&settings);

            let page = gtk::PageSetup::new();
            page.set_paper_size(&gtk::PaperSize::new(Some(gtk::PAPER_NAME_A4)));
            for (set, mm) in [
                (gtk::PageSetup::set_top_margin as fn(&gtk::PageSetup, f64, gtk::Unit), 15.0),
                (gtk::PageSetup::set_bottom_margin, 15.0),
                (gtk::PageSetup::set_left_margin, 15.0),
                (gtk::PageSetup::set_right_margin, 15.0),
            ] {
                set(&page, mm, gtk::Unit::Mm);
            }
            op.set_page_setup(&page);

            let f = finish.clone();
            op.connect_failed(move |_, e| f(Err(e.to_string())));
            let f = finish.clone();
            let out = out.clone();
            op.connect_finished(move |_| {
                // The file backend may still be flushing; give it a moment before checking.
                let f = f.clone();
                let out = out.clone();
                gtk::glib::timeout_add_local_once(Duration::from_millis(400), move || {
                    if out.exists() {
                        f(Ok(()));
                    } else {
                        f(Err("The PDF file was not written.".into()));
                    }
                });
            });
            op.print();
        });
        view.load_html(html, Some(base_uri));
    }

    /// PNG bytes of an image on the system clipboard (e.g. a screenshot), if any.
    pub fn clipboard_image_png() -> Option<Vec<u8>> {
        let cb = gtk::Clipboard::get(&gtk::gdk::SELECTION_CLIPBOARD);
        let pb = cb.wait_for_image()?;
        pb.save_to_bufferv("png", &[]).ok()
    }
}

#[cfg(any(target_os = "windows", target_os = "macos"))]
mod imp {
    use super::*;

    pub fn export_pdf(_main: &wry::WebView, _html: &str, _base_uri: &str, _out: &Path, done: Done) {
        done(Err("PDF export is only available on Linux. Use Print and choose \"Save as PDF\".".into()));
    }

    pub fn clipboard_image_png() -> Option<Vec<u8>> {
        None
    }
}

pub use imp::*;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uris() {
        assert_eq!(file_uri(Path::new("/a b/画.pdf")), "file:///a%20b/%E7%94%BB.pdf");
        assert_eq!(file_uri(Path::new("C:\\x\\y.pdf")), "file:///C:/x/y.pdf");
    }
}
