//! Capture the WebKit surface. This also works on Wayland without screen
//! recording privileges and never includes another window or browser controls.
use super::*;
use crate::page_tools::{self as pt, CaptureFormat, CaptureMode as Mode, CaptureTarget as Target};
use gtk::gdk_pixbuf::Pixbuf;
use std::{fs, io::Write, os::unix::fs::OpenOptionsExt, path::PathBuf};

const MAX_PIXELS: i64 = 48_000_000;
const TOO_BIG: &str = "Page too large. Try zooming out or capturing the visible area.";
const CHANGED: &str = "The page changed during capture.";

fn allowed(width: i32, height: i32) -> bool {
    width > 0 && height > 0 && i64::from(width) * i64::from(height) <= MAX_PIXELS
}

fn directory(custom: &str) -> PathBuf {
    if pt::valid_dir(custom) {
        return PathBuf::from(custom);
    }
    glib::user_special_dir(glib::UserDirectory::Pictures)
        .unwrap_or_else(|| glib::home_dir().join("Pictures"))
        .join("Bowser")
}

fn write_image(
    dir: &Path,
    stem: &str,
    format: CaptureFormat,
    bytes: &[u8],
) -> std::io::Result<PathBuf> {
    fs::create_dir_all(dir)?;
    // Leave room for a numeric suffix and extension in a 255-byte name.
    let mut end = stem.len().min(236);
    while !stem.is_char_boundary(end) {
        end -= 1;
    }
    let stem = &stem[..end];
    let path = pt::unique_path(dir, stem, format, |p| p.symlink_metadata().is_ok());
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)?;
    if let Err(e) = file.write_all(bytes).and_then(|()| file.sync_all()) {
        let _ = fs::remove_file(&path);
        return Err(e);
    }
    Ok(path)
}

async fn save(image: Pixbuf, tools: pt::PageTools, stem: String) -> Result<PathBuf, String> {
    let dir = directory(&tools.capture_dir);
    let (data, alpha, width, height, stride) = (
        image.read_pixel_bytes(),
        image.has_alpha(),
        image.width(),
        image.height(),
        image.rowstride(),
    );
    let format = tools.capture_format;
    gio::spawn_blocking(move || {
        let pixbuf = Pixbuf::from_bytes(
            &data,
            gtk::gdk_pixbuf::Colorspace::Rgb,
            alpha,
            8,
            width,
            height,
            stride,
        );
        let options = [("quality", "94")];
        let bytes = pixbuf
            .save_to_bufferv(
                format.key(),
                if format == CaptureFormat::Jpeg {
                    &options
                } else {
                    &[]
                },
            )
            .map_err(|e| e.to_string())?;
        write_image(&dir, &stem, format, &bytes).map_err(|e| format!("Could not save capture: {e}"))
    })
    .await
    .map_err(|_| "Image encoder stopped.")?
}

#[derive(Clone, Copy, Default)]
struct Rect {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
}

impl Rect {
    fn selection(self, start: (f64, f64), dx: f64, dy: f64) -> Self {
        let (x, y) = start;
        let clip_x = |v: f64| v.clamp(self.x, self.x + self.w);
        let clip_y = |v: f64| v.clamp(self.y, self.y + self.h);
        let (a, b, c, d) = (clip_x(x), clip_y(y), clip_x(x + dx), clip_y(y + dy));
        Self {
            x: a.min(c),
            y: b.min(d),
            w: (a - c).abs(),
            h: (b - d).abs(),
        }
    }

    fn relative(self, bounds: Self) -> Self {
        Self {
            x: (self.x - bounds.x) / bounds.w,
            y: (self.y - bounds.y) / bounds.h,
            w: self.w / bounds.w,
            h: self.h / bounds.h,
        }
    }

    fn crop(self, image: &Pixbuf) -> Pixbuf {
        let (w, h) = (image.width(), image.height());
        let x = (self.x * f64::from(w)).round() as i32;
        let y = (self.y * f64::from(h)).round() as i32;
        let col = x.clamp(0, w - 1);
        let row = y.clamp(0, h - 1);
        image.new_subpixbuf(
            col,
            row,
            ((self.w * f64::from(w)).round() as i32).clamp(1, w - col),
            ((self.h * f64::from(h)).round() as i32).clamp(1, h - row),
        )
    }
}

async fn image(view: &WebView, mode: Mode) -> Result<Pixbuf, String> {
    let region = if mode == Mode::FullPage {
        let dimensions = view.evaluate_javascript_future(
            "[Math.max(innerWidth,document.documentElement.scrollWidth,document.body?.scrollWidth||0),Math.max(innerHeight,document.documentElement.scrollHeight,document.body?.scrollHeight||0),devicePixelRatio]",
            Some("org.bowser.capture"),None
        ).await.map_err(|_| "Could not measure this page.")?;
        let [width, height, scale]: [f64; 3] = dimensions
            .to_json(0)
            .and_then(|s| serde_json::from_str(&s).ok())
            .ok_or("Could not measure this page.")?;
        // FullDocument has no clip argument. Refuse oversized requests before
        // WebKit allocates the surface and check the returned size again.
        if !matches!(pt::clamp_page(width, height), Some((_, _, false)))
            || !allowed(
                (width * scale).ceil() as i32,
                (height * scale).ceil() as i32,
            )
        {
            return Err(TOO_BIG.into());
        }
        webkit6::SnapshotRegion::FullDocument
    } else {
        webkit6::SnapshotRegion::Visible
    };
    let texture = view
        .snapshot_future(region, webkit6::SnapshotOptions::empty())
        .await
        .map_err(|_| "Could not capture this page.")?;
    if !allowed(texture.width(), texture.height()) {
        return Err(TOO_BIG.into());
    }
    gdk::pixbuf_get_from_texture(&texture).ok_or_else(|| "Could not read this page.".into())
}

impl Browser {
    pub(super) fn capture_menu(&self) -> menu::Item {
        use menu::{item, submenu};
        let options = |suffix: &str| {
            vec![
                item(
                    format!("capture-visible{suffix}"),
                    "Visible area",
                    "capture",
                ),
                item(format!("capture-full{suffix}"), "Full page", "capture-full"),
                item(
                    format!("capture-selection{suffix}"),
                    "Select area…",
                    "capture-selection",
                ),
            ]
        };
        let mut rows = options("");
        rows.push(menu::separator());
        rows.push(submenu("Copy to clipboard", "copy", options("-copy")));
        rows.push(
            submenu("Save to Notes", "note-add", options("-note"))
                .enabled(!self.shared.profile.is_guest() && !self.private(self.active())),
        );
        submenu("Capture page", "camera", rows).enabled(self.view().is_some())
    }

    pub(super) fn capture(self: &Rc<Self>, command: &str) {
        let (name, target) = if let Some(name) = command.strip_suffix("-copy") {
            (name, Target::Clipboard)
        } else if let Some(name) = command.strip_suffix("-note") {
            if self.shared.profile.is_guest() || self.private(self.active()) {
                return self.message("Use a regular tab to save a capture to Notes.");
            }
            (name, Target::Note)
        } else {
            (command, Target::File)
        };
        let Some(view) = self.view() else {
            return self.message("Open a website first.");
        };
        if self.shared.capturing.get() {
            return self.message("A capture is already running.");
        }
        match name {
            "capture-selection" => self.select_area(&view, target),
            "capture-visible" => self.take_picture(view, Mode::Visible, target, None),
            "capture-full" => self.take_picture(view, Mode::FullPage, target, None),
            _ => {}
        }
    }

    fn select_area(self: &Rc<Self>, view: &WebView, target: Target) {
        let Some(rect) = view.compute_bounds(&self.overlay) else {
            return;
        };
        if rect.width() < 1. || rect.height() < 1. {
            return;
        }
        let bounds = Rect {
            x: rect.x().into(),
            y: rect.y().into(),
            w: rect.width().into(),
            h: rect.height().into(),
        };
        self.close_popup();
        let pop = gtk::Overlay::new();
        let area = gtk::DrawingArea::builder()
            .hexpand(true)
            .vexpand(true)
            .focusable(true)
            .build();
        area.set_cursor_from_name(Some("crosshair"));
        let region = Rc::new(Cell::new(Rect::default()));
        let paint = region.clone();
        area.set_draw_func(move |_, cr, width, height| {
            let Rect { x, y, w, h } = paint.get();
            cr.set_fill_rule(gtk::cairo::FillRule::EvenOdd);
            cr.rectangle(0., 0., width.into(), height.into());
            cr.rectangle(x, y, w, h);
            cr.set_source_rgba(0., 0., 0., 0.34);
            let _ = cr.fill();
            cr.set_source_rgb(1., 1., 1.);
            if w > 0. && h > 0. {
                cr.rectangle(x, y, w, h);
                cr.set_line_width(1.5);
                let _ = cr.stroke();
            } else {
                cr.move_to(bounds.x + 16., bounds.y + 30.);
                cr.set_font_size(16.);
                let _ = cr.show_text("Drag to capture an area. Press Escape to cancel.");
            }
        });
        let drag = gtk::GestureDrag::new();
        drag.connect_drag_update(glib::clone!(
            #[weak]
            area,
            move |d, x, y| {
                if let Some(start) = d.start_point() {
                    region.set(bounds.selection(start, x, y));
                    area.queue_draw();
                }
            }
        ));
        let url = view.uri();
        drag.connect_drag_end(glib::clone!(
            #[weak(rename_to=w)]
            self,
            #[weak]
            view,
            #[weak]
            pop,
            move |d, x, y| {
                if w.popup.borrow().as_ref() != Some(&pop) {
                    return;
                }
                // GTK 4.24 resets the gesture when the overlay is removed.
                let start = d.start_point();
                w.close_popup();
                if w.view().as_ref() != Some(&view) || view.uri() != url {
                    return w.message(CHANGED);
                }
                let Some(start) = start else { return };
                let rect = bounds.selection(start, x, y);
                if rect.w < 2. || rect.h < 2. {
                    return w.message("Select a larger area.");
                }
                w.take_picture(
                    view.clone(),
                    Mode::Selection,
                    target,
                    Some(rect.relative(bounds)),
                );
            }
        ));
        area.add_controller(drag);
        pop.set_child(Some(&area));
        self.overlay.add_overlay(&pop);
        self.popup.replace(Some(pop));
        area.grab_focus();
    }

    fn take_picture(
        self: &Rc<Self>,
        view: WebView,
        mode: Mode,
        target: Target,
        crop: Option<Rect>,
    ) {
        if self.shared.capturing.replace(true) {
            return;
        }
        let w = self.clone();
        glib::spawn_future_local(async move {
            let result = w.finish_picture(view, mode, target, crop).await;
            w.shared.capturing.set(false);
            w.message(&result.unwrap_or_else(|error| error));
        });
    }

    async fn finish_picture(
        &self,
        view: WebView,
        mode: Mode,
        target: Target,
        crop: Option<Rect>,
    ) -> Result<String, String> {
        let id = self.active();
        let url = view.uri().ok_or(CHANGED)?;
        let title = view.title().unwrap_or_default();
        let size = (view.width(), view.height());
        let image = image(&view, mode).await?;
        if id != self.active()
            || self.view().as_ref() != Some(&view)
            || view.uri().as_ref() != Some(&url)
            || size != (view.width(), view.height())
        {
            return Err(CHANGED.into());
        }
        let image = match crop {
            Some(rect) => rect.crop(&image),
            None => image,
        };
        if target == Target::Clipboard {
            self.window
                .clipboard()
                .set_texture(&gdk::Texture::for_pixbuf(&image));
            return Ok("Capture copied.".into());
        }
        let tools = self.shared.settings.borrow().page_tools.clone();
        let parsed = Url::parse(&url).map_err(|_| CHANGED)?;
        let stem = pt::capture_stem(
            &tools.capture_name,
            parsed.host_str().unwrap_or("local"),
            &title,
            mode,
            pt::Stamp::now(),
        );
        let path = save(image, tools, stem).await?;
        if target == Target::Note {
            let link = Url::from_file_path(&path).map_err(|_| "Invalid capture path.")?;
            let (title, body) = crate::notes_book::from_capture(&title, link.as_str());
            let mut book = self.book()?;
            let us = glib::real_time() as u64;
            book.add(&title, &body, url.as_str(), 0, us / 1_000_000, us)
                .map_err(|e| e.to_string())?;
            self.save_book(&book)?;
            return Ok("Capture saved to Notes.".into());
        }
        Ok(format!("Saved {}", path.display()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backwards_selection_clips_to_one_pane_and_scales_with_the_texture() {
        let view = Rect {
            x: 300.,
            y: 90.,
            w: 500.,
            h: 400.,
        };
        let rect = view.selection((530., 390.), -500., -250.).relative(view);
        let buffer = Pixbuf::new(gtk::gdk_pixbuf::Colorspace::Rgb, true, 8, 1000, 800).unwrap();
        let cropped = rect.crop(&buffer);
        assert_eq!((cropped.width(), cropped.height()), (460, 500));
        assert_eq!(view.selection((0., 0.), 50., 50.).w, 0.);
        assert!(!allowed(i32::MAX, i32::MAX));
    }

    #[test]
    fn capture_never_writes_through_an_existing_link_or_overwrites_an_earlier_image() {
        use std::os::unix::fs::{MetadataExt, symlink};
        let dir = std::env::temp_dir().join(format!(
            "bowser-capture-{}-{}",
            std::process::id(),
            glib::real_time()
        ));
        fs::create_dir(&dir).unwrap();
        let stem = "試験".repeat(82);
        let first = write_image(&dir, &stem, CaptureFormat::Png, b"first").unwrap();
        assert_eq!(first.metadata().unwrap().mode() & 0o777, 0o600);
        let next = write_image(&dir, &stem, CaptureFormat::Png, b"next").unwrap();
        assert_ne!(first, next);
        symlink(&first, dir.join("linked.jpg")).unwrap();
        let file = write_image(&dir, "linked", CaptureFormat::Jpeg, b"jpeg").unwrap();
        assert_eq!(file, dir.join("linked (2).jpg"));
        assert_eq!(fs::read(first).unwrap(), b"first");
        fs::remove_dir_all(dir).unwrap();
    }
}
