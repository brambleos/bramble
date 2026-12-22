//! The interface of rfd 0.17 on the dialogs of bramble-egui.

use bramble_egui::dialog::{self, Files, Kind, Message};
use raw_window_handle::{HasDisplayHandle, HasWindowHandle};
use std::fmt::{Display, Formatter};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};

/// An answer that comes later, from the thread that shows the windows.
struct Later<T>(Arc<Mutex<(Option<T>, Option<Waker>)>>);

impl<T: Send + 'static> Later<T> {
    fn new() -> (Later<T>, Box<dyn FnOnce(T) + Send>) {
        let slot = Arc::new(Mutex::new((None, None)));
        let given = slot.clone();
        let give = Box::new(move |v| {
            let waker: Option<Waker> = {
                let mut s = given.lock().unwrap();
                s.0 = Some(v);
                s.1.take()
            };
            if let Some(w) = waker {
                w.wake();
            }
        });
        (Later(slot), give)
    }
}

impl<T> Future for Later<T> {
    type Output = T;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<T> {
        let mut s = self.0.lock().unwrap();
        match s.0.take() {
            Some(v) => Poll::Ready(v),
            None => {
                s.1 = Some(cx.waker().clone());
                Poll::Pending
            }
        }
    }
}

#[derive(Default, Debug, Clone)]
pub struct FileDialog {
    filters: Vec<(String, Vec<String>)>,
    directory: Option<PathBuf>,
    name: Option<String>,
    title: Option<String>,
}

impl FileDialog {
    pub fn new() -> Self {
        Default::default()
    }

    pub fn add_filter(mut self, name: impl Into<String>, extensions: &[impl ToString]) -> Self {
        self.filters.push((name.into(), extensions.iter().map(ToString::to_string).collect()));
        self
    }

    pub fn set_directory<P: AsRef<Path>>(mut self, path: P) -> Self {
        let path = path.as_ref();
        self.directory = (!path.as_os_str().is_empty()).then(|| path.to_path_buf());
        self
    }

    pub fn set_file_name(mut self, file_name: impl Into<String>) -> Self {
        self.name = Some(file_name.into());
        self
    }

    pub fn set_title(mut self, title: impl Into<String>) -> Self {
        self.title = Some(title.into());
        self
    }

    /// A dialog is in front of all windows of its program; it needs no parent.
    pub fn set_parent<W: HasWindowHandle + HasDisplayHandle + ?Sized>(self, _parent: &W) -> Self {
        self
    }

    pub fn set_can_create_directories(self, _can: bool) -> Self {
        self
    }

    fn files(self, kind: Kind) -> Files {
        Files { kind, title: self.title, directory: self.directory, name: self.name, filters: self.filters }
    }

    fn ask(self, kind: Kind) -> Option<Vec<PathBuf>> {
        dialog::files(self.files(kind))
    }

    pub fn pick_file(self) -> Option<PathBuf> {
        self.ask(Kind::Open)?.pop()
    }

    pub fn pick_files(self) -> Option<Vec<PathBuf>> {
        self.ask(Kind::OpenMany)
    }

    pub fn pick_folder(self) -> Option<PathBuf> {
        self.ask(Kind::Folder)?.pop()
    }

    pub fn pick_folders(self) -> Option<Vec<PathBuf>> {
        self.ask(Kind::Folder)
    }

    pub fn save_file(self) -> Option<PathBuf> {
        self.ask(Kind::Save)?.pop()
    }
}

#[derive(Default, Debug, Clone)]
pub struct AsyncFileDialog(FileDialog);

impl AsyncFileDialog {
    pub fn new() -> Self {
        Default::default()
    }

    pub fn add_filter(self, name: impl Into<String>, extensions: &[impl ToString]) -> Self {
        Self(self.0.add_filter(name, extensions))
    }

    pub fn set_directory<P: AsRef<Path>>(self, path: P) -> Self {
        Self(self.0.set_directory(path))
    }

    pub fn set_file_name(self, file_name: impl Into<String>) -> Self {
        Self(self.0.set_file_name(file_name))
    }

    pub fn set_title(self, title: impl Into<String>) -> Self {
        Self(self.0.set_title(title))
    }

    pub fn set_parent<W: HasWindowHandle + HasDisplayHandle + ?Sized>(self, parent: &W) -> Self {
        Self(self.0.set_parent(parent))
    }

    pub fn set_can_create_directories(self, can: bool) -> Self {
        Self(self.0.set_can_create_directories(can))
    }

    /// The dialog opens when the answer is first waited for, on whichever thread that is.
    fn ask(self, kind: Kind) -> impl Future<Output = Option<Vec<FileHandle>>> + Send {
        let files = self.0.files(kind);
        async move {
            let (later, give) = Later::new();
            dialog::files_then(files, give);
            Some(later.await?.into_iter().map(FileHandle).collect())
        }
    }

    pub fn pick_file(self) -> impl Future<Output = Option<FileHandle>> + Send {
        let f = self.ask(Kind::Open);
        async move { f.await?.pop() }
    }

    pub fn pick_files(self) -> impl Future<Output = Option<Vec<FileHandle>>> + Send {
        self.ask(Kind::OpenMany)
    }

    pub fn pick_folder(self) -> impl Future<Output = Option<FileHandle>> + Send {
        let f = self.ask(Kind::Folder);
        async move { f.await?.pop() }
    }

    pub fn pick_folders(self) -> impl Future<Output = Option<Vec<FileHandle>>> + Send {
        self.ask(Kind::Folder)
    }

    pub fn save_file(self) -> impl Future<Output = Option<FileHandle>> + Send {
        let f = self.ask(Kind::Save);
        async move { f.await?.pop() }
    }
}

#[derive(Debug, Clone)]
pub struct FileHandle(PathBuf);

impl FileHandle {
    pub fn file_name(&self) -> String {
        self.0.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
    }

    pub fn path(&self) -> &Path {
        &self.0
    }

    pub async fn read(&self) -> Vec<u8> {
        std::fs::read(&self.0).unwrap()
    }

    pub async fn write(&self, data: &[u8]) -> std::io::Result<()> {
        std::fs::write(&self.0, data)
    }
}

impl From<PathBuf> for FileHandle {
    fn from(path: PathBuf) -> Self {
        Self(path)
    }
}

impl From<FileHandle> for PathBuf {
    fn from(f: FileHandle) -> Self {
        f.0
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub enum MessageLevel {
    #[default]
    Info,
    Warning,
    Error,
}

#[derive(Debug, Clone, Default)]
pub enum MessageButtons {
    #[default]
    Ok,
    OkCancel,
    YesNo,
    YesNoCancel,
    OkCustom(String),
    OkCancelCustom(String, String),
    YesNoCancelCustom(String, String, String),
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub enum MessageDialogResult {
    Yes,
    No,
    Ok,
    #[default]
    Cancel,
    Custom(String),
}

impl Display for MessageDialogResult {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Yes => f.write_str("Yes"),
            Self::No => f.write_str("No"),
            Self::Ok => f.write_str("Ok"),
            Self::Cancel => f.write_str("Cancel"),
            Self::Custom(c) => write!(f, "Custom({c})"),
        }
    }
}

#[derive(Default, Debug, Clone)]
pub struct MessageDialog {
    title: String,
    text: String,
    buttons: MessageButtons,
}

impl MessageDialog {
    pub fn new() -> Self {
        Default::default()
    }

    pub fn set_level(self, _level: MessageLevel) -> Self {
        self
    }

    pub fn set_title(mut self, text: impl Into<String>) -> Self {
        self.title = text.into();
        self
    }

    pub fn set_description(mut self, text: impl Into<String>) -> Self {
        self.text = text.into();
        self
    }

    pub fn set_buttons(mut self, buttons: MessageButtons) -> Self {
        self.buttons = buttons;
        self
    }

    pub fn set_parent<W: HasWindowHandle + HasDisplayHandle + ?Sized>(self, _parent: &W) -> Self {
        self
    }

    fn split(self) -> (Message, Vec<MessageDialogResult>) {
        use MessageDialogResult::{Cancel, Custom, No, Ok, Yes};
        let s = |v: &str| v.to_owned();
        let own = |v: Vec<String>| v.into_iter().map(|l| (l.clone(), Custom(l))).collect::<Vec<_>>();
        let list = match self.buttons {
            MessageButtons::Ok => vec![(s("OK"), Ok)],
            MessageButtons::OkCancel => vec![(s("OK"), Ok), (s("Cancel"), Cancel)],
            MessageButtons::YesNo => vec![(s("Yes"), Yes), (s("No"), No)],
            MessageButtons::YesNoCancel => vec![(s("Yes"), Yes), (s("No"), No), (s("Cancel"), Cancel)],
            MessageButtons::OkCustom(a) => own(vec![a]),
            MessageButtons::OkCancelCustom(a, b) => own(vec![a, b]),
            MessageButtons::YesNoCancelCustom(a, b, c) => own(vec![a, b, c]),
        };
        let (buttons, results) = list.into_iter().unzip();
        (Message { title: self.title, text: self.text, buttons }, results)
    }

    pub fn show(self) -> MessageDialogResult {
        let (m, mut results) = self.split();
        results.swap_remove(dialog::message(m))
    }
}

#[derive(Default, Debug, Clone)]
pub struct AsyncMessageDialog(MessageDialog);

impl AsyncMessageDialog {
    pub fn new() -> Self {
        Default::default()
    }

    pub fn set_level(self, level: MessageLevel) -> Self {
        Self(self.0.set_level(level))
    }

    pub fn set_title(self, text: impl Into<String>) -> Self {
        Self(self.0.set_title(text))
    }

    pub fn set_description(self, text: impl Into<String>) -> Self {
        Self(self.0.set_description(text))
    }

    pub fn set_buttons(self, buttons: MessageButtons) -> Self {
        Self(self.0.set_buttons(buttons))
    }

    pub fn set_parent<W: HasWindowHandle + HasDisplayHandle + ?Sized>(self, parent: &W) -> Self {
        Self(self.0.set_parent(parent))
    }

    pub fn show(self) -> impl Future<Output = MessageDialogResult> + Send {
        let (m, mut results) = self.0.split();
        async move {
            let (later, give) = Later::new();
            dialog::message_then(m, give);
            results.swap_remove(later.await)
        }
    }
}
