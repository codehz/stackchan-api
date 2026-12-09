//! VGA still: JPEG stays in Rust. Preview, copy, and save never enter JS.
//!
//! Linux `Clipboard.writeImage` only decodes a base64 `data:` URI; a `blob:`
//! URL logs and drops. Copy builds that URI here and calls `set_clipboard_image`.

use std::path::PathBuf;
use std::sync::{Arc, LazyLock};

use nsh_core::element::ImageSrc;
use nsh_core::file_dialog::{FileFilter, SaveDialog};
use nsh_core::platform::clipboard;
use nsh_core::prelude::*;
use tokio::sync::watch;

use crate::media::{RgbaFrame, decode_jpeg};
use crate::session::hop_err;

#[derive(Clone)]
struct HeldStill {
    jpeg: Arc<[u8]>,
    frame: RgbaFrame,
}

fn slot() -> &'static watch::Sender<Option<HeldStill>> {
    static SLOT: LazyLock<watch::Sender<Option<HeldStill>>> =
        LazyLock::new(|| watch::channel(None).0);
    &SLOT
}

pub(crate) fn hold(jpeg: Vec<u8>) -> Result<(), JsError> {
    if jpeg.is_empty() {
        return Err(hop_err("camera"));
    }
    let frame = decode_jpeg(&jpeg).ok_or_else(|| hop_err("camera"))?;
    slot().send_replace(Some(HeldStill {
        jpeg: jpeg.into(),
        frame,
    }));
    Ok(())
}

fn held_jpeg() -> Result<Arc<[u8]>, JsError> {
    slot()
        .borrow()
        .as_ref()
        .map(|shot| Arc::clone(&shot.jpeg))
        .ok_or_else(|| hop_err("cmd"))
}

fn fs_err() -> JsError {
    JsError::Error("fs".to_owned()).with_code("fs")
}

fn with_jpeg_ext(path: PathBuf) -> PathBuf {
    match path.extension().and_then(|ext| ext.to_str()) {
        Some(ext) if ext.eq_ignore_ascii_case("jpg") || ext.eq_ignore_ascii_case("jpeg") => path,
        _ => path.with_extension("jpg"),
    }
}

/// VGA JPEG export: native save dialog and clipboard, no JS copies.
#[module]
pub struct Still;

#[module]
impl Still {
    /// Puts the held JPEG on the system clipboard as a `data:image/jpeg` URI
    /// (what Linux GDK actually writes). No-op error `cmd` if none is held.
    pub async fn copy() -> Result<(), JsError> {
        let jpeg = held_jpeg()?;
        set_clipboard_image(clipboard::data_uri("image/jpeg", jpeg.as_ref()));
        Ok(())
    }

    /// Native save dialog, then write the held JPEG. `null` if cancelled.
    pub async fn save(file_name: Option<String>) -> Result<Option<String>, JsError> {
        let jpeg = held_jpeg()?;
        let suggested = file_name
            .filter(|name| !name.trim().is_empty())
            .unwrap_or_else(|| "stackchan.jpg".to_owned());
        let picked = pick_save_path(
            SaveDialog::new()
                .title("Save snapshot")
                .file_name(suggested)
                .filter(FileFilter::new("JPEG", ["jpg", "jpeg"]))
                .button_label("Save"),
        )
        .await
        .map_err(|_| fs_err())?;
        let Some(path) = picked else {
            return Ok(None);
        };
        if !path.is_absolute() {
            return Err(fs_err());
        }
        let dest = with_jpeg_ext(path);
        let dest_s = dest.to_string_lossy().into_owned();
        match blocking(move || std::fs::write(&dest, jpeg.as_ref())).await {
            Ok(Ok(())) => Ok(Some(dest_s)),
            _ => Err(fs_err()),
        }
    }

    /// Drops the held still (Close).
    pub fn clear() {
        slot().send_replace(None);
    }
}

/// The props of [`StillJpeg`].
#[derive(Clone, PartialEq, Props)]
pub struct StillJpegProps {}

fn rgba_src(frame: Option<RgbaFrame>) -> ImageSrc {
    match frame {
        Some(frame) => ImageSrc::rgba(frame.width, frame.height, Arc::clone(&frame.pixels)),
        None => ImageSrc::from(""),
    }
}

/// VGA still preview. Pixels stay in Rust (`ImageSrc::rgba`).
#[component]
pub fn StillJpeg(_props: StillJpegProps, _cx: Scope<NoEvent>) -> impl IntoElement {
    let frame = signal(None::<RgbaFrame>);
    spawn({
        let frame = frame.clone();
        async move {
            let mut rx = slot().subscribe();
            loop {
                frame.set(rx.borrow().as_ref().map(|shot| shot.frame.clone()));
                if rx.changed().await.is_err() {
                    break;
                }
            }
        }
    });
    image(move || rgba_src(frame.get()))
        .w_full()
        .h_full()
        .object_fit(ResizeMode::Contain)
        .fade_duration(0.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_jpeg_extension() {
        assert_eq!(
            with_jpeg_ext(PathBuf::from("/tmp/a.JPG")),
            PathBuf::from("/tmp/a.JPG")
        );
        assert_eq!(
            with_jpeg_ext(PathBuf::from("/tmp/a.jpeg")),
            PathBuf::from("/tmp/a.jpeg")
        );
    }

    #[test]
    fn adds_jpg_when_missing() {
        assert_eq!(
            with_jpeg_ext(PathBuf::from("/tmp/shot")),
            PathBuf::from("/tmp/shot.jpg")
        );
        assert_eq!(
            with_jpeg_ext(PathBuf::from("/tmp/shot.png")),
            PathBuf::from("/tmp/shot.jpg")
        );
    }
}
