//! Native dialogs.
//!
//! Linux/BSD: GTK dialogs run on the main thread (the thread tao initialised GTK on).
//! rfd's GTK backend spawns its own GTK thread, which aborts when GTK is already
//! running on the main thread, so it is not used there.
//! Windows/macOS: rfd.

use std::path::{Path, PathBuf};
use tao::window::Window;

pub type Filter<'a> = (&'a str, &'a [&'a str]);

pub enum SaveChoice {
    Save,
    Discard,
    Cancel,
}

/// Index of the chosen button, or None when the dialog was closed / cancelled.
/// `buttons[default]` is the default (Enter). At most 3 buttons.
pub fn choose(win: &Window, warning: bool, message: &str, detail: &str, buttons: &[&str], default: usize) -> Option<usize> {
    imp::choose(win, warning, message, detail, buttons, default)
}

#[cfg(not(any(target_os = "windows", target_os = "macos")))]
mod imp {
    use super::*;
    use gtk::prelude::*;
    use gtk::{
        ButtonsType, DialogFlags, FileChooserAction, FileChooserDialog, FileFilter, MessageDialog,
        MessageType, ResponseType,
    };
    use tao::platform::unix::WindowExtUnix;

    fn add_filters(d: &FileChooserDialog, filters: &[Filter]) {
        for (name, exts) in filters {
            let f = FileFilter::new();
            f.set_name(Some(name));
            for e in *exts {
                if *e == "*" {
                    f.add_pattern("*");
                } else {
                    f.add_pattern(&format!("*.{e}"));
                    f.add_pattern(&format!("*.{}", e.to_ascii_uppercase()));
                }
            }
            d.add_filter(f);
        }
    }

    fn run_chooser(d: FileChooserDialog) -> Option<PathBuf> {
        let res = d.run();
        let path = if res == ResponseType::Accept { d.filename() } else { None };
        unsafe { d.destroy() };
        path
    }

    pub fn pick_file(win: &Window, title: &str, filters: &[Filter]) -> Option<PathBuf> {
        let d = FileChooserDialog::with_buttons(
            Some(title),
            Some(win.gtk_window()),
            FileChooserAction::Open,
            &[("_Cancel", ResponseType::Cancel), ("_Open", ResponseType::Accept)],
        );
        d.set_default_response(ResponseType::Accept);
        add_filters(&d, filters);
        run_chooser(d)
    }

    pub fn save_file(
        win: &Window,
        title: &str,
        name: &str,
        dir: Option<&Path>,
        filters: &[Filter],
    ) -> Option<PathBuf> {
        let d = FileChooserDialog::with_buttons(
            Some(title),
            Some(win.gtk_window()),
            FileChooserAction::Save,
            &[("_Cancel", ResponseType::Cancel), ("_Save", ResponseType::Accept)],
        );
        d.set_default_response(ResponseType::Accept);
        d.set_do_overwrite_confirmation(true);
        if let Some(dir) = dir {
            d.set_current_folder(dir);
        }
        d.set_current_name(name);
        add_filters(&d, filters);
        run_chooser(d)
    }

    pub fn confirm_save(win: &Window, doc_name: &str) -> SaveChoice {
        let d = MessageDialog::new(
            Some(win.gtk_window()),
            DialogFlags::MODAL | DialogFlags::DESTROY_WITH_PARENT,
            MessageType::Warning,
            ButtonsType::None,
            &format!("Save changes to \"{doc_name}\"?"),
        );
        d.set_secondary_text(Some("Your changes will be lost if you don't save them."));
        d.add_buttons(&[
            ("Do_n't Save", ResponseType::Reject),
            ("_Cancel", ResponseType::Cancel),
            ("_Save", ResponseType::Accept),
        ]);
        d.set_default_response(ResponseType::Accept);
        let res = d.run();
        unsafe { d.destroy() };
        match res {
            ResponseType::Accept => SaveChoice::Save,
            ResponseType::Reject => SaveChoice::Discard,
            _ => SaveChoice::Cancel,
        }
    }

    pub fn error(win: &Window, msg: &str) {
        let d = MessageDialog::new(
            Some(win.gtk_window()),
            DialogFlags::MODAL | DialogFlags::DESTROY_WITH_PARENT,
            MessageType::Error,
            ButtonsType::Ok,
            msg,
        );
        d.run();
        unsafe { d.destroy() };
    }

    pub fn choose(win: &Window, warning: bool, message: &str, detail: &str, buttons: &[&str], default: usize) -> Option<usize> {
        let d = MessageDialog::new(
            Some(win.gtk_window()),
            DialogFlags::MODAL | DialogFlags::DESTROY_WITH_PARENT,
            if warning { MessageType::Warning } else { MessageType::Question },
            ButtonsType::None,
            message,
        );
        if !detail.is_empty() {
            d.set_secondary_text(Some(detail));
        }
        for (i, b) in buttons.iter().enumerate() {
            d.add_button(b, ResponseType::Other(i as u16));
        }
        d.set_default_response(ResponseType::Other(default as u16));
        let res = d.run();
        unsafe { d.destroy() };
        match res {
            ResponseType::Other(i) if (i as usize) < buttons.len() => Some(i as usize),
            _ => None,
        }
    }
}

#[cfg(any(target_os = "windows", target_os = "macos"))]
mod imp {
    use super::*;
    use rfd::{FileDialog, MessageButtons, MessageDialog, MessageDialogResult, MessageLevel};

    fn with_filters(mut d: FileDialog, filters: &[Filter]) -> FileDialog {
        for (name, exts) in filters {
            d = d.add_filter(*name, *exts);
        }
        d
    }

    pub fn pick_file(win: &Window, title: &str, filters: &[Filter]) -> Option<PathBuf> {
        with_filters(FileDialog::new().set_title(title).set_parent(win), filters).pick_file()
    }

    pub fn save_file(
        win: &Window,
        title: &str,
        name: &str,
        dir: Option<&Path>,
        filters: &[Filter],
    ) -> Option<PathBuf> {
        let mut d = FileDialog::new().set_title(title).set_file_name(name).set_parent(win);
        if let Some(dir) = dir {
            d = d.set_directory(dir);
        }
        with_filters(d, filters).save_file()
    }

    pub fn confirm_save(win: &Window, doc_name: &str) -> SaveChoice {
        let res = MessageDialog::new()
            .set_level(MessageLevel::Warning)
            .set_title(crate::APP_NAME)
            .set_description(format!("Save changes to \"{doc_name}\"?"))
            .set_buttons(MessageButtons::YesNoCancelCustom(
                "Save".into(),
                "Don't Save".into(),
                "Cancel".into(),
            ))
            .set_parent(win)
            .show();
        match res {
            MessageDialogResult::Yes => SaveChoice::Save,
            MessageDialogResult::No => SaveChoice::Discard,
            MessageDialogResult::Custom(s) if s == "Save" => SaveChoice::Save,
            MessageDialogResult::Custom(s) if s == "Don't Save" => SaveChoice::Discard,
            _ => SaveChoice::Cancel,
        }
    }

    pub fn choose(win: &Window, warning: bool, message: &str, detail: &str, buttons: &[&str], _default: usize) -> Option<usize> {
        let desc = if detail.is_empty() { message.to_owned() } else { format!("{message}\n\n{detail}") };
        let b: Vec<String> = buttons.iter().map(|s| s.to_string()).collect();
        let kind = match b.len() {
            1 => MessageButtons::OkCustom(b[0].clone()),
            2 => MessageButtons::OkCancelCustom(b[0].clone(), b[1].clone()),
            _ => MessageButtons::YesNoCancelCustom(b[0].clone(), b[1].clone(), b[2].clone()),
        };
        let res = MessageDialog::new()
            .set_level(if warning { MessageLevel::Warning } else { MessageLevel::Info })
            .set_title(crate::APP_NAME)
            .set_description(desc)
            .set_buttons(kind)
            .set_parent(win)
            .show();
        match res {
            MessageDialogResult::Custom(s) => b.iter().position(|x| *x == s),
            MessageDialogResult::Ok | MessageDialogResult::Yes => Some(0),
            MessageDialogResult::No => Some(1),
            _ => None,
        }
    }

    pub fn error(win: &Window, msg: &str) {
        MessageDialog::new()
            .set_level(MessageLevel::Error)
            .set_title(crate::APP_NAME)
            .set_description(msg)
            .set_buttons(MessageButtons::Ok)
            .set_parent(win)
            .show();
    }
}

pub use imp::*;
