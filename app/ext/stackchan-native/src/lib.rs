//! App-owned nshm (`nsh.json` `"dependencies"`): TSX imports `stackchan-native`.
//!
//! Hop I/O is [`session::Session`] over `stackchan-link`. Do not depend on
//! WebRTC. Keep `nsh-core` at the CLI's 0.9.0.

#[cfg(target_os = "android")]
mod android_audio;
mod health;
mod live_jpeg;
mod media;
mod pcm;
mod pcm_io;
mod runtime;
mod session;
mod still;

use nsh_base::theme;
use nsh_core::prelude::*;

pub use health::{Audio, Health, Pose, Power, Wifi};
pub use live_jpeg::LiveJpeg;
pub use pcm_io::PcmIo;
pub use session::Session;
pub use still::StillJpeg;

/// What the nshm exports to TSX, imported from `stackchan-native`.
#[native_module("stackchan-native")]
fn native(registry: &mut Registry) {
    registry
        .register::<Badge>()
        .register::<LiveJpeg>()
        .register::<PcmIo>()
        .register::<StillJpeg>()
        .class::<Session>()
        .module::<still::Still>();
}

/// The props of [`Badge`].
#[derive(Debug, Clone, PartialEq, Props)]
pub struct BadgeProps {
    /// The text.
    pub label: Prop<SharedString>,
}

/// The events of a [`Badge`].
#[derive(Debug, Clone, PartialEq, Event)]
pub enum BadgeEvent {
    /// The badge was pressed.
    Press,
}

/// A pill with a label; pressing it reports `onPress`.
#[component]
pub fn Badge(props: BadgeProps, cx: Scope<BadgeEvent>) -> impl IntoElement {
    view()
        .px_4()
        .py_2()
        .rounded_full()
        .bg(move || theme().primary)
        .active(|s| s.bg(move || theme().primary.opacity(0.9)))
        .on_press(move || cx.emit(BadgeEvent::Press))
        .child(text(props.label).text_color(move || theme().primary_foreground))
}
