//! App icons for lists: loaded in the background the first time a row is drawn, then
//! shared by all pages. Anything without an icon shows the first letter of its name.
//!
//! A source is an absolute file path, optionally with an icon index as in the
//! registry (`"C:\App\app.exe",0`), or `shell:AppsFolder\<id>` for a Store app.
//! Only Windows has icons for these; other systems always show the letter.
use crate::ui::{TEXT_2, medium};
use eframe::egui::{self, Vec2};
use std::{
    collections::{HashMap, VecDeque},
    path::Path,
    sync::{Arc, Mutex, PoisonError, mpsc},
};

/// Icon size in table rows with one and with two lines of text.
pub const SMALL: f32 = 20.0;
pub const LARGE: f32 = 28.0;

/// Enough for every row on screen many times over.
const CAPACITY: usize = 512;

/// `None` until loaded, then the icon if there is one.
type Slot = Option<Option<egui::TextureHandle>>;

#[derive(Default)]
struct Cache {
    slots: HashMap<String, Slot>,
    order: VecDeque<String>,
}

impl Cache {
    /// The icon if it is loaded, and whether it must be requested.
    fn get(&mut self, source: &str) -> (Option<egui::TextureHandle>, bool) {
        if let Some(slot) = self.slots.get(source) {
            return (slot.clone().flatten(), false);
        }
        if self.order.len() >= CAPACITY
            && let Some(oldest) = self.order.pop_front()
        {
            self.slots.remove(&oldest);
        }
        self.slots.insert(source.to_owned(), None);
        self.order.push_back(source.to_owned());
        (None, true)
    }

    /// Results for sources that were dropped in the meantime are ignored.
    fn set(&mut self, source: &str, icon: Option<egui::TextureHandle>) {
        if let Some(slot) = self.slots.get_mut(source) {
            *slot = Some(icon);
        }
    }
}

#[derive(Clone)]
struct Icons {
    cache: Arc<Mutex<Cache>>,
    requests: mpsc::Sender<String>,
}

impl Icons {
    fn of(ctx: &egui::Context) -> Self {
        ctx.data_mut(|data| {
            data.get_temp_mut_or_insert_with(egui::Id::new("app-icons"), || Self::start(ctx))
                .clone()
        })
    }

    fn start(ctx: &egui::Context) -> Self {
        let cache = Arc::new(Mutex::new(Cache::default()));
        let (requests, sources) = mpsc::channel::<String>();
        let (ctx, shared) = (ctx.clone(), cache.clone());
        // Without the worker every app keeps its letter, so a failure is harmless.
        let _ = std::thread::Builder::new()
            .name("app-icons".into())
            .spawn(move || {
                let loader = Loader::new();
                for source in sources {
                    let icon = loader.load(&source).map(|image| {
                        let options = egui::TextureOptions::LINEAR
                            .with_mipmap_mode(Some(egui::TextureFilter::Linear));
                        ctx.load_texture(format!("app-icon-{source}"), image, options)
                    });
                    lock(&shared).set(&source, icon);
                    ctx.request_repaint();
                }
            });
        Self { cache, requests }
    }
}

fn lock(cache: &Mutex<Cache>) -> std::sync::MutexGuard<'_, Cache> {
    cache.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Draws the icon of `source`, or the first letter of `name`.
pub fn show(ui: &mut egui::Ui, source: &str, name: &str, size: f32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(size), egui::Sense::hover());
    if !ui.is_rect_visible(rect) {
        return;
    }
    if parse(source).is_some() {
        let icons = Icons::of(ui.ctx());
        let (icon, missing) = lock(&icons.cache).get(source);
        if missing {
            let _ = icons.requests.send(source.to_owned());
        }
        if let Some(icon) = icon {
            egui::Image::new(&icon).paint_at(ui, rect);
            return;
        }
    }
    let painter = ui.painter();
    painter.rect_filled(
        rect.shrink(size * 0.05),
        size * 0.22,
        TEXT_2.gamma_multiply(0.14),
    );
    painter.text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        initial(name),
        medium(size * 0.48),
        TEXT_2,
    );
}

/// Whether every requested icon has been loaded, so screenshots show them.
#[cfg(feature = "ui-preview")]
pub fn settled(ctx: &egui::Context) -> bool {
    lock(&Icons::of(ctx).cache)
        .slots
        .values()
        .all(Option::is_some)
}

/// [`show`] for a program file.
pub fn program(ui: &mut egui::Ui, file: Option<&Path>, name: &str, size: f32) {
    let source = file.map(Path::to_string_lossy).unwrap_or_default();
    show(ui, &source, name, size);
}

fn initial(name: &str) -> String {
    name.chars()
        .find(|letter| letter.is_alphanumeric())
        .map_or_else(|| "?".into(), |letter| letter.to_uppercase().collect())
}

const STORE: &str = r"shell:AppsFolder\";

/// Splits a source into its file and icon index. Only local drives and Store apps
/// count, so a list never waits for a network folder.
fn parse(source: &str) -> Option<(&str, Option<i32>)> {
    if !cfg!(windows) {
        return None;
    }
    let source = source.trim();
    if source.starts_with(STORE) {
        return Some((source, None));
    }
    let (file, index) = match source.rsplit_once(',') {
        Some((file, index)) => match index.trim().parse() {
            Ok(index) => (file, Some(index)),
            Err(_) => (source, None),
        },
        None => (source, None),
    };
    let file = file.trim().trim_matches('"');
    let local =
        matches!(file.as_bytes(), [drive, b':', b'\\', _, ..] if drive.is_ascii_alphabetic());
    local.then_some((file, index))
}

#[cfg(not(windows))]
struct Loader;

#[cfg(not(windows))]
impl Loader {
    fn new() -> Self {
        Self
    }

    fn load(&self, _: &str) -> Option<egui::ColorImage> {
        None
    }
}

#[cfg(windows)]
use native::Loader;

#[cfg(windows)]
mod native {
    use super::{STORE, parse};
    use eframe::egui;
    use std::{
        mem::{size_of, zeroed},
        ptr::{null, null_mut},
    };
    use windows_sys::{
        Win32::{
            Graphics::Gdi::*,
            System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoTaskMemFree},
            UI::{
                Controls::{HIMAGELIST, ILD_TRANSPARENT, ImageList_GetIcon},
                Shell::*,
                WindowsAndMessaging::*,
            },
        },
        core::GUID,
    };

    const SIZE: usize = 48;
    const IMAGE_LIST: GUID = GUID::from_u128(0x46eb5926_582e_4017_9fdf_e8998daa0950);

    /// Reads icons through the Windows shell. Stays on the thread that created it.
    pub struct Loader {
        /// The shell's shared 48-pixel icons, kept until the app ends.
        icons: HIMAGELIST,
    }

    impl Loader {
        pub fn new() -> Self {
            let mut icons = null_mut();
            // SAFETY: COM stays initialized for this worker's lifetime, and the list
            // pointer is only used when the shell reports success.
            let found = unsafe {
                CoInitializeEx(null(), COINIT_APARTMENTTHREADED as u32);
                SHGetImageList(SHIL_EXTRALARGE as i32, &IMAGE_LIST, &mut icons) >= 0
            };
            Self {
                icons: if found { icons as HIMAGELIST } else { 0 as _ },
            }
        }

        pub fn load(&self, source: &str) -> Option<egui::ColorImage> {
            let (file, index) = parse(source)?;
            let wide: Vec<u16> = file.encode_utf16().chain(Some(0)).collect();
            let icon = index
                .and_then(|index| extract(&wide, index))
                .or_else(|| self.shell_icon(&wide, file.starts_with(STORE)))?;
            let image = render(icon);
            // SAFETY: both sources above hand over ownership of the icon.
            unsafe { DestroyIcon(icon) };
            image
        }

        /// The icon that Explorer shows for a file or Store app.
        fn shell_icon(&self, wide: &[u16], store: bool) -> Option<HICON> {
            if self.icons as usize == 0 {
                return None;
            }
            // SAFETY: `wide` ends with a zero, `info` outlives the calls, and the item
            // list is released after its only use.
            unsafe {
                let mut info: SHFILEINFOW = zeroed();
                let size = size_of::<SHFILEINFOW>() as u32;
                let found = if store {
                    let mut item = null_mut();
                    if SHParseDisplayName(wide.as_ptr(), null_mut(), &mut item, 0, null_mut()) < 0 {
                        return None;
                    }
                    let flags = SHGFI_PIDL | SHGFI_SYSICONINDEX;
                    let found = SHGetFileInfoW(item.cast(), 0, &mut info, size, flags);
                    CoTaskMemFree(item.cast());
                    found
                } else {
                    SHGetFileInfoW(wide.as_ptr(), 0, &mut info, size, SHGFI_SYSICONINDEX)
                };
                if found == 0 {
                    return None;
                }
                let icon = ImageList_GetIcon(self.icons, info.iIcon, ILD_TRANSPARENT);
                (!icon.is_null()).then_some(icon)
            }
        }
    }

    fn extract(wide: &[u16], index: i32) -> Option<HICON> {
        let mut icon = null_mut();
        // SAFETY: `wide` ends with a zero and `icon` outlives the call.
        let result = unsafe {
            SHDefExtractIconW(wide.as_ptr(), index, 0, &mut icon, null_mut(), SIZE as u32)
        };
        (result == 0 && !icon.is_null()).then_some(icon)
    }

    /// Draws the icon on black and on white. The difference gives the transparency of
    /// both modern icons and old ones that only have a mask.
    fn render(icon: HICON) -> Option<egui::ColorImage> {
        let black = draw(icon, 0)?;
        let white = draw(icon, 255)?;
        let rgba: Vec<u8> = black
            .as_chunks::<4>()
            .0
            .iter()
            .zip(white.as_chunks::<4>().0)
            .flat_map(|(black, white)| {
                let clear = (0..3).map(|i| white[i].saturating_sub(black[i])).min();
                let alpha = 255 - clear.unwrap_or(0);
                [2, 1, 0]
                    .map(|i| black[i].min(alpha))
                    .into_iter()
                    .chain([alpha])
            })
            .collect();
        // An icon that drew nothing is no better than none.
        rgba.iter()
            .any(|value| *value != 0)
            .then(|| egui::ColorImage::from_rgba_premultiplied([SIZE, SIZE], &rgba))
    }

    /// BGRA pixels of the icon on a plain background.
    fn draw(icon: HICON, background: u8) -> Option<Vec<u8>> {
        // SAFETY: each acquired resource is released before returning, and the pixels
        // are copied while the bitmap is alive.
        unsafe {
            let dc = CreateCompatibleDC(null_mut());
            if dc.is_null() {
                return None;
            }
            let mut info: BITMAPINFO = zeroed();
            info.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
            info.bmiHeader.biWidth = SIZE as i32;
            info.bmiHeader.biHeight = -(SIZE as i32);
            info.bmiHeader.biPlanes = 1;
            info.bmiHeader.biBitCount = 32;
            info.bmiHeader.biCompression = BI_RGB;
            let mut bits = null_mut();
            let bitmap = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
            if bitmap.is_null() {
                DeleteDC(dc);
                return None;
            }
            let old = SelectObject(dc, bitmap);
            let length = SIZE * SIZE * 4;
            bits.cast::<u8>().write_bytes(background, length);
            let size = SIZE as i32;
            let drawn = DrawIconEx(dc, 0, 0, icon, size, size, 0, null_mut(), DI_NORMAL);
            GdiFlush();
            let pixels = std::slice::from_raw_parts(bits.cast::<u8>(), length).to_vec();
            SelectObject(dc, old);
            DeleteObject(bitmap);
            DeleteDC(dc);
            (drawn != 0).then_some(pixels)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn reads_registered_icon_locations() {
        assert_eq!(parse(r"C:\A\a.exe"), Some((r"C:\A\a.exe", None)));
        assert_eq!(
            parse(r#""C:\A, B\a.exe",-12"#),
            Some((r"C:\A, B\a.exe", Some(-12)))
        );
        assert_eq!(parse(r"C:\A, B\a.ico"), Some((r"C:\A, B\a.ico", None)));
        assert_eq!(
            parse(r"shell:AppsFolder\A_1!App"),
            Some((r"shell:AppsFolder\A_1!App", None))
        );
        for other in [
            "",
            "a.exe",
            r"\\server\a.exe",
            "Unavailable: protected",
            r"C:\",
        ] {
            assert_eq!(parse(other), None, "{other}");
        }
    }

    #[test]
    fn picks_a_letter() {
        assert_eq!(initial("vijideck"), "V");
        assert_eq!(initial("[7-Zip]"), "7");
        assert_eq!(initial("--"), "?");
    }

    #[test]
    fn requests_each_icon_once_and_stays_bounded() {
        let mut cache = Cache::default();
        assert!(cache.get("0").1);
        cache.set("0", None);
        assert!(!cache.get("0").1, "a missing icon is not requested again");
        for index in 1..=CAPACITY {
            cache.get(&index.to_string());
        }
        assert_eq!((cache.slots.len(), cache.order.len()), (CAPACITY, CAPACITY));
        cache.set("0", None);
        assert!(!cache.slots.contains_key("0"));
    }

    #[cfg(windows)]
    #[test]
    fn loads_a_program_icon_with_transparency() {
        let loader = Loader::new();
        let windows = std::env::var("SystemRoot").unwrap();
        let shell = loader.load(&format!(r"{windows}\explorer.exe")).unwrap();
        let indexed = loader
            .load(&format!(r#""{windows}\explorer.exe",0"#))
            .unwrap();
        for image in [shell, indexed] {
            assert!(image.pixels.iter().any(|pixel| pixel.a() == 0));
            assert!(image.pixels.iter().any(|pixel| pixel.a() == 255));
        }
        assert!(
            loader
                .load(&format!(r"{windows}\vijideck-missing.exe"))
                .is_none()
        );
        assert!(
            loader
                .load(r"shell:AppsFolder\vijideck-missing!App")
                .is_none()
        );
    }
}
