//! Local listen holder. Capture follows [`crate::session::Session::ptt`].

use std::sync::Arc;

use nsh_core::element::Lifecycle;
use nsh_core::element::desktop::current_window;
use nsh_core::prelude::*;

use crate::session::active_media;

/// The props of [`PcmIo`].
#[derive(Clone, PartialEq, Props)]
pub struct PcmIoProps {
    /// When true, hop uplink is not played (10 s media grace still applies).
    pub muted: Prop<bool>,
}

/// Hold listen + local cpal. No on-screen chrome.
#[component]
pub fn PcmIo(props: PcmIoProps, _cx: Scope<NoEvent>) -> impl IntoElement {
    if let Some(media) = active_media() {
        media.add_listen();
        cleanup({
            let media = Arc::clone(&media);
            move || media.remove_listen()
        });
        effect({
            let media = Arc::clone(&media);
            move || {
                let visible = lifecycle() != Lifecycle::Background
                    && current_window().state().is_none_or(|state| state.visible);
                media.set_visible(visible);
            }
        });
        effect({
            let media = Arc::clone(&media);
            let muted = props.muted;
            move || media.set_muted(muted.get())
        });
    }
    view().w_0().h_0()
}
