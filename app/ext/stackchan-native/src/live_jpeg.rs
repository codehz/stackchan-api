//! Live JPEG preview. Pixels stay in Rust (`ImageSrc::rgba`); no JS copies.

use std::sync::Arc;

use nsh_base::theme;
use nsh_core::element::desktop::current_window;
use nsh_core::element::{ImageSrc, Lifecycle};
use nsh_core::prelude::*;

use crate::media::RgbaFrame;
use crate::session::active_media;

/// The props of [`LiveJpeg`].
#[derive(Clone, PartialEq, Props)]
pub struct LiveJpegProps {}

/// Live QVGA preview. Empty while down, capturing, or between frames.
#[component]
pub fn LiveJpeg(_props: LiveJpegProps, _cx: Scope<NoEvent>) -> impl IntoElement {
    let frame = signal(None::<RgbaFrame>);
    let capturing = signal(false);
    if let Some(media) = active_media() {
        media.add_view();
        cleanup({
            let media = Arc::clone(&media);
            move || media.remove_view()
        });

        effect({
            let media = Arc::clone(&media);
            move || {
                let visible = lifecycle() != Lifecycle::Background
                    && current_window().state().is_none_or(|state| state.visible);
                media.set_visible(visible);
            }
        });

        spawn({
            let media = Arc::clone(&media);
            let frame = frame.clone();
            async move {
                let mut rx = media.subscribe_decoded();
                frame.set(rx.borrow().clone());
                loop {
                    if rx.changed().await.is_err() {
                        break;
                    }
                    frame.set(rx.borrow().clone());
                }
            }
        });
        spawn({
            let media = Arc::clone(&media);
            let capturing = capturing.clone();
            async move {
                let mut rx = media.subscribe_capturing();
                capturing.set(*rx.borrow());
                loop {
                    if rx.changed().await.is_err() {
                        break;
                    }
                    capturing.set(*rx.borrow());
                }
            }
        });
    }

    view()
        .relative()
        .w_full()
        .aspect_ratio(4.0 / 3.0)
        .overflow_hidden()
        .rounded_lg()
        .bg(move || theme().muted)
        .child(dynamic({
            let frame = frame.clone();
            move || match frame.get() {
                Some(frame) => image(ImageSrc::rgba(
                    frame.width,
                    frame.height,
                    Arc::clone(&frame.pixels),
                ))
                .w_full()
                .h_full()
                .into_element(),
                None => view().w_full().h_full().into_element(),
            }
        }))
        .child(when(
            move || capturing.get(),
            || {
                text("拍照中")
                    .absolute()
                    .px_3()
                    .py_1()
                    .rounded_md()
                    .bg(move || theme().background.opacity(0.8))
                    .text_color(move || theme().foreground)
            },
        ))
}
