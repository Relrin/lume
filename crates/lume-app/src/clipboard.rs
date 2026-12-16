//! The system clipboard.
//!
//! The webview reaches the clipboard through the core, not through the browser's own
//! interface, which asks the user for permission in ways a terminal cannot explain.
//!
//! One thread owns the clipboard for as long as the application runs. On some systems
//! the contents of the clipboard live in the program that put them there, so a handle
//! that was dropped after each write would take the text with it.
//!
//! A picture on the clipboard (a screenshot) is not pasted as text: a coding agent in a
//! terminal takes it as a file, so it is saved as one and its path is what is pasted.

use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tokio::sync::oneshot;

use crate::error::CommandError;

/// A picture as the clipboard gave it: rows of RGBA pixels.
struct Picture {
    width: usize,
    height: usize,
    rgba: Vec<u8>,
}

enum Request {
    Read(oneshot::Sender<Result<Option<String>, String>>),
    Write(String, oneshot::Sender<Result<(), String>>),
    Picture(oneshot::Sender<Result<Option<Picture>, String>>),
}

/// The folder pasted pictures are saved in, under the system's temporary folder.
const PICTURES_FOLDER: &str = "lume-pasted";

/// How long a saved picture is kept: long enough for the agent to read it.
const PICTURES_KEPT: Duration = Duration::from_secs(24 * 60 * 60);

/// The way to the thread that owns the clipboard.
#[derive(Clone)]
pub struct ClipboardThread {
    requests: mpsc::Sender<Request>,
}

impl ClipboardThread {
    /// Starts the thread. The clipboard itself is opened when it is first asked for.
    pub fn start() -> Self {
        let (requests, queued) = mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("clipboard".to_owned())
            .spawn(move || serve(&queued));
        if let Err(error) = spawned {
            // Requests then fail one by one, which says more than failing to start.
            tracing::error!(%error, "the clipboard thread did not start");
        }
        Self { requests }
    }

    /// The text on the clipboard, or `None` when it holds no text.
    pub async fn read(&self) -> Result<Option<String>, CommandError> {
        let (reply, answered) = oneshot::channel();
        self.ask(Request::Read(reply), answered).await
    }

    /// Puts text on the clipboard, replacing what was there.
    pub async fn write(&self, text: String) -> Result<(), CommandError> {
        let (reply, answered) = oneshot::channel();
        self.ask(Request::Write(text, reply), answered).await
    }

    /// Saves the picture on the clipboard as a PNG file and gives its path, or `None`
    /// when the clipboard holds no picture.
    pub async fn save_picture(&self) -> Result<Option<PathBuf>, CommandError> {
        let (reply, answered) = oneshot::channel();
        let Some(picture) = self.ask(Request::Picture(reply), answered).await? else {
            return Ok(None);
        };
        let folder = std::env::temp_dir().join(PICTURES_FOLDER);
        tokio::task::spawn_blocking(move || save_png(&folder, &picture))
            .await
            .map_err(|error| CommandError::internal(error.to_string()))?
            .map(Some)
            .map_err(|error| {
                CommandError::internal(format!("the picture could not be saved: {error}"))
            })
    }

    async fn ask<T>(
        &self,
        request: Request,
        answered: oneshot::Receiver<Result<T, String>>,
    ) -> Result<T, CommandError> {
        let gone = || CommandError::internal("the clipboard is not available");
        self.requests.send(request).map_err(|_| gone())?;
        answered
            .await
            .map_err(|_| gone())?
            .map_err(CommandError::internal)
    }
}

fn serve(queued: &mpsc::Receiver<Request>) {
    let mut clipboard: Option<arboard::Clipboard> = None;
    while let Ok(request) = queued.recv() {
        // Opened on demand, and again after a failure: a clipboard that was not there
        // when the application started may be there now.
        let opened = match &mut clipboard {
            Some(open) => Ok(open),
            None => arboard::Clipboard::new().map(|open| clipboard.insert(open)),
        };
        match (request, opened) {
            (Request::Read(reply), Ok(open)) => {
                let text = match open.get_text() {
                    Ok(text) => Ok(Some(text)),
                    // Empty, or holding something that is not text.
                    Err(arboard::Error::ContentNotAvailable) => Ok(None),
                    Err(error) => Err(error.to_string()),
                };
                let _ = reply.send(text);
            }
            (Request::Write(text, reply), Ok(open)) => {
                let _ = reply.send(open.set_text(text).map_err(|error| error.to_string()));
            }
            (Request::Picture(reply), Ok(open)) => {
                let picture = match open.get_image() {
                    Ok(image) => Ok(Some(Picture {
                        width: image.width,
                        height: image.height,
                        rgba: image.bytes.into_owned(),
                    })),
                    Err(arboard::Error::ContentNotAvailable) => Ok(None),
                    Err(error) => Err(error.to_string()),
                };
                let _ = reply.send(picture);
            }
            (Request::Picture(reply), Err(error)) => {
                let _ = reply.send(Err(error.to_string()));
            }
            (Request::Read(reply), Err(error)) => {
                let _ = reply.send(Err(error.to_string()));
            }
            (Request::Write(_, reply), Err(error)) => {
                let _ = reply.send(Err(error.to_string()));
            }
        }
    }
}

/// Writes a picture into `folder` as a PNG file named for the moment it was pasted, and
/// clears out the pictures pasted long enough ago.
fn save_png(folder: &Path, picture: &Picture) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(folder)?;
    forget_old(folder);
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let path = folder.join(format!("pasted-{}.png", now.as_millis()));
    let width = u32::try_from(picture.width).map_err(std::io::Error::other)?;
    let height = u32::try_from(picture.height).map_err(std::io::Error::other)?;
    let file = std::io::BufWriter::new(std::fs::File::create(&path)?);
    let mut encoder = png::Encoder::new(file, width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().map_err(std::io::Error::other)?;
    writer
        .write_image_data(&picture.rgba)
        .map_err(std::io::Error::other)?;
    writer.finish().map_err(std::io::Error::other)?;
    Ok(path)
}

/// Removes the pictures in `folder` older than `PICTURES_KEPT`. What cannot be removed
/// now is tried again at the next paste.
fn forget_old(folder: &Path) {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return;
    };
    for entry in entries.flatten() {
        let old = entry
            .metadata()
            .and_then(|meta| meta.modified())
            .ok()
            .and_then(|modified| modified.elapsed().ok())
            .is_some_and(|age| age > PICTURES_KEPT);
        let ours = entry.file_name().to_string_lossy().ends_with(".png");
        if old && ours {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_picture_is_saved_as_a_png_that_reads_back() {
        let folder = std::env::temp_dir().join(format!("lume-pasted-test-{}", std::process::id()));
        let picture = Picture {
            width: 2,
            height: 1,
            rgba: vec![255, 0, 0, 255, 0, 0, 255, 128],
        };
        let path = save_png(&folder, &picture).expect("saved");
        let decoder = png::Decoder::new(std::io::BufReader::new(
            std::fs::File::open(&path).expect("opened"),
        ));
        let mut reader = decoder.read_info().expect("a PNG");
        let mut pixels = vec![0; reader.output_buffer_size().expect("sized")];
        let frame = reader.next_frame(&mut pixels).expect("a frame");
        assert_eq!((frame.width, frame.height), (2, 1));
        assert_eq!(&pixels[..frame.buffer_size()], &picture.rgba[..]);
        let _ = std::fs::remove_dir_all(&folder);
    }
}
