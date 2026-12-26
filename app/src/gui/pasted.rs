//! Files and pictures pasted into the message box or picked with the attach
//! button. They wait above it, so nothing leaves this PC until Enter or Send
//! says so.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;

use eframe::egui::{self, Frame, Margin, RichText, Stroke, Vec2};

use super::{Gui, icon, theme};

/// Side of the little picture of a pasted thing.
const THUMB: f32 = 56.0;
/// Pictures larger than this are listed without one.
const THUMB_MAX_BYTES: u64 = 40 << 20;

struct Item {
    id: u64,
    name: String,
    /// Where it is; none while a clipboard picture is still being saved.
    path: Option<PathBuf>,
    /// We made the file (from a picture on the clipboard).
    ours: bool,
    thumb: Option<egui::TextureHandle>,
}

/// What a helper thread found out about an item.
enum Found {
    /// A new item: a file chosen in the "Open" box.
    Picked(PathBuf),
    Saved(PathBuf),
    Thumb(egui::ColorImage),
    /// The clipboard picture couldn't be read or saved.
    Failed,
}

pub(super) struct Pasted {
    items: Vec<Item>,
    next: u64,
    /// Enter was pressed for the items up to this one. Later ones wait for
    /// an Enter of their own, even while a picture is still being saved.
    confirmed: u64,
    tx: mpsc::Sender<(u64, Found)>,
    rx: mpsc::Receiver<(u64, Found)>,
}

impl Default for Pasted {
    fn default() -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            items: vec![],
            next: 0,
            confirmed: 0,
            tx,
            rx,
        }
    }
}

fn is_picture(p: &Path) -> bool {
    p.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| ["png", "jpg", "jpeg", "bmp", "gif", "webp"].contains(&&*e.to_lowercase()))
}

fn small(img: &image::DynamicImage) -> egui::ColorImage {
    let side = THUMB as u32 * 2;
    let img = img.thumbnail(side, side).to_rgba8();
    egui::ColorImage::from_rgba_unmultiplied([img.width() as usize, img.height() as usize], &img)
}

/// Deletes a clipboard picture we saved, and the folder made for it.
fn delete_ours(path: &Path) {
    let _ = std::fs::remove_file(path);
    if let Some(dir) = path.parent() {
        // Only ever removes an empty folder.
        let _ = std::fs::remove_dir(dir);
    }
}

impl Pasted {
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    fn add(&mut self, name: String, path: Option<PathBuf>, ours: bool) -> u64 {
        self.next += 1;
        self.items.push(Item {
            id: self.next,
            name,
            path,
            ours,
            thumb: None,
        });
        self.next
    }

    /// For the thread of the "Open" box: hands over the file chosen there.
    pub fn picker(&self, ctx: &egui::Context) -> impl Fn(PathBuf) + Send + 'static {
        let (tx, ctx) = (self.tx.clone(), ctx.clone());
        move |path| {
            let _ = tx.send((0, Found::Picked(path)));
            ctx.request_repaint();
        }
    }

    /// Files copied in Explorer, or picked.
    pub fn add_files(&mut self, ctx: &egui::Context, paths: Vec<PathBuf>) {
        for p in paths {
            if self.items.iter().any(|i| i.path.as_ref() == Some(&p)) {
                continue;
            }
            let name = p.file_name().unwrap_or(p.as_os_str());
            let id = self.add(name.to_string_lossy().into(), Some(p.clone()), false);
            let fits = std::fs::metadata(&p).is_ok_and(|m| m.len() <= THUMB_MAX_BYTES);
            if !is_picture(&p) || !fits {
                continue;
            }
            self.work(ctx, move |found| {
                if let Ok(img) = image::open(&p) {
                    found(id, Found::Thumb(small(&img)));
                }
            });
        }
    }

    /// A picture (a screenshot), as a BMP file: becomes a PNG with a dated
    /// name.
    pub fn add_bitmap(&mut self, ctx: &egui::Context, bmp: Vec<u8>) {
        let name = format!("Pasted image {}.png", zc_platform::clipboard::stamp());
        let id = self.add(name.clone(), None, true);
        self.work(ctx, move |found| {
            let Ok(img) = image::load_from_memory(&bmp) else {
                return found(id, Found::Failed);
            };
            // Clipboard bitmaps often carry no alpha: opaque.
            let mut rgba = img.to_rgba8();
            for px in rgba.pixels_mut() {
                px.0[3] = 255;
            }
            let img = image::DynamicImage::ImageRgba8(rgba);
            found(id, Found::Thumb(small(&img)));
            // A folder of its own: the name only counts minutes, and two
            // screenshots can come within one.
            static COUNT: AtomicU64 = AtomicU64::new(0);
            let n = COUNT.fetch_add(1, Ordering::Relaxed);
            let since = std::time::UNIX_EPOCH.elapsed().map_or(0, |d| d.as_secs());
            let dir = std::env::temp_dir()
                .join("zerocukru-paste")
                .join(format!("{}-{since}-{n}", std::process::id()));
            let _ = std::fs::create_dir_all(&dir);
            let path = dir.join(name);
            found(
                id,
                match img.save(&path) {
                    Ok(()) => Found::Saved(path),
                    Err(_) => Found::Failed,
                },
            );
        });
    }

    /// Pictures take a moment, so they are handled off the window's thread.
    fn work(&self, ctx: &egui::Context, job: impl FnOnce(&dyn Fn(u64, Found)) + Send + 'static) {
        let (tx, ctx) = (self.tx.clone(), ctx.clone());
        let _ = std::thread::Builder::new()
            .name("zc-paste".into())
            .spawn(move || {
                job(&|id, found| {
                    let _ = tx.send((id, found));
                    ctx.request_repaint();
                });
            });
    }

    /// Takes in what the helper threads found. Returns false if a picture
    /// couldn't be read.
    fn poll(&mut self, ctx: &egui::Context) -> bool {
        let mut ok = true;
        while let Ok((id, found)) = self.rx.try_recv() {
            if let Found::Picked(path) = found {
                self.add_files(ctx, vec![path]);
                // So that Enter sends it, without a click first.
                ctx.memory_mut(|m| m.request_focus(message_box()));
                continue;
            }
            let Some(at) = self.items.iter().position(|i| i.id == id) else {
                // Taken back before it was saved.
                if let Found::Saved(path) = found {
                    delete_ours(&path);
                }
                continue;
            };
            match found {
                Found::Picked(_) => {}
                Found::Saved(path) => self.items[at].path = Some(path),
                Found::Thumb(img) => {
                    let name = format!("pasted-{id}");
                    let tex = ctx.load_texture(name, img, egui::TextureOptions::LINEAR);
                    self.items[at].thumb = Some(tex);
                }
                Found::Failed => {
                    self.items.remove(at);
                    ok = false;
                }
            }
        }
        ok
    }

    fn remove(&mut self, id: u64) {
        let Some(at) = self.items.iter().position(|i| i.id == id) else {
            return;
        };
        let item = self.items.remove(at);
        if let (true, Some(path)) = (item.ours, item.path) {
            delete_ours(&path);
        }
    }

    pub fn clear(&mut self) {
        while let Some(id) = self.items.first().map(|i| i.id) {
            self.remove(id);
        }
    }

    /// Enter or Send: everything goes, once all of it is ready.
    pub fn confirm(&mut self) {
        self.confirmed = self.next;
    }

    fn sending(&self) -> bool {
        self.items.iter().any(|i| i.id <= self.confirmed)
    }

    /// The files to send now, if they were confirmed and are all ready.
    fn ready(&mut self) -> Vec<PathBuf> {
        let confirmed = self.confirmed;
        let goes = |i: &Item| i.id <= confirmed;
        if self.items.iter().any(|i| goes(i) && i.path.is_none()) {
            return vec![];
        }
        // Items are in the order of their ids.
        let n = self.items.iter().take_while(|i| goes(i)).count();
        self.items.drain(..n).filter_map(|i| i.path).collect()
    }
}

/// The message box, which must keep its id while the strip comes and goes.
pub(super) fn message_box() -> egui::Id {
    egui::Id::unique("message-box")
}

impl Gui {
    /// What is pasted or picked and not sent yet, above the message box.
    pub(super) fn pasted_strip(&mut self, ui: &mut egui::Ui) {
        if !self.pasted.poll(ui.ctx()) {
            self.note("Couldn't read the picture on the clipboard".into(), true);
        }
        for p in self.pasted.ready() {
            self.command(format!("/file {}", p.display()));
        }
        if self.pasted.is_empty() {
            return;
        }
        let mut remove = None;
        egui::ScrollArea::horizontal()
            .id_salt("pasted")
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    for i in &self.pasted.items {
                        Frame::new()
                            .fill(theme::RAISED)
                            .stroke(Stroke::new(1.0, theme::TRIM))
                            .corner_radius(theme::PIN_RADIUS)
                            .inner_margin(Margin::same(6))
                            .show(ui, |ui| {
                                match &i.thumb {
                                    Some(t) => {
                                        let fit = egui::Image::new(t)
                                            .max_size(Vec2::splat(THUMB))
                                            .corner_radius(2);
                                        ui.add(fit);
                                    }
                                    None => {
                                        let page = theme::icon_or(icon::DOCUMENT, "file");
                                        ui.label(RichText::new(page).size(22.0).color(theme::GOLD));
                                    }
                                }
                                let name = RichText::new(&i.name).small().color(theme::TEXT);
                                ui.scope(|ui| {
                                    ui.set_max_width(130.0);
                                    ui.add(egui::Label::new(name).truncate());
                                });
                                if ui
                                    .button("\u{00D7}")
                                    .on_hover_text("Don't send this")
                                    .clicked()
                                {
                                    remove = Some(i.id);
                                }
                            });
                    }
                });
            });
        if let Some(id) = remove {
            self.pasted.remove(id);
        }
        let hint = if self.pasted.sending() {
            "Sending\u{2026}"
        } else {
            "Not sent yet: Enter sends, Esc takes it back"
        };
        ui.label(RichText::new(hint).small().color(theme::ROSE));
        ui.add_space(4.0);
    }

    /// Puts what is on the clipboard, if it is files or a picture, above
    /// the message box.
    pub(super) fn paste_from_clipboard(&mut self, ctx: &egui::Context) {
        use zc_platform::clipboard::{Clip, has_files_or_picture, read};
        if !has_files_or_picture() {
            return;
        }
        match read() {
            Some(Clip::Files(paths)) => self.pasted.add_files(ctx, paths),
            Some(Clip::Bitmap(bmp)) => self.pasted.add_bitmap(ctx, bmp),
            None => {}
        }
    }
}

/// A picture as it lies on the clipboard, for tests.
#[cfg(test)]
pub(super) fn test_bmp(w: u32, h: u32) -> Vec<u8> {
    let img = image::RgbImage::from_fn(w, h, |x, y| {
        image::Rgb([(x * 255 / w) as u8, 60, (y * 255 / h) as u8])
    });
    let mut out = std::io::Cursor::new(vec![]);
    img.write_to(&mut out, image::ImageFormat::Bmp).unwrap();
    out.into_inner()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settle(p: &mut Pasted, ctx: &egui::Context) {
        for _ in 0..200 {
            assert!(p.poll(ctx));
            if p.items.iter().all(|i| i.path.is_some()) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        panic!("the picture was never saved");
    }

    #[test]
    fn a_pasted_picture_waits_for_enter() {
        let ctx = egui::Context::default();
        let mut p = Pasted::default();
        p.add_bitmap(&ctx, test_bmp(40, 30));
        settle(&mut p, &ctx);
        assert!(p.ready().is_empty(), "sent without asking");
        assert!(!p.is_empty());
        p.confirm();
        let sent = p.ready();
        assert_eq!(sent.len(), 1);
        assert!(sent[0].exists());
        assert!(p.is_empty() && p.ready().is_empty(), "sent twice");
        delete_ours(&sent[0]);
    }

    #[test]
    fn enter_before_it_is_saved_sends_it_once_it_is() {
        let ctx = egui::Context::default();
        let mut p = Pasted::default();
        p.add_bitmap(&ctx, test_bmp(40, 30));
        p.confirm();
        assert!(p.ready().is_empty());
        settle(&mut p, &ctx);
        let sent = p.ready();
        assert_eq!(sent.len(), 1);
        delete_ours(&sent[0]);
    }

    /// A file that turns up while the confirmed ones are on their way (the
    /// "Open" box was still up) isn't sent along with them.
    #[test]
    fn a_later_file_waits_for_its_own_enter() {
        let ctx = egui::Context::default();
        let mut p = Pasted::default();
        p.add_bitmap(&ctx, test_bmp(40, 30));
        p.confirm();
        p.picker(&ctx)("C:/late.txt".into());
        settle(&mut p, &ctx);
        let sent = p.ready();
        assert_eq!(sent.len(), 1);
        delete_ours(&sent[0]);
        assert!(p.ready().is_empty());
        assert_eq!(p.items.len(), 1);
        assert!(!p.sending());
        p.confirm();
        assert_eq!(p.ready(), [PathBuf::from("C:/late.txt")]);
    }

    #[test]
    fn taking_it_back_deletes_our_copy_but_never_a_file_of_theirs() {
        let ctx = egui::Context::default();
        let dir = tempfile::tempdir().unwrap();
        let theirs = dir.path().join("notes.txt");
        std::fs::write(&theirs, "keep me").unwrap();
        let mut p = Pasted::default();
        p.add_files(&ctx, vec![theirs.clone(), theirs.clone()]);
        assert_eq!(p.items.len(), 1, "the same file twice");
        p.add_bitmap(&ctx, test_bmp(40, 30));
        settle(&mut p, &ctx);
        let ours = p.items[1].path.clone().unwrap();
        assert!(ours.exists());
        p.clear();
        p.confirm();
        assert!(p.ready().is_empty());
        assert!(!ours.exists());
        assert!(theirs.exists());
    }

    #[test]
    fn two_screenshots_in_one_minute_are_two_files() {
        let ctx = egui::Context::default();
        let mut p = Pasted::default();
        p.add_bitmap(&ctx, test_bmp(40, 30));
        p.add_bitmap(&ctx, test_bmp(20, 30));
        settle(&mut p, &ctx);
        p.confirm();
        let sent = p.ready();
        assert_eq!(sent.len(), 2);
        assert_ne!(sent[0], sent[1]);
        assert_eq!(image::image_dimensions(&sent[0]).unwrap(), (40, 30));
        assert_eq!(image::image_dimensions(&sent[1]).unwrap(), (20, 30));
        sent.iter().for_each(|s| delete_ours(s));
    }

    #[test]
    fn nonsense_on_the_clipboard_is_dropped() {
        let ctx = egui::Context::default();
        let mut p = Pasted::default();
        p.add_bitmap(&ctx, vec![1, 2, 3]);
        for _ in 0..200 {
            if !p.poll(&ctx) {
                assert!(p.is_empty());
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        panic!("it stayed");
    }
}
