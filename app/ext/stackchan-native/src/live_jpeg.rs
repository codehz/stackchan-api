//! Live JPEG preview. Pixels stay in Rust (`ImageSrc::rgba`); no JS copies.
//!
//! Two stacked `<image>`s, never remounted. Linux `image::set` drops the
//! current texture on every new `ImageSrc::rgba` (unique `rgba_key`), so a
//! single `dynamic(image)` flashes the muted parent between frames. New
//! pixels go to the lower layer; `on_load` raises it. GPU views are out
//! (Linux GSK/wgpu). Canvas `draw_image` is URI-only and cannot take an
//! RGBA buffer.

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

fn blank_src() -> ImageSrc {
    static BLANK: std::sync::LazyLock<ImageSrc> =
        std::sync::LazyLock::new(|| ImageSrc::rgba(1, 1, [0u8; 4]));
    BLANK.clone()
}

fn rgba_src(frame: Option<RgbaFrame>) -> ImageSrc {
    match frame {
        Some(frame) => ImageSrc::rgba(frame.width, frame.height, Arc::clone(&frame.pixels)),
        None => blank_src(),
    }
}

fn frame_layer(
    slot: Signal<Option<RgbaFrame>>,
    front_a: Signal<bool>,
    is_a: bool,
) -> impl IntoElement {
    let src_slot = slot.clone();
    let load_slot = slot;
    let z_front = front_a.clone();
    let load_front = front_a;
    image(move || rgba_src(src_slot.get()))
        .absolute()
        .inset_0()
        .w_full()
        .h_full()
        .object_fit(ResizeMode::Contain)
        .fade_duration(0.0)
        .z_index(move || i32::from(z_front.get() == is_a))
        .on_load(move |_: &Size<DevicePixels>| {
            if load_slot.get().is_some() && load_front.get() != is_a {
                load_front.set(is_a);
            }
        })
}

/// Live QVGA preview. Contained in the slot (letterboxed, never cropped).
/// Empty while down, capturing, or between frames.
#[component]
pub fn LiveJpeg(_props: LiveJpegProps, _cx: Scope<NoEvent>) -> impl IntoElement {
    let slot_a = signal(None::<RgbaFrame>);
    let slot_b = signal(None::<RgbaFrame>);
    let front_a = signal(true);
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
            let slot_a = slot_a.clone();
            let slot_b = slot_b.clone();
            let front_a = front_a.clone();
            async move {
                let mut rx = media.subscribe_decoded();
                loop {
                    let next = rx.borrow().clone();
                    if next.is_none() {
                        slot_a.set(None);
                        slot_b.set(None);
                        front_a.set(true);
                    } else if front_a.get() {
                        slot_b.set(next);
                    } else {
                        slot_a.set(next);
                    }
                    if rx.changed().await.is_err() {
                        break;
                    }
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
        .h_full()
        .overflow_hidden()
        .bg(AdaptiveColor::rgb(0x000000, 0x000000))
        .child(frame_layer(slot_a, front_a.clone(), true))
        .child(frame_layer(slot_b, front_a, false))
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
