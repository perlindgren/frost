//! The web target's seam where the present desk stands: the desk's
//! frame-side words, and no desk.
//!
//! A present desk *is* a thread — the one that owns the swap chain and
//! pays every wait the display makes — and the web has none: `std::thread`
//! exists there only to fail, and the web backend's device is an `Rc`
//! the browser's main thread owns outright, which no wrapper may
//! honestly promise across a thread. So the desk module itself — thread,
//! chain, inbox, quiesce clock, the `Send` promise on the carried
//! surface — does not compile on this target at all. This file replaces
//! it with the shape `app.rs`'s desk seams need to keep type-checking:
//! the attach branch, the quiesce guard, the posting, the lost-surface
//! question. A seam that does not compile is how the web build breaks
//! six commits later; a seam that compiles against the truth — there is
//! no desk here — is just the truth, said in fewer files.
//!
//! Nothing here can run. A `Desk` value exists only as the answer to
//! `start`, and `start` says no: a desk belongs to an embedded guest,
//! and a guest lives inside a native host's window. Should that ever
//! stop being so, the refusal is the loudest thing in the file.

use wgpu::{BindGroup, Device, Queue, RenderPipeline, Surface};

/// The desk's frame-side face, without a desk: every method answers the
/// way the frame side hears when there is nothing to hear — never
/// quiesced, nothing posted, nothing lost.
pub(crate) struct Desk;

/// The payload the attach branch posts for the chain. The fields exist
/// because the seams name them; only the native desk — another file —
/// ever reads them, and on this target no desk exists to post to.
#[allow(dead_code)]
pub(crate) struct DeskFrame {
    pub pipeline: RenderPipeline,
    pub bind_group: BindGroup,
    pub width: u32,
    pub height: u32,
}

/// What native configures a chain with. The web configures none.
#[allow(dead_code)]
pub(crate) struct DeskConfig {
    pub adapter: wgpu::Adapter,
    pub host_format: Option<wgpu::TextureFormat>,
}

impl Desk {
    pub(crate) fn start(
        device: Device,
        queue: Queue,
        surface: Surface<'static>,
        size: (u32, u32),
        config: DeskConfig,
    ) -> Self {
        let _ = (&device, &queue, &surface, &size, &config);
        panic!("frost: a present desk needs a thread; the web target has none");
    }
    pub(crate) fn quiesced(&self) -> bool {
        false
    }
    pub(crate) fn frame(&self, frame: DeskFrame) {
        drop(frame);
    }
    pub(crate) fn resize(&self, width: u32, height: u32) {
        let _ = (width, height);
    }
    pub(crate) fn recreate(&self, surface: Surface<'static>) {
        drop(surface);
    }
    pub(crate) fn surface_lost(&self) -> bool {
        false
    }
}
