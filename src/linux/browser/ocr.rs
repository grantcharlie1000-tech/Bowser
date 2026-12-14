//! Text extraction is user initiated. Pixels and results stay in memory.
use super::*;
use std::{
    io::Write,
    process::{Command, Stdio},
};

const TESSERACT: &str = "/usr/bin/tesseract";
const MAX_PIXELS: i64 = 16_000_000;
const MAX_TEXT: usize = 64 * 1024;

fn valid_language(code: &str) -> bool {
    !code.is_empty()
        && code.len() <= 32
        && code.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
        && !matches!(code, "osd" | "equ")
}

fn languages() -> Vec<String> {
    let Ok(output) = Command::new(TESSERACT).arg("--list-langs").output() else {
        return vec![];
    };
    if !output.status.success() {
        return vec![];
    }
    let mut codes: Vec<_> = String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter(|code| valid_language(code))
        .take(256)
        .map(str::to_owned)
        .collect();
    codes.sort_unstable();
    codes.dedup();
    codes
}

fn recognize(png: Vec<u8>, language: &str) -> Result<String, String> {
    if !valid_language(language) {
        return Err("Choose an installed OCR language.".into());
    }
    let mut child = Command::new("/usr/bin/timeout")
        .args([
            "-k", "1s", "20s", TESSERACT, "stdin", "stdout", "-l", language, "--psm", "11",
        ])
        .env("OMP_THREAD_LIMIT", "2")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("Could not start OCR: {e}"))?;
    let sent = child.stdin.take().unwrap().write_all(&png);
    let result = child.wait_with_output().map_err(|e| e.to_string())?;
    if result.status.code() == Some(124) {
        return Err("OCR timed out. Try a smaller window.".into());
    }
    if !result.status.success() || sent.is_err() {
        return Err("OCR failed. Check Tesseract and the selected language pack.".into());
    }
    let text = String::from_utf8_lossy(&result.stdout);
    let text = text.trim();
    if text.is_empty() {
        return Err("No text found. Try zooming in.".into());
    }
    if text.len() > MAX_TEXT {
        return Err("Too much text. Try a smaller window.".into());
    }
    Ok(text.to_owned())
}

impl Browser {
    fn ocr_language(&self, codes: &[String]) -> String {
        std::fs::read_to_string(self.shared.profile.root().join("ocr-language.txt"))
            .ok()
            .filter(|s| codes.contains(s))
            .or_else(|| {
                codes
                    .iter()
                    .find(|c| c.as_str() == "eng")
                    .or_else(|| codes.first())
                    .cloned()
            })
            .unwrap_or_default()
    }

    fn save_ocr_language(&self, codes: &[String], requested: &str) -> Result<(), String> {
        if !codes.iter().any(|s| s == requested) {
            return Err("Choose an installed language pack.".into());
        }
        let path = self.shared.profile.root().join("ocr-language.txt");
        productivity::atomic_write(&path, requested.as_bytes()).map_err(|e| e.to_string())
    }

    pub(super) fn ocr_settings(self: &Rc<Self>, view: &WebView, requested: Option<String>) {
        use crate::{chrome_host::protocol::snap_json, linux::ui};
        glib::spawn_future_local(glib::clone!(
            #[weak(rename_to=w)]
            self,
            #[weak]
            view,
            async move {
                let codes = gio::spawn_blocking(languages).await.unwrap_or_default();
                if !w.showing(&view) {
                    return;
                }
                let error = requested
                    .as_deref()
                    .and_then(|code| w.save_ocr_language(&codes, code).err());
                let language = w.ocr_language(&codes);
                let message = snap_json("pagetools", |out| {
                    out.array("ocr", |a| {
                        for code in &codes {
                            a.string(code);
                        }
                    });
                    out.string("selected", &language);
                    out.string("error", error.as_deref().unwrap_or(""));
                })
                .expect("pagetools is a panel token");
                ui::send(&view, &[message]);
            }
        ));
    }

    pub(super) fn ocr_options(self: &Rc<Self>, content: &gtk::Box) {
        let codes = languages();
        if codes.is_empty() {
            content.append(&gtk::Label::new(Some(
                "Install Tesseract and a language pack to extract text.",
            )));
            return;
        }
        let list =
            gtk::DropDown::from_strings(&codes.iter().map(String::as_str).collect::<Vec<_>>());
        let language = self.ocr_language(&codes);
        let selected = codes.iter().position(|c| *c == language).unwrap_or(0);
        list.set_selected(selected as u32);
        list.connect_selected_notify(glib::clone!(
            #[weak(rename_to=w)]
            self,
            move |list| {
                if let Some(code) = codes.get(list.selected() as usize)
                    && let Err(e) = w.save_ocr_language(&codes, code)
                {
                    w.message(&e)
                }
            }
        ));
        content.append(
            &gtk::Label::builder()
                .label("Text recognition language (Ctrl+Shift+O)")
                .xalign(0.0)
                .build(),
        );
        content.append(&list);
    }

    pub(super) fn extract_text(self: &Rc<Self>) {
        let Some(view) = self.view() else {
            self.message("Open a page to extract text.");
            return;
        };
        if self.private(self.active()) || self.shared.profile.is_guest() {
            self.message("Text recognition is off in private and guest tabs.");
            return;
        }
        let language = self.ocr_language(&languages());
        if language.is_empty() {
            self.message("Install Tesseract and a language pack to extract text.");
            return;
        }
        if self.shared.scanning.replace(true) {
            return;
        }
        self.message("Reading visible text…");
        let shared = self.shared.clone();
        let weak = Rc::downgrade(self);
        let uri = view.uri();
        glib::spawn_future_local(async move {
            let text = scan(&view, language).await;
            shared.scanning.set(false);
            if let Some(w) = weak.upgrade()
                && w.view().as_ref() == Some(&view)
                && view.uri() == uri
            {
                match text {
                    Ok(text) => {
                        w.message("");
                        w.show_text(text);
                    }
                    Err(e) => w.message(&e),
                }
            }
        });
    }

    fn show_text(&self, text: String) {
        let dialog = gtk::Dialog::builder()
            .title("Extracted text")
            .transient_for(&self.window)
            .modal(true)
            .destroy_with_parent(true)
            .default_width(580)
            .default_height(410)
            .build();
        let view = gtk::TextView::builder()
            .wrap_mode(gtk::WrapMode::WordChar)
            .editable(false)
            .top_margin(14)
            .bottom_margin(14)
            .left_margin(14)
            .right_margin(14)
            .build();
        view.buffer().set_text(&text);
        dialog.content_area().append(
            &gtk::ScrolledWindow::builder()
                .child(&view)
                .vexpand(true)
                .build(),
        );
        dialog.add_button("Close", gtk::ResponseType::Cancel);
        let copy = dialog.add_button("Copy all", gtk::ResponseType::Accept);
        dialog.set_default_response(gtk::ResponseType::Accept);
        dialog.connect_response(move |dialog, result| {
            if result == gtk::ResponseType::Accept {
                dialog.clipboard().set_text(&text)
            }
            dialog.close();
        });
        dialog.present();
        copy.grab_focus();
    }
}

async fn scan(view: &WebView, language: String) -> Result<String, String> {
    let texture = view
        .snapshot_future(
            webkit6::SnapshotRegion::Visible,
            webkit6::SnapshotOptions::empty(),
        )
        .await
        .map_err(|_| "Cannot read this page.")?;
    if i64::from(texture.width()) * i64::from(texture.height()) > MAX_PIXELS {
        return Err("Page image too large. Try a smaller window.".into());
    }
    let image = gdk::pixbuf_get_from_texture(&texture).ok_or("Cannot read this page.")?;
    let png = image
        .save_to_bufferv("png", &[])
        .map_err(|e| e.to_string())?;
    gio::spawn_blocking(move || recognize(png, &language))
        .await
        .map_err(|_| "OCR worker stopped.")?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_language_codes_are_passed_to_tesseract() {
        for code in ["eng", "fra", "chi_sim", "deu"] {
            assert!(valid_language(code))
        }
        for code in ["", "osd", "--help", "../../test", "eng\n", "eng -c"] {
            assert!(!valid_language(code))
        }
    }
}
