//! The clipboard of a craft program on Bramble.
//!
//! The desktop's clipboard holds text. A copy puts its text there and keeps every other kind
//! (formatting, pictures, the program's own) in the program, where a paste finds them for as long
//! as the desktop still holds the text of that copy.

use std::path::PathBuf;
use std::sync::{Mutex, PoisonError};

use craft::platform::clipboard::{BITMAP, ClipboardBackend, ClipboardError, ClipboardImage, Flavor, RGBA8, TEXT};

struct Held {
    flavors: Vec<Flavor>,
    text: String,
}

static HELD: Mutex<Option<Held>> = Mutex::new(None);

type Decode = Box<dyn Fn(&[u8]) -> Option<ClipboardImage> + Send>;

#[derive(Default)]
pub struct SystemClipboard {
    decode: Option<Decode>,
}

fn find<'a>(flavors: &'a [Flavor], mime: &str) -> Option<&'a Flavor> {
    flavors.iter().find(|f| if mime == BITMAP { f.mime.starts_with("image/") } else { f.mime == mime })
}

impl SystemClipboard {
    pub fn new() -> Self {
        Self::default()
    }

    #[allow(dead_code)]
    pub fn decoder(mut self, decode: impl Fn(&[u8]) -> Option<ClipboardImage> + Send + 'static) -> Self {
        self.decode = Some(Box::new(decode));
        self
    }

    /// Runs `f` on this program's last copy, or on nothing once another program has copied.
    fn held<T>(f: impl FnOnce(&[Flavor]) -> T) -> T {
        let text = bramble_gui::window::clipboard();
        let mut held = HELD.lock().unwrap_or_else(PoisonError::into_inner);
        if held.as_ref().is_some_and(|h| h.text != text) {
            *held = None;
        }
        match &*held {
            Some(h) => f(&h.flavors),
            None if text.is_empty() => f(&[]),
            None => f(&[Flavor::text(&text)]),
        }
    }
}

impl ClipboardBackend for SystemClipboard {
    fn write(&mut self, flavors: &[Flavor]) -> Result<usize, ClipboardError> {
        let text = find(flavors, TEXT).map(|f| String::from_utf8_lossy(&f.data).into_owned()).unwrap_or_default();
        let mut held = HELD.lock().unwrap_or_else(PoisonError::into_inner);
        bramble_gui::window::set_clipboard(&text);
        // Read back: the desktop may keep less than it was given.
        *held = Some(Held { flavors: flavors.to_vec(), text: bramble_gui::window::clipboard() });
        Ok(0)
    }

    fn read(&mut self, mimes: &[&str], limit: u64) -> Result<Option<Flavor>, ClipboardError> {
        let found = Self::held(|flavors| mimes.iter().find_map(|mime| find(flavors, mime)).cloned());
        match found {
            Some(f) if f.data.len() as u64 > limit => Err(ClipboardError::TooLarge { limit }),
            f => Ok(f),
        }
    }

    fn read_image(&mut self, limit: u64) -> Result<Option<ClipboardImage>, ClipboardError> {
        let (pixels, png) = Self::held(|f| (find(f, RGBA8).cloned(), find(f, "image/png").cloned()));
        let image = pixels.and_then(|f| f.rgba8_image()).or_else(|| self.decode.as_ref()?(&png?.data));
        match image {
            Some(i) if i.rgba.len() as u64 > limit => Err(ClipboardError::TooLarge { limit }),
            i => Ok(i),
        }
    }

    fn read_files(&mut self, _limit: usize) -> Result<Option<Vec<PathBuf>>, ClipboardError> {
        Ok(None)
    }

    fn has(&mut self, mimes: &[&str]) -> bool {
        Self::held(|flavors| mimes.iter().any(|mime| find(flavors, mime).is_some()))
    }

    fn formats(&mut self) -> Vec<String> {
        Self::held(|flavors| flavors.iter().map(|f| f.mime.to_string()).collect())
    }

    fn owns(&mut self) -> Option<bool> {
        let text = bramble_gui::window::clipboard();
        Some(HELD.lock().unwrap_or_else(PoisonError::into_inner).as_ref().is_some_and(|h| h.text == text))
    }
}
