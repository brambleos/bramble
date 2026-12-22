//! The interface of arboard 3.7 on Bramble's clipboard.
//!
//! The desktop's clipboard holds text and nothing else. Every other kind answers as arboard does
//! for a clipboard that lacks it, and writing one is an error the program can show.

use bramble_gui::window;
use std::borrow::Cow;
use std::path::{Path, PathBuf};

#[non_exhaustive]
#[derive(Debug)]
pub enum Error {
    ContentNotAvailable,
    ClipboardNotSupported,
    ClipboardOccupied,
    ConversionFailure,
    Unknown { description: String },
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::ContentNotAvailable => f.write_str("the clipboard holds nothing of this kind"),
            Error::ClipboardNotSupported => f.write_str("Bramble's clipboard holds text only"),
            Error::ClipboardOccupied => f.write_str("the clipboard is busy"),
            Error::ConversionFailure => f.write_str("the clipboard's contents could not be converted"),
            Error::Unknown { description } => f.write_str(description),
        }
    }
}

impl std::error::Error for Error {}

#[cfg(feature = "image-data")]
#[derive(Debug, Clone)]
pub struct ImageData<'a> {
    pub width: usize,
    pub height: usize,
    pub bytes: Cow<'a, [u8]>,
}

#[cfg(feature = "image-data")]
impl ImageData<'_> {
    pub fn into_owned_bytes(self) -> Cow<'static, [u8]> {
        self.bytes.into_owned().into()
    }

    pub fn to_owned_img(&self) -> ImageData<'static> {
        ImageData { width: self.width, height: self.height, bytes: self.bytes.clone().into_owned().into() }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinuxClipboardKind {
    Clipboard,
    Primary,
    Secondary,
}

pub struct Clipboard(());

impl Clipboard {
    pub fn new() -> Result<Self, Error> {
        Ok(Clipboard(()))
    }

    pub fn get_text(&mut self) -> Result<String, Error> {
        self.get().text()
    }

    pub fn set_text<'a, T: Into<Cow<'a, str>>>(&mut self, text: T) -> Result<(), Error> {
        self.set().text(text)
    }

    pub fn set_html<'a, T: Into<Cow<'a, str>>>(&mut self, html: T, alt_text: Option<T>) -> Result<(), Error> {
        self.set().html(html, alt_text)
    }

    #[cfg(feature = "image-data")]
    pub fn get_image(&mut self) -> Result<ImageData<'static>, Error> {
        self.get().image()
    }

    #[cfg(feature = "image-data")]
    pub fn set_image(&mut self, image: ImageData<'_>) -> Result<(), Error> {
        self.set().image(image)
    }

    pub fn clear(&mut self) -> Result<(), Error> {
        self.clear_with().default()
    }

    pub fn clear_with(&mut self) -> Clear<'_> {
        Clear(self, LinuxClipboardKind::Clipboard)
    }

    pub fn get(&mut self) -> Get<'_> {
        Get(self, LinuxClipboardKind::Clipboard)
    }

    pub fn set(&mut self) -> Set<'_> {
        Set(self, LinuxClipboardKind::Clipboard)
    }
}

/// Bramble has no selection that is pasted with the middle button; a request for it is refused.
fn regular(kind: LinuxClipboardKind) -> Result<(), Error> {
    if kind == LinuxClipboardKind::Clipboard { Ok(()) } else { Err(Error::ClipboardNotSupported) }
}

#[must_use]
pub struct Get<'c>(#[allow(dead_code)] &'c mut Clipboard, LinuxClipboardKind);

impl Get<'_> {
    pub fn text(self) -> Result<String, Error> {
        regular(self.1)?;
        let text = window::clipboard();
        if text.is_empty() { Err(Error::ContentNotAvailable) } else { Ok(text) }
    }

    #[cfg(feature = "image-data")]
    pub fn image(self) -> Result<ImageData<'static>, Error> {
        Err(Error::ContentNotAvailable)
    }

    pub fn html(self) -> Result<String, Error> {
        Err(Error::ContentNotAvailable)
    }

    pub fn file_list(self) -> Result<Vec<PathBuf>, Error> {
        Err(Error::ContentNotAvailable)
    }
}

#[must_use]
pub struct Set<'c>(#[allow(dead_code)] &'c mut Clipboard, LinuxClipboardKind);

impl Set<'_> {
    pub fn text<'a, T: Into<Cow<'a, str>>>(self, text: T) -> Result<(), Error> {
        regular(self.1)?;
        window::set_clipboard(&text.into());
        Ok(())
    }

    /// The plain text that goes with the HTML is kept.
    pub fn html<'a, T: Into<Cow<'a, str>>>(self, _html: T, alt_text: Option<T>) -> Result<(), Error> {
        match alt_text {
            Some(text) => self.text(text),
            None => Err(Error::ClipboardNotSupported),
        }
    }

    #[cfg(feature = "image-data")]
    pub fn image(self, _image: ImageData<'_>) -> Result<(), Error> {
        Err(Error::ClipboardNotSupported)
    }

    pub fn file_list(self, _files: &[impl AsRef<Path>]) -> Result<(), Error> {
        Err(Error::ClipboardNotSupported)
    }
}

#[must_use]
pub struct Clear<'c>(#[allow(dead_code)] &'c mut Clipboard, LinuxClipboardKind);

impl Clear<'_> {
    pub fn default(self) -> Result<(), Error> {
        regular(self.1)?;
        window::set_clipboard("");
        Ok(())
    }
}

pub trait GetExtLinux {
    fn clipboard(self, kind: LinuxClipboardKind) -> Self;
}

impl GetExtLinux for Get<'_> {
    fn clipboard(self, kind: LinuxClipboardKind) -> Self {
        Get(self.0, kind)
    }
}

pub trait SetExtLinux {
    fn wait(self) -> Self;
    fn clipboard(self, kind: LinuxClipboardKind) -> Self;
}

impl SetExtLinux for Set<'_> {
    /// The desktop keeps the text, so there is nothing to wait for.
    fn wait(self) -> Self {
        self
    }

    fn clipboard(self, kind: LinuxClipboardKind) -> Self {
        Set(self.0, kind)
    }
}

pub trait ClearExtLinux {
    fn clipboard(self, kind: LinuxClipboardKind) -> Result<(), Error>;
}

impl ClearExtLinux for Clear<'_> {
    fn clipboard(self, kind: LinuxClipboardKind) -> Result<(), Error> {
        Clear(self.0, kind).default()
    }
}
